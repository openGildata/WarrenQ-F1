//! 钉钉适配器（源 `extensions/dingtalk` 的 Rust 平替，不引第三方 Stream SDK）：
//!
//! - `clientId/clientSecret 换 accessToken -> POST gateway/connections/open 取 endpoint+ticket -> WS 常驻`；
//! - `SYSTEM ping 回 pong + EVENT 即时 ACK + CALLBACK(TOPIC_ROBOT) 回执并解析 data 跑 turn`；
//!   注意 `gateway/connections/open` 的 `subscriptions` 是白名单，**必须**含
//!   `CALLBACK + /v1.0/im/bot/messages/get`，否则钉钉不推机器人回调（收不到任何消息）；
//! - 出站：单聊 `POST /v1.0/robot/oToMessages/batchSend`、群聊 `POST /v1.0/robot/groupMessages/send`，
//!   `markdown` 优先（`sampleMarkdown`），失败降级 `sampleText`；超长按 4000 字符分片；
//! - AI Card：创建/投放/流式/finish（`card/instances` + `card/streaming`），正文走 `send_texts` 时优先 AI Card，
//!   失败自动回退普通消息（与源 `sendProactive(useAICard=true, fallbackToNormal=true)` 一致）；
//! - 媒体：oapi `media/upload` 拿 `media_id` 后发 `sampleFile/sampleImage`，与源 `media.ts` 同口径。

use std::path::Path;

use super::types::IMMessage;

pub const DINGTALK_API: &str = "https://api.dingtalk.com";
pub const DINGTALK_OAPI: &str = "https://oapi.dingtalk.com";
const GATEWAY_OPEN_URL: &str = "https://api.dingtalk.com/v1.0/gateway/connections/open";
const ROBOT_TOPIC: &str = "/v1.0/im/bot/messages/get";
const AI_CARD_TEMPLATE_ID: &str = "02fcf2f4-5e02-4a85-b672-46d1f715543e.schema";
/// AI 卡 `flowStatus`：模板 `02fcf2f4` 只认数值串（`2`=INPUTING、`3`=FINISHED）。
///
/// `cardParamMap` 是 `Map<String, String>`，故写字符串 `"2"`/`"3"` 而非 JSON 数字；
/// 写枚举名 `INPUTING`/`FINISH` 时客户端无匹配状态分支，卡片投递成功但渲染空白，
/// 且已投放路径以 `CARD_DELIVERED` 禁止回退，用户端完全看不到。
const CARD_FLOW_INPUTING: &str = "2";
const CARD_FLOW_FINISHED: &str = "3";

/// 出站分片上限（与飞书/微信 4000 对齐，按字符数）。
pub const OUTBOUND_CHUNK_LIMIT: usize = 4000;
/// accessToken 缓存 TTL：官方 7200s，提前 10 分钟刷新。
const TOKEN_TTL_MS: i64 = 110 * 60 * 1000;
/// oapi token 缓存 TTL：同口径提前刷新。
const OAPI_TOKEN_TTL_MS: i64 = 110 * 60 * 1000;
/// 附件上限：20MB（与源 `media.ts` 一致）。
const MAX_FILE_BYTES: u64 = 20 * 1024 * 1024;
/// AI Card 错误前缀：表示卡片**已投放成功**，后续步骤（streaming/finish）失败。
///
/// 带此前缀的错误意味着消息已经到达用户端，调用方**不得**回退普通消息重发，
/// 否则用户会收到"半成品卡片 + 普通消息"两份。
const CARD_DELIVERED: &str = "dingtalk-card-delivered:";

/// 钉钉服务：账号 + token 双缓存 + 真发送（`ChannelManager` 持有）。
pub struct DingtalkService {
    accounts: super::dingtalk_accounts::DingtalkAccountStore,
    http: reqwest::Client,
    base_url: String,
    tokens: tokio::sync::RwLock<std::collections::HashMap<String, (String, i64)>>,
    oapi_tokens: tokio::sync::RwLock<std::collections::HashMap<String, (String, i64)>>,
}

impl DingtalkService {
    pub fn new(channels_file: std::path::PathBuf, http: reqwest::Client) -> Self {
        let dir = channels_file
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let accounts = super::dingtalk_accounts::DingtalkAccountStore::new(
            dir.join("web-dingtalk-accounts.json"),
        );
        Self {
            accounts,
            http,
            base_url: DINGTALK_API.to_string(),
            tokens: tokio::sync::RwLock::new(std::collections::HashMap::new()),
            oapi_tokens: tokio::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }

    pub async fn list_public(&self) -> Vec<super::dingtalk_accounts::DingtalkAccountPublic> {
        self.accounts.list_public().await
    }

    pub async fn get_internal(
        &self,
        account_id: &str,
    ) -> Option<super::dingtalk_accounts::StoredDingtalkAccount> {
        self.accounts.get(account_id).await
    }

    pub async fn remove_account(&self, account_id: &str) -> bool {
        let existed = self.accounts.remove(account_id).await;
        if existed {
            self.tokens.write().await.remove(account_id);
            self.oapi_tokens.write().await.remove(account_id);
        }
        existed
    }

    /// 注册：直调 `accessToken` 校验 `clientId/clientSecret`，通过后落盘并返回公开账号。
    pub async fn register(
        &self,
        client_id: &str,
        client_secret: &str,
    ) -> Result<super::dingtalk_accounts::DingtalkAccountPublic, String> {
        let client_id = client_id.trim().to_string();
        let secret = client_secret.trim().to_string();
        if client_id.is_empty() {
            return Err("clientId 不能为空".to_string());
        }
        if secret.is_empty() {
            return Err("clientSecret 不能为空".to_string());
        }
        if client_id.len() < 10 || secret.len() < 10 {
            return Err("凭据格式异常：clientId/clientSecret 长度不足".to_string());
        }
        // 先直调校验，不通过直接抛错不落盘（源 `probeDingtalk` 语义）。
        self.fetch_token_fresh(&client_id, &secret).await?;
        let stored = super::dingtalk_accounts::StoredDingtalkAccount {
            account_id: client_id.clone(),
            client_id: client_id.clone(),
            client_secret: Some(secret),
            domain: None,
            created_at: None,
        };
        self.accounts.upsert(stored).await;
        self.accounts
            .get(&client_id)
            .await
            .map(|s| super::dingtalk_accounts::DingtalkAccountPublic::from(&s))
            .ok_or_else(|| "register ok but account missing".to_string())
    }

    /// 取缓存 accessToken（失效自动刷新）。
    pub async fn access_token(&self, account_id: &str) -> Result<String, String> {
        {
            let guard = self.tokens.read().await;
            if let Some((tok, exp)) = guard.get(account_id) {
                if super::types::now_ms() < *exp && !tok.trim().is_empty() {
                    return Ok(tok.clone());
                }
            }
        }
        let acc = self
            .accounts
            .get(account_id)
            .await
            .ok_or_else(|| "dingtalk account not found".to_string())?;
        let secret = acc.client_secret.clone().unwrap_or_default();
        if acc.client_id.trim().is_empty() || secret.trim().is_empty() {
            return Err("dingtalk account has no credentials".to_string());
        }
        let tok = self.fetch_token_fresh(&acc.client_id, &secret).await?;
        self.tokens.write().await.insert(
            account_id.to_string(),
            (tok.clone(), super::types::now_ms() + TOKEN_TTL_MS),
        );
        Ok(tok)
    }

    /// 取缓存 oapi token（媒体上传用，失败返回 None 由调用方降级纯文本）。
    pub async fn oapi_token(&self, account_id: &str) -> Option<String> {
        {
            let guard = self.oapi_tokens.read().await;
            if let Some((tok, exp)) = guard.get(account_id) {
                if super::types::now_ms() < *exp && !tok.trim().is_empty() {
                    return Some(tok.clone());
                }
            }
        }
        let acc = self.accounts.get(account_id).await?;
        let secret = acc.client_secret.clone().unwrap_or_default();
        if acc.client_id.trim().is_empty() || secret.trim().is_empty() {
            return None;
        }
        match self.fetch_oapi_token_fresh(&acc.client_id, &secret).await {
            Ok(tok) => {
                self.oapi_tokens.write().await.insert(
                    account_id.to_string(),
                    (tok.clone(), super::types::now_ms() + OAPI_TOKEN_TTL_MS),
                );
                Some(tok)
            }
            Err(e) => {
                tracing::warn!("dingtalk oapi token failed account={account_id}: {e}");
                None
            }
        }
    }

    /// 直调 `accessToken`（校验 + 发消息前刷新共用）。
    async fn fetch_token_fresh(
        &self,
        client_id: &str,
        client_secret: &str,
    ) -> Result<String, String> {
        let url = format!("{}/v1.0/oauth2/accessToken", self.base_url);
        let res = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({"appKey": client_id, "appSecret": client_secret}))
            .send()
            .await
            .map_err(|e| format!("dingtalk accessToken network: {e}"))?;
        let status = res.status();
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("dingtalk accessToken body: {e}"))?;
        let token = v
            .get("accessToken")
            .and_then(|t| t.as_str())
            .map(|t| t.to_string())
            .filter(|t| !t.trim().is_empty());
        match token {
            Some(t) => Ok(t),
            None => {
                let msg = v
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("unknown");
                Err(format!("钉钉凭据无效 (status={status}): {msg}"))
            }
        }
    }

    async fn fetch_oapi_token_fresh(
        &self,
        client_id: &str,
        client_secret: &str,
    ) -> Result<String, String> {
        let url = format!("{DINGTALK_OAPI}/gettoken?appkey={client_id}&appsecret={client_secret}");
        let res = self
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .map_err(|e| format!("dingtalk oapi token network: {e}"))?;
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("dingtalk oapi token body: {e}"))?;
        let code = v.get("errcode").and_then(|c| c.as_i64()).unwrap_or(-1);
        if code != 0 {
            let msg = v
                .get("errmsg")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown");
            return Err(format!("dingtalk oapi token errcode={code}: {msg}"));
        }
        v.get("access_token")
            .and_then(|t| t.as_str())
            .map(|t| t.to_string())
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "dingtalk oapi token empty".to_string())
    }

    /// Stream 建连：`POST gateway/connections/open` 取 `endpoint+ticket`，拼出 `wss` 地址。
    pub async fn gateway_endpoint(&self, account_id: &str) -> Result<String, String> {
        let acc = self
            .accounts
            .get(account_id)
            .await
            .ok_or_else(|| "dingtalk account not found".to_string())?;
        let secret = acc.client_secret.clone().unwrap_or_default();
        if acc.client_id.trim().is_empty() || secret.trim().is_empty() {
            return Err("dingtalk account has no credentials".to_string());
        }
        let res = self
            .http
            .post(GATEWAY_OPEN_URL)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&build_gateway_open_body(&acc.client_id, &secret))
            .send()
            .await
            .map_err(|e| format!("dingtalk gateway open network: {e}"))?;
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("dingtalk gateway open body: {e}"))?;
        let endpoint = v.get("endpoint").and_then(|e| e.as_str()).unwrap_or("");
        let ticket = v.get("ticket").and_then(|t| t.as_str()).unwrap_or("");
        if endpoint.trim().is_empty() || ticket.trim().is_empty() {
            return Err(format!("dingtalk gateway open failed: {v}"));
        }
        Ok(format!("{endpoint}?ticket={ticket}"))
    }

    /// 真发送：按 4000 分片，优先 AI Card（创建/投放/finish 一次性），失败回退普通 markdown。
    pub async fn send_texts(
        &self,
        account_id: &str,
        chat_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let target = resolve_dingtalk_target(chat_id)
            .ok_or_else(|| "dingtalk 缺少目标：请填 user:/group: 或用户 ID/会话 ID".to_string())?;
        let chunks = split_text(text, OUTBOUND_CHUNK_LIMIT);
        let total = chunks.len();
        for (idx, c) in chunks.into_iter().enumerate() {
            // 首片优先 AI Card（与源 useAICard=true 一致）；后续分片直接走普通消息：
            // 每片各建一张卡会按 3~4 次 API × N 片打爆卡片频率限制，且用户侧刷屏。
            if idx == 0 {
                match self.send_via_aicard(account_id, &target, &c).await {
                    Ok(()) => {
                        if total > 1 {
                            tracing::debug!(
                                "dingtalk 长文首片走 AI Card，其余 {} 片走普通消息",
                                total - 1
                            );
                        }
                        continue;
                    }
                    // 卡片已投放、只是收尾失败：消息已到用户端，绝不能回退重发。
                    Err(e) if e.starts_with(CARD_DELIVERED) => {
                        tracing::warn!("dingtalk aicard 已送达但收尾失败（不再回退重发）：{e}");
                        continue;
                    }
                    Err(e) => tracing::warn!("dingtalk aicard failed, fallback to normal: {e}"),
                }
            }
            self.send_normal(account_id, &target, &c).await?;
        }
        Ok(())
    }

    async fn send_normal(
        &self,
        account_id: &str,
        target: &DingtalkTarget,
        text: &str,
    ) -> Result<(), String> {
        // token 失效（401/过期）清缓存重试一次（与飞书 `token_expired` 重试同口径）。
        match self.send_normal_once(account_id, target, text).await {
            Ok(()) => Ok(()),
            Err(e) if is_token_error(&e) => {
                self.tokens.write().await.remove(account_id);
                self.send_normal_once(account_id, target, text).await
            }
            Err(e) => Err(e),
        }
    }

    async fn send_normal_once(
        &self,
        account_id: &str,
        target: &DingtalkTarget,
        text: &str,
    ) -> Result<(), String> {
        let token = self.access_token(account_id).await?;
        let acc = self
            .accounts
            .get(account_id)
            .await
            .ok_or_else(|| "dingtalk account not found".to_string())?;
        // 先试 markdown，失败降级 text（与企微 markdown→text 一致）。
        // 但**只在 markdown 明确未送达时**降级：网络超时/5xx 时消息可能已被网关接收，
        // 盲目重发会让用户收到两遍（旧实现无条件降级）。
        let payload = build_markdown_payload(text, "小Q");
        match self
            .send_payload(&token, &acc.client_id, target, &payload)
            .await
        {
            Ok(()) => return Ok(()),
            Err(e) if can_safely_retry(&e) => {
                tracing::warn!("dingtalk markdown 被拒，降级 text 重试: {e}");
            }
            Err(e) => return Err(e),
        }
        let payload_text = build_text_payload(text);
        self.send_payload(&token, &acc.client_id, target, &payload_text)
            .await
    }

    /// 按目标（单聊/群聊）投递一份 payload。
    async fn send_payload(
        &self,
        token: &str,
        robot_code: &str,
        target: &DingtalkTarget,
        payload: &MsgPayload,
    ) -> Result<(), String> {
        match target {
            DingtalkTarget::User(users) => {
                self.post_user_message(token, robot_code, users, payload)
                    .await
            }
            DingtalkTarget::Group(conv) => {
                self.post_group_message(token, robot_code, conv, payload)
                    .await
            }
        }
    }

    async fn post_user_message(
        &self,
        token: &str,
        robot_code: &str,
        user_ids: &[String],
        payload: &MsgPayload,
    ) -> Result<(), String> {
        let url = format!("{}/v1.0/robot/oToMessages/batchSend", self.base_url);
        let res = self
            .http
            .post(&url)
            .header("x-acs-dingtalk-access-token", token)
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({
                "robotCode": robot_code,
                "userIds": user_ids,
                "msgKey": payload.msg_key,
                "msgParam": payload.msg_param_str(),
            }))
            .send()
            .await
            .map_err(|e| format!("dingtalk 单聊发送网络失败: {e}"))?;
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("dingtalk 单聊发送解析失败: {e}"))?;
        if v.get("processQueryKey").and_then(|k| k.as_str()).is_some() {
            return Ok(());
        }
        Err(format!("dingtalk 单聊发送失败: {v}"))
    }

    async fn post_group_message(
        &self,
        token: &str,
        robot_code: &str,
        open_conversation_id: &str,
        payload: &MsgPayload,
    ) -> Result<(), String> {
        let url = format!("{}/v1.0/robot/groupMessages/send", self.base_url);
        let res = self
            .http
            .post(&url)
            .header("x-acs-dingtalk-access-token", token)
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({
                "robotCode": robot_code,
                "openConversationId": open_conversation_id,
                "msgKey": payload.msg_key,
                "msgParam": payload.msg_param_str(),
                "at": {"isAtAll": false},
            }))
            .send()
            .await
            .map_err(|e| format!("dingtalk 群聊发送网络失败: {e}"))?;
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("dingtalk 群聊发送解析失败: {e}"))?;
        if v.get("processQueryKey").and_then(|k| k.as_str()).is_some() {
            return Ok(());
        }
        Err(format!("dingtalk 群聊发送失败: {v}"))
    }

    /// AI Card 一次性投放（创建+投放+finish 全文，不做逐 delta 流式，与目标 turn 架构对齐）。
    async fn send_via_aicard(
        &self,
        account_id: &str,
        target: &DingtalkTarget,
        text: &str,
    ) -> Result<(), String> {
        // token 失效清缓存重试一次（卡片多段调用共用同一 token，快过期时整流重试）。
        match self.send_via_aicard_once(account_id, target, text).await {
            Ok(()) => Ok(()),
            Err(e) if is_token_error(&e) => {
                self.tokens.write().await.remove(account_id);
                self.send_via_aicard_once(account_id, target, text).await
            }
            Err(e) => Err(e),
        }
    }

    async fn send_via_aicard_once(
        &self,
        account_id: &str,
        target: &DingtalkTarget,
        text: &str,
    ) -> Result<(), String> {
        let token = self.access_token(account_id).await?;
        let acc = self
            .accounts
            .get(account_id)
            .await
            .ok_or_else(|| "dingtalk account not found".to_string())?;
        let out_track_id = format!(
            "card_{}_{}",
            super::types::now_ms(),
            uuid::Uuid::new_v4().simple()
        );
        // 1. 创建卡片实例。
        let create_body = serde_json::json!({
            "cardTemplateId": AI_CARD_TEMPLATE_ID,
            "outTrackId": out_track_id,
            "cardData": {"cardParamMap": {"config": "{\"autoLayout\":true}"}},
            "callbackType": "STREAM",
            "imGroupOpenSpaceModel": {"supportForward": true},
            "imRobotOpenSpaceModel": {"supportForward": true},
        });
        let create_url = format!("{}/v1.0/card/instances", self.base_url);
        let create_res = self
            .http
            .post(&create_url)
            .header("x-acs-dingtalk-access-token", token.as_str())
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&create_body)
            .send()
            .await
            .map_err(|e| format!("dingtalk card create network: {e}"))?;
        if !create_res.status().is_success() {
            let status = create_res.status();
            let body = create_res.text().await.unwrap_or_default();
            return Err(format!("dingtalk card create status={status}: {body}"));
        }
        // 2. 投放卡片。
        let deliver_body = build_card_deliver_body(&out_track_id, target, &acc.client_id);
        let deliver_url = format!("{}/v1.0/card/instances/deliver", self.base_url);
        let deliver_res = self
            .http
            .post(&deliver_url)
            .header("x-acs-dingtalk-access-token", token.as_str())
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&deliver_body)
            .send()
            .await
            .map_err(|e| format!("dingtalk card deliver network: {e}"))?;
        if !deliver_res.status().is_success() {
            let status = deliver_res.status();
            let body = deliver_res.text().await.unwrap_or_default();
            return Err(format!("dingtalk card deliver status={status}: {body}"));
        }
        // HTTP 200 只代表请求被受理，**不等于送达**：真正的结果在 `result[]`
        // （或 `result.deliverResults[]`）每项的 `success`。旧实现只看状态码，
        // 把 `success:false`（典型 `spaces of card is empty`，缺 `spaceType` 时必现）
        // 当成功 → `send_texts` 不回退普通消息 → 用户端什么都收不到，
        // 钉钉定时推送同样走这张卡。这里必须判成失败且**不带** `CARD_DELIVERED`
        // 前缀，调用方才会回退普通 markdown 真发。
        let deliver_text = deliver_res.text().await.unwrap_or_default();
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&deliver_text) {
            if let Some(err) = card_delivery_error(&v) {
                return Err(err);
            }
        }
        // 卡片已投放成功：从这里开始的任何失败都**不能**再回退普通消息，
        // 否则用户会同时看到"空/半成品卡片"和一条普通消息（旧实现即如此）。
        let normalized = normalize_for_card(text);
        let inputing_body = serde_json::json!({
            "outTrackId": out_track_id,
            "cardData": {"cardParamMap": {
                "flowStatus": CARD_FLOW_INPUTING,
                "msgContent": normalized,
                "staticMsgContent": "",
                "sys_full_json_obj": "{\"order\":[\"msgContent\"]}",
                "config": "{\"autoLayout\":true}",
            }},
        });
        let instances_url = format!("{}/v1.0/card/instances", self.base_url);
        let inputing_res = self
            .http
            .put(&instances_url)
            .header("x-acs-dingtalk-access-token", token.as_str())
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&inputing_body)
            .send()
            .await
            .map_err(|e| format!("{CARD_DELIVERED}{e}"))?;
        if !inputing_res.status().is_success() {
            let status = inputing_res.status();
            let body = inputing_res.text().await.unwrap_or_default();
            tracing::warn!(
                "dingtalk card INPUTING update status={status} track={out_track_id}: {body}"
            );
        }
        let stream_body = serde_json::json!({
            "outTrackId": out_track_id,
            "guid": format!("{}_{}", super::types::now_ms(), uuid::Uuid::new_v4().simple()),
            "key": "msgContent",
            "content": normalized,
            "isFull": true,
            "isFinalize": true,
            "isError": false,
        });
        let stream_url = format!("{}/v1.0/card/streaming", self.base_url);
        let stream_res = self
            .http
            .put(&stream_url)
            .header("x-acs-dingtalk-access-token", token.as_str())
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&stream_body)
            .send()
            .await
            .map_err(|e| format!("{CARD_DELIVERED}card streaming network: {e}"))?;
        if !stream_res.status().is_success() {
            let status = stream_res.status();
            let body = stream_res.text().await.unwrap_or_default();
            return Err(format!(
                "{CARD_DELIVERED}card streaming status={status}: {body}"
            ));
        }
        // 4. finish 状态位。
        let finish_body = serde_json::json!({
            "outTrackId": out_track_id,
            "cardData": {"cardParamMap": {
                "flowStatus": CARD_FLOW_FINISHED,
                "msgContent": normalized,
                "staticMsgContent": "",
                "sys_full_json_obj": "{\"order\":[\"msgContent\"]}",
                "config": "{\"autoLayout\":true}",
            }},
        });
        let finish_res = self
            .http
            .put(&instances_url)
            .header("x-acs-dingtalk-access-token", token.as_str())
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&finish_body)
            .send()
            .await
            .map_err(|e| format!("{CARD_DELIVERED}card finish network: {e}"))?;
        if !finish_res.status().is_success() {
            let status = finish_res.status();
            let body = finish_res.text().await.unwrap_or_default();
            tracing::warn!(
                "dingtalk card FINISH update status={status} track={out_track_id}: {body}"
            );
        }
        Ok(())
    }

    /// 上传文件并在同一会话发送原生文件消息（oapi `media/upload` + `sampleFile`）。
    pub async fn send_file(
        &self,
        account_id: &str,
        chat_id: &str,
        path: &Path,
    ) -> Result<(), String> {
        let target =
            resolve_dingtalk_target(chat_id).ok_or_else(|| "钉钉附件接收目标无效".to_string())?;
        let name: String = path
            .file_name()
            .ok_or_else(|| "钉钉附件缺少文件名".to_string())?
            .to_string_lossy()
            .chars()
            .map(|c| {
                if c.is_control() || matches!(c, '"' | '\\') {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let metadata = tokio::fs::symlink_metadata(path)
            .await
            .map_err(|e| format!("无法读取钉钉附件属性: {e}"))?;
        if !metadata.is_file() {
            return Err("钉钉附件必须是普通文件".to_string());
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(format!(
                "钉钉附件超限（{} > 20MB）：{}",
                metadata.len(),
                name
            ));
        }
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| format!("无法读取钉钉附件: {e}"))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!("钉钉附件超限（> 20MB）：{name}"));
        }
        let oapi_token = self
            .oapi_token(account_id)
            .await
            .ok_or_else(|| "钉钉 oapi token 获取失败，无法上传附件".to_string())?;
        let media_id = self.upload_media(&oapi_token, &name, bytes).await?;
        let token = self.access_token(account_id).await?;
        let acc = self
            .accounts
            .get(account_id)
            .await
            .ok_or_else(|| "dingtalk account not found".to_string())?;
        let payload = MsgPayload {
            msg_key: "sampleFile".to_string(),
            msg_param: serde_json::json!({"mediaId": media_id, "fileName": name}),
        };
        match &target {
            DingtalkTarget::User(users) => {
                self.post_user_message(&token, &acc.client_id, users, &payload)
                    .await
            }
            DingtalkTarget::Group(conv) => {
                self.post_group_message(&token, &acc.client_id, conv, &payload)
                    .await
            }
        }
    }

    async fn upload_media(
        &self,
        oapi_token: &str,
        name: &str,
        bytes: Vec<u8>,
    ) -> Result<String, String> {
        let ext = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        // oapi 上传类型按扩展名映射（与源 `uploadMediaToDingTalk(mediaType)` 同口径）；
        // 投递一律走 `sampleFile`（文件形态必达，图片/音视频以文件形式送达可下载查看）。
        let (mime, upload_type) = media_mime_for_ext(&ext);
        let part = reqwest::multipart::Part::bytes(bytes)
            .file_name(name.to_string())
            .mime_str(mime)
            .map_err(|e| format!("dingtalk 附件分片失败: {e}"))?;
        let form = reqwest::multipart::Form::new().part("media", part);
        let url =
            format!("{DINGTALK_OAPI}/media/upload?access_token={oapi_token}&type={upload_type}");
        let res = self
            .http
            .post(&url)
            .multipart(form)
            .timeout(std::time::Duration::from_secs(60))
            .send()
            .await
            .map_err(|e| format!("dingtalk 附件上传网络失败: {e}"))?;
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("dingtalk 附件上传解析失败: {e}"))?;
        let code = v.get("errcode").and_then(|c| c.as_i64()).unwrap_or(-1);
        if code != 0 {
            let msg = v
                .get("errmsg")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown");
            return Err(format!("dingtalk 附件上传失败 errcode={code}: {msg}"));
        }
        let media_id = v
            .get("media_id")
            .and_then(|m| m.as_str())
            .map(|m| m.to_string())
            .filter(|m| !m.trim().is_empty())
            .ok_or_else(|| "dingtalk 附件上传无 media_id".to_string())?;
        // 源约定：文件消息统一用带 @ 前缀的 mediaId。
        if media_id.starts_with('@') {
            Ok(media_id)
        } else {
            Ok(format!("@{media_id}"))
        }
    }
}

/// 扩展名 -> (MIME, oapi 上传类型 `image/voice/video/file`)。
///
/// 按扩展名精确映射：旧实现把 bmp 也标成 `image/gif`、把 wav/m4a 都标成 `audio/mpeg`，
/// 部分客户端按声明的 MIME 处理附件会显示错误或拒绝预览。
fn media_mime_for_ext(ext: &str) -> (&'static str, &'static str) {
    match ext {
        "jpg" | "jpeg" => ("image/jpeg", "image"),
        "png" => ("image/png", "image"),
        "gif" => ("image/gif", "image"),
        "bmp" => ("image/bmp", "image"),
        "mp4" | "mov" => ("video/mp4", "video"),
        "mp3" => ("audio/mpeg", "voice"),
        "amr" => ("audio/amr", "voice"),
        "wav" => ("audio/wav", "voice"),
        "m4a" => ("audio/mp4", "voice"),
        _ => ("application/octet-stream", "file"),
    }
}

/// 是否可安全降级重发（消息确定未送达）。
///
/// 判据是错误**来源层级**，不是关键词猜测：
/// - `网络失败` / `解析失败`：请求可能已被网关接收（超时、连接断、响应体读不出），
///   重发会造成重复消息 → 不允许。
/// - `429`：限流，重发无益 → 不允许。
/// - `发送失败`（有响应但没有 `processQueryKey`，即 API 明确拒绝）+ 参数类错误：确定未送达 → 允许。
fn can_safely_retry(e: &str) -> bool {
    let lower = e.to_ascii_lowercase();
    if lower.contains("网络失败") || lower.contains("解析失败") || lower.contains("429") {
        return false;
    }
    lower.contains("发送失败") || lower.contains("invalid") || lower.contains("illegal")
}

/// token 失效指纹（401/过期/非法）：命中则清缓存重试一次。
fn is_token_error(e: &str) -> bool {
    let lower = e.to_ascii_lowercase();
    lower.contains("401")
        || lower.contains("40014")
        || lower.contains("41001")
        || lower.contains("expired")
        || lower.contains("invalid")
        || (lower.contains("token")
            && (lower.contains("fail")
                || lower.contains("error")
                || lower.contains("invalid")
                || lower.contains("expired")
                || lower.contains("unauthorized")))
}

#[derive(Debug, Clone)]
pub enum DingtalkTarget {
    User(Vec<String>),
    Group(String),
}

struct MsgPayload {
    msg_key: String,
    msg_param: serde_json::Value,
}

impl MsgPayload {
    fn msg_param_str(&self) -> String {
        serde_json::to_string(&self.msg_param).unwrap_or_else(|_| "{}".to_string())
    }
}

fn build_text_payload(text: &str) -> MsgPayload {
    let safe = if text.trim().is_empty() {
        "(empty)".to_string()
    } else {
        text.to_string()
    };
    MsgPayload {
        msg_key: "sampleText".to_string(),
        msg_param: serde_json::json!({"content": safe}),
    }
}

fn build_markdown_payload(text: &str, title: &str) -> MsgPayload {
    let safe = if text.trim().is_empty() {
        "(empty)".to_string()
    } else {
        text.to_string()
    };
    MsgPayload {
        msg_key: "sampleMarkdown".to_string(),
        msg_param: serde_json::json!({
            "title": if title.trim().is_empty() { "小Q" } else { title },
            "text": safe,
        }),
    }
}

fn build_card_deliver_body(
    out_track_id: &str,
    target: &DingtalkTarget,
    robot_code: &str,
) -> serde_json::Value {
    match target {
        DingtalkTarget::Group(conv) => serde_json::json!({
            "outTrackId": out_track_id,
            "openSpaceId": format!("dtv1.card//IM_GROUP.{conv}"),
            // 官方 `imGroupOpenDeliverModel` 只有 robotCode/atUserIds/recipients/extension；
            // 群 id 已写进 `openSpaceId`，多带的 `openConversationId` 属未定义字段。
            "imGroupOpenDeliverModel": {
                "robotCode": robot_code,
            },
        }),
        DingtalkTarget::User(users) => {
            // 多用户：`dtv1.card//IM_ROBOT.u1;IM_ROBOT.u2`（官方同场域多 spaceId 用 `;` 连）。
            let space_id = users
                .iter()
                .map(|u| format!("IM_ROBOT.{u}"))
                .collect::<Vec<String>>()
                .join(";");
            serde_json::json!({
                "outTrackId": out_track_id,
                "openSpaceId": format!("dtv1.card//{space_id}"),
                // `userIdType=1`：场域 id 按 staffId（userId）解释，与收信人同口径。
                "userIdType": 1,
                // 机器人单聊未设其他投放属性时**必须**给 `spaceType: "IM_ROBOT"`，
                // 否则钉钉回 200 + `spaces of card is empty`（投放失败但状态码是成功）。
                // 该对象官方也没有 `userIds` 字段（收信人在 `openSpaceId` 里）。
                "imRobotOpenDeliverModel": {
                    "spaceType": "IM_ROBOT",
                    "robotCode": robot_code,
                },
            })
        }
    }
}

/// 解析卡片投放响应，返回失败原因（`None` = 全部场域投放成功）。
///
/// 钉钉投放接口 HTTP 200 只表示请求被受理，真正的送达结果在
/// `result[]` / `result.deliverResults[]` 的每项 `success` 上（典型失败
/// `spaces of card is empty`）。旧实现只看 HTTP 状态码，把 `success:false`
/// 当送达 → `send_texts` 不回退普通消息 → 用户端什么都收不到。
pub fn card_delivery_error(v: &serde_json::Value) -> Option<String> {
    if v.get("success").and_then(|s| s.as_bool()) == Some(false) {
        let msg = v
            .get("message")
            .or_else(|| v.get("errorMsg"))
            .and_then(|s| s.as_str())
            .unwrap_or("success=false");
        return Some(format!("dingtalk card deliver rejected: {msg}"));
    }
    let lists = [
        v.get("result").and_then(|r| r.as_array()),
        v.get("result")
            .and_then(|r| r.get("deliverResults"))
            .and_then(|d| d.as_array()),
        v.get("deliverResults").and_then(|d| d.as_array()),
    ];
    for list in lists.into_iter().flatten() {
        for item in list {
            if item.get("success").and_then(|s| s.as_bool()) == Some(false) {
                let space = item
                    .get("spaceId")
                    .or_else(|| item.get("spaceType"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                let msg = item
                    .get("errorMsg")
                    .and_then(|s| s.as_str())
                    .unwrap_or("deliver failed");
                return Some(format!(
                    "dingtalk card deliver failed (space={space}): {msg}"
                ));
            }
        }
    }
    None
}

/// 换行归一化（源 `normalizeForCard`：表格空行修复 + `\n` 转 `<br>` 由服务端渲染，此处保留原文仅做收尾）。
fn normalize_for_card(content: &str) -> String {
    content.replace('\r', "")
}

/// 解析钉钉 webhook 调试形状（`{chatId/chat_id, text}`，Stream 模式外兜底）。
pub fn parse_dingtalk_webhook(body: &serde_json::Value) -> Result<IMMessage, String> {
    let chat_id = body
        .get("chatId")
        .or_else(|| body.get("chat_id"))
        .or_else(|| body.get("conversationId"))
        .or_else(|| body.get("openConversationId"))
        .and_then(|v| v.as_str())
        .unwrap_or("dingtalk-chat");
    let text = body
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let message_id = body
        .get("messageId")
        .or_else(|| body.get("message_id"))
        .or_else(|| body.get("msgId"))
        .and_then(|v| v.as_str())
        .unwrap_or("dingtalk-msg-1");
    let user_id = body
        .get("userId")
        .or_else(|| body.get("user_id"))
        .or_else(|| body.get("senderStaffId"))
        .or_else(|| body.get("senderId"))
        .and_then(|v| v.as_str())
        .unwrap_or("dingtalk-user");
    Ok(IMMessage {
        platform: "dingtalk".to_string(),
        message_id: message_id.to_string(),
        chat_id: chat_id.to_string(),
        user_id: user_id.to_string(),
        user_name: body
            .get("senderNick")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        text: text.to_string(),
    })
}

/// Stream CALLBACK 机器人消息解析：`res.data` 为 JSON 字符串，含
/// `msgtype/text/content + conversationType + senderStaffId + conversationId + sessionWebhook`。
pub fn parse_stream_robot_data(data_str: &str) -> Result<StreamRobotMessage, String> {
    let v: serde_json::Value =
        serde_json::from_str(data_str).map_err(|e| format!("dingtalk stream data json: {e}"))?;
    let conversation_type = v
        .get("conversationType")
        .and_then(|c| c.as_str())
        .unwrap_or("1")
        .to_string();
    let sender_id = v
        .get("senderStaffId")
        .or_else(|| v.get("senderId"))
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let conversation_id = v
        .get("conversationId")
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let session_webhook = v
        .get("sessionWebhook")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_string();
    let msg_id = v
        .get("msgId")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let text = extract_robot_text(&v);
    Ok(StreamRobotMessage {
        conversation_type,
        sender_id,
        sender_nick: v
            .get("senderNick")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string(),
        conversation_id,
        session_webhook,
        msg_id,
        text,
    })
}

#[derive(Debug, Clone)]
pub struct StreamRobotMessage {
    pub conversation_type: String,
    pub sender_id: String,
    pub sender_nick: String,
    pub conversation_id: String,
    #[allow(dead_code)]
    pub session_webhook: String,
    pub msg_id: String,
    pub text: String,
}

impl StreamRobotMessage {
    pub fn is_direct(&self) -> bool {
        self.conversation_type.trim() == "1"
    }

    /// chatId 口径：单聊 `user:<sender>`，群聊 `group:<conversation>`（供绑定/串行/回发）。
    pub fn chat_id(&self) -> String {
        if self.is_direct() {
            format!("user:{}", self.sender_id.trim())
        } else {
            format!("group:{}", self.conversation_id.trim())
        }
    }

    pub fn to_im_message(&self, message_id: &str) -> IMMessage {
        // 幂等主键优先用业务 `data.msgId`（服务端重发时 Stream `headers.messageId` 会变，
        // `data.msgId` 不变；源 `checkAndMarkDingtalkMessage` 双层去重的业务层等价）。
        let business = self.msg_id.trim();
        let envelope = message_id.trim();
        let final_id = if !business.is_empty() {
            business.to_string()
        } else if !envelope.is_empty() {
            envelope.to_string()
        } else {
            format!("dingtalk-{}", super::types::now_ms())
        };
        IMMessage {
            platform: "dingtalk".to_string(),
            message_id: final_id,
            chat_id: self.chat_id(),
            user_id: self.sender_id.clone(),
            user_name: if self.sender_nick.trim().is_empty() {
                None
            } else {
                Some(self.sender_nick.clone())
            },
            text: self.text.clone(),
        }
    }
}

fn extract_robot_text(v: &serde_json::Value) -> String {
    // 只取文本类消息；图片/文件/富文本不能把整个 JSON 当正文喂给模型。
    let msgtype = v.get("msgtype").and_then(|t| t.as_str()).unwrap_or("");
    match msgtype {
        "" | "text" => {}
        other => {
            tracing::debug!("dingtalk 非文本消息已忽略 msgtype={other}");
            return String::new();
        }
    }
    if let Some(t) = v
        .get("text")
        .and_then(|t| t.get("content"))
        .and_then(|c| c.as_str())
    {
        return t.to_string();
    }
    if let Some(c) = v.get("content") {
        if let Some(s) = c.as_str() {
            return s.to_string();
        }
        return c.to_string();
    }
    String::new()
}

/// Stream 下行帧分类（`SYSTEM/EVENT/CALLBACK`，对齐 `dingtalk-stream` client）。
pub enum StreamFrame {
    SystemConnected,
    SystemRegistered,
    SystemDisconnect,
    SystemKeepalive,
    SystemPing(serde_json::Value),
    Event(serde_json::Value),
    Callback {
        topic: String,
        message_id: String,
        data: String,
        #[allow(dead_code)]
        raw: serde_json::Value,
    },
    Unknown,
}

pub fn classify_stream_frame(v: &serde_json::Value) -> StreamFrame {
    let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    match kind {
        "SYSTEM" => {
            let topic = v
                .get("headers")
                .and_then(|h| h.get("topic"))
                .and_then(|t| t.as_str())
                .unwrap_or("");
            match topic {
                "CONNECTED" => StreamFrame::SystemConnected,
                "REGISTERED" => StreamFrame::SystemRegistered,
                "disconnect" => StreamFrame::SystemDisconnect,
                "KEEPALIVE" => StreamFrame::SystemKeepalive,
                "ping" => StreamFrame::SystemPing(v.clone()),
                _ => StreamFrame::Unknown,
            }
        }
        "EVENT" => StreamFrame::Event(v.clone()),
        "CALLBACK" => {
            let topic = v
                .get("headers")
                .and_then(|h| h.get("topic"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let message_id = v
                .get("headers")
                .and_then(|h| h.get("messageId"))
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .to_string();
            let data = v
                .get("data")
                .and_then(|d| d.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| v.get("data").map(|d| d.to_string()).unwrap_or_default());
            StreamFrame::Callback {
                topic,
                message_id,
                data,
                raw: v.clone(),
            }
        }
        _ => StreamFrame::Unknown,
    }
}

pub fn is_robot_topic(topic: &str) -> bool {
    topic.trim() == ROBOT_TOPIC
}

/// SYSTEM ping 回包（与 SDK `onSystem/ping` 一致：code 200 + 原 headers + 原 data）。
pub fn build_ping_response(frame: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "code": 200,
        "headers": frame.get("headers").cloned().unwrap_or(serde_json::Value::Null),
        "message": "OK",
        "data": frame.get("data").cloned().unwrap_or(serde_json::Value::Null),
    })
}

/// EVENT 通用 ACK（`{code:200, headers:{messageId}, message:"OK", data:{...}}`）。
pub fn build_event_ack(message_id: &str, echo: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "code": 200,
        "headers": {"contentType": "application/json", "messageId": message_id},
        "message": "OK",
        "data": serde_json::to_string(echo).unwrap_or_else(|_| "{}".to_string()),
    })
}

/// CALLBACK 回执（`socketCallBackResponse`：`send(messageId, {response})` 语义）。
pub fn build_callback_response(message_id: &str) -> serde_json::Value {
    serde_json::json!({
        "code": 200,
        "headers": {"contentType": "application/json", "messageId": message_id},
        "message": "OK",
        "data": "{\"response\":{\"success\":true}}",
    })
}

/// Stream 建连注册体（`POST /v1.0/gateway/connections/open`）。
///
/// `subscriptions` 是**白名单**：钉钉只推在 open 里注册过的 topic
/// （官方协议 FAQ 原文「钉钉服务端只会推送 Stream Client 注册的 Topic」）。
/// 只订 `EVENT *` 时机器人回调 `/v1.0/im/bot/messages/get` **永远不推** ——
/// 表现为「渠道卡片显示已连接、发消息毫无反应、不建绑定、定时任务缺目标」。
/// `ua` 按官方建议写 `name-sdk-lang/version`（只用于排障识别）。
pub fn build_gateway_open_body(client_id: &str, client_secret: &str) -> serde_json::Value {
    serde_json::json!({
        "clientId": client_id,
        "clientSecret": client_secret,
        "ua": "warrenq-f1-web-server/0.1.0",
        "subscriptions": [
            {"type": "EVENT", "topic": "*"},
            {"type": "CALLBACK", "topic": ROBOT_TOPIC},
        ],
    })
}

/// 去 `dingtalk:/dd:/ding:` 前缀（源 `stripProviderPrefix`）。
fn strip_provider_prefix(raw: &str) -> String {
    let t = raw.trim();
    for p in ["dingtalk:", "dd:", "ding:"] {
        if t.to_ascii_lowercase().starts_with(p) {
            return t[p.len()..].trim().to_string();
        }
    }
    t.to_string()
}

/// 目标解析（源 `normalizeDingtalkTarget` + cron 兜底）：
///
/// - `user:<id>[,<id2>]` -> 单聊（逗号分隔多用户）；`group:<cid>` -> 群聊；
/// - `cid...` 开头 -> 群聊；其余非空 -> 单用户。
pub fn resolve_dingtalk_target(raw: &str) -> Option<DingtalkTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without = strip_provider_prefix(trimmed);
    if without.trim().is_empty() {
        return None;
    }
    let lowered = without.to_ascii_lowercase();
    if let Some(_rest) = lowered.strip_prefix("user:") {
        let orig = without["user:".len()..].trim();
        let users: Vec<String> = orig
            .split([',', ';'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if users.is_empty() {
            return None;
        }
        return Some(DingtalkTarget::User(users));
    }
    if let Some(rest) = lowered.strip_prefix("group:") {
        let orig = without["group:".len()..].trim();
        let _ = rest;
        if orig.is_empty() {
            return None;
        }
        return Some(DingtalkTarget::Group(orig.to_string()));
    }
    if without.starts_with("cid") || without.starts_with("openConversation") {
        return Some(DingtalkTarget::Group(without));
    }
    Some(DingtalkTarget::User(vec![without]))
}

/// 超长按字符数分片（与飞书 `split_text` 同口径）。
pub fn split_text(text: &str, limit: usize) -> Vec<String> {
    if text.chars().count() <= limit {
        return vec![text.to_string()];
    }
    text.chars()
        .collect::<Vec<char>>()
        .chunks(limit)
        .map(|c| c.iter().collect::<String>())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：`subscriptions` 缺 CALLBACK 机器人 topic 时，钉钉根本不推机器人回调
    /// → 收不到消息、不建绑定、渠道工作区列表没有该会话、定时任务取不到最近会话。
    #[test]
    fn gateway_open_body_subscribes_robot_callback() {
        let body = build_gateway_open_body("cid_x", "sec_y");
        assert_eq!(body["clientId"], "cid_x");
        assert_eq!(body["clientSecret"], "sec_y");
        let subs = body["subscriptions"]
            .as_array()
            .expect("subscriptions array");
        assert!(
            subs.iter()
                .any(|s| s["type"] == "EVENT" && s["topic"] == "*"),
            "缺 EVENT * 订阅"
        );
        assert!(
            subs.iter()
                .any(|s| s["type"] == "CALLBACK" && s["topic"] == ROBOT_TOPIC),
            "缺 CALLBACK {ROBOT_TOPIC} 订阅（机器人回调不会推送）"
        );
    }

    /// 回归：机器人单聊投放模型缺 `spaceType` 时钉钉回 200 +
    /// `spaces of card is empty`，卡片根本没投出去。
    #[test]
    fn card_deliver_body_matches_official_shape() {
        let user = DingtalkTarget::User(vec!["u1".to_string()]);
        let body = build_card_deliver_body("track_1", &user, "robot_x");
        assert_eq!(body["openSpaceId"], "dtv1.card//IM_ROBOT.u1");
        assert_eq!(body["userIdType"], 1);
        assert_eq!(body["imRobotOpenDeliverModel"]["spaceType"], "IM_ROBOT");
        assert_eq!(body["imRobotOpenDeliverModel"]["robotCode"], "robot_x");
        assert!(body["imRobotOpenDeliverModel"].get("userIds").is_none());

        // 多用户：同场域多 spaceId 用 `;` 连。
        let many = DingtalkTarget::User(vec!["u1".to_string(), "u2".to_string()]);
        let body = build_card_deliver_body("track_2", &many, "robot_x");
        assert_eq!(body["openSpaceId"], "dtv1.card//IM_ROBOT.u1;IM_ROBOT.u2");

        let group = DingtalkTarget::Group("cidABC".to_string());
        let body = build_card_deliver_body("track_3", &group, "robot_x");
        assert_eq!(body["openSpaceId"], "dtv1.card//IM_GROUP.cidABC");
        assert_eq!(body["imGroupOpenDeliverModel"]["robotCode"], "robot_x");
        assert!(body["imGroupOpenDeliverModel"]
            .get("openConversationId")
            .is_none());
    }

    /// 回归：投放接口 HTTP 200 不等于送达，必须看 `success` 字段。
    #[test]
    fn card_delivery_error_reads_success_flags() {
        // 官方 /instances/deliver 响应：result[] 每项 success。
        let ok = serde_json::json!({
            "success": true,
            "result": [{"spaceType": "IM_ROBOT", "spaceId": "u1", "success": true,
                        "carrierId": "abc", "errorMsg": ""}]
        });
        assert!(card_delivery_error(&ok).is_none());

        let bad = serde_json::json!({
            "success": true,
            "result": [{"spaceType": "IM", "spaceId": "IM_ALL", "success": false,
                        "errorMsg": "spaces of card is empty"}]
        });
        let err = card_delivery_error(&bad).expect("should fail");
        assert!(err.contains("spaces of card is empty"), "{err}");
        // 必须不带 CARD_DELIVERED 前缀：投放没成功 → 允许回退普通 markdown 真发。
        assert!(!err.starts_with(CARD_DELIVERED));

        // createAndDeliver 形状：result.deliverResults[]。
        let bad2 = serde_json::json!({
            "success": true,
            "result": {"deliverResults": [{"spaceId": "u1", "success": false,
                                           "errorMsg": "no permission"}],
                       "outTrackId": "track"}
        });
        assert!(card_delivery_error(&bad2)
            .expect("should fail")
            .contains("no permission"));

        // 顶层 success=false。
        let bad3 = serde_json::json!({"success": false, "message": "param openSpaceIdInvalid"});
        assert!(card_delivery_error(&bad3)
            .expect("should fail")
            .contains("param openSpaceIdInvalid"));
        // 无 success 字段（老形状/空体）不拦，按成功处理。
        assert!(card_delivery_error(&serde_json::json!({})).is_none());
    }

    /// 回归：模板 `02fcf2f4` 的 `flowStatus` 只认数值串 `"2"`/`"3"`。
    ///
    /// 写枚举名 `INPUTING`/`FINISH` 时客户端无匹配状态分支，投放成功但渲染空白卡，
    /// 且已投放路径禁止回退普通消息，用户端完全看不到（短文本亦然）。
    #[test]
    fn card_flow_status_uses_numeric_string() {
        assert_eq!(CARD_FLOW_INPUTING, "2");
        assert_eq!(CARD_FLOW_FINISHED, "3");
    }

    #[test]
    fn resolve_user_and_group() {
        match resolve_dingtalk_target("user:u1").expect("user") {
            DingtalkTarget::User(users) => assert_eq!(users, vec!["u1".to_string()]),
            _ => panic!("want user"),
        }
        match resolve_dingtalk_target("group:cid123").expect("group") {
            DingtalkTarget::Group(c) => assert_eq!(c, "cid123"),
            _ => panic!("want group"),
        }
        match resolve_dingtalk_target("cidABC").expect("cid") {
            DingtalkTarget::Group(c) => assert_eq!(c, "cidABC"),
            _ => panic!("want group"),
        }
        assert!(resolve_dingtalk_target("   ").is_none());
    }

    #[test]
    fn split_prefers_char_count() {
        let v = split_text("abcdef", 2);
        assert_eq!(v.len(), 3);
    }

    #[test]
    fn ping_response_echoes_headers() {
        let f = serde_json::json!({"headers": {"messageId": "m1"}, "data": "d"});
        let r = build_ping_response(&f);
        assert_eq!(r.get("code").and_then(|c| c.as_i64()), Some(200));
    }

    #[test]
    fn im_message_prefers_business_msg_id() {
        let m = StreamRobotMessage {
            conversation_type: "1".to_string(),
            sender_id: "u1".to_string(),
            sender_nick: String::new(),
            conversation_id: String::new(),
            session_webhook: String::new(),
            msg_id: "biz-1".to_string(),
            text: "hi".to_string(),
        };
        // 服务端重发：envelope 变、业务 id 不变 → 幂等主键必须用业务 id。
        let im = m.to_im_message("envelope-2");
        assert_eq!(im.message_id, "biz-1");
        assert_eq!(im.chat_id, "user:u1");
    }

    #[test]
    fn token_error_fingerprint() {
        assert!(is_token_error("dingtalk accessToken network: 401"));
        assert!(is_token_error("errcode=40014 illegal access_token"));
        assert!(!is_token_error(
            "dingtalk 单聊发送失败: processQueryKey missing"
        ));
    }

    /// 回归：卡片已投放后的失败必须带 `CARD_DELIVERED` 前缀，否则调用方会回退
    /// 普通消息重发，用户收到"半成品卡片 + 普通消息"两份。
    #[test]
    fn card_delivered_marker_is_recognizable() {
        let e = format!("{CARD_DELIVERED}card streaming status=500: boom");
        assert!(e.starts_with(CARD_DELIVERED));
        // 创建/投放阶段的失败没有前缀 → 允许回退普通消息
        assert!(!"dingtalk card create status=400: x".starts_with(CARD_DELIVERED));
    }

    /// 回归：只有明确"未送达"的失败才允许降级重发，网络超时不能重发（会造成重复消息）。
    #[test]
    fn retry_only_on_deterministic_failures() {
        // API 明确拒绝（有响应、无 processQueryKey）→ 确定没送达，可降级
        assert!(can_safely_retry(
            "dingtalk 单聊发送失败: {\"code\":\"invalidParameter\"}"
        ));
        assert!(can_safely_retry("dingtalk 群聊发送失败: illegal msgParam"));
        // 传输层失败：请求可能已被接收，重发即重复
        assert!(!can_safely_retry(
            "dingtalk 单聊发送网络失败: operation timed out"
        ));
        assert!(!can_safely_retry(
            "dingtalk 单聊发送网络失败: connection reset"
        ));
        // 响应读不出/解析失败同样不可重发
        assert!(!can_safely_retry("dingtalk 单聊发送解析失败: eof"));
        // 429 限流重发无益
        assert!(!can_safely_retry(
            "dingtalk 单聊发送失败: 429 too many requests"
        ));
    }

    /// 回归：非文本消息（图片/文件/富文本）不能被当成正文 JSON 喂给模型。
    #[test]
    fn non_text_robot_message_is_ignored() {
        let pic = serde_json::json!({
            "msgtype": "picture",
            "content": {"downloadCode": "abc", "pictureDownloadCode": "x"}
        });
        assert_eq!(extract_robot_text(&pic), "");
        let text = serde_json::json!({"msgtype": "text", "text": {"content": "你好"}});
        assert_eq!(extract_robot_text(&text), "你好");
        // 缺 msgtype 的历史形状仍按文本处理
        let legacy = serde_json::json!({"text": {"content": "老形状"}});
        assert_eq!(extract_robot_text(&legacy), "老形状");
    }

    /// 附件 MIME 映射：bmp 曾被错标成 image/gif，wav/m4a 被错标成 audio/mpeg。
    #[test]
    fn upload_media_mime_matches_extension() {
        assert_eq!(media_mime_for_ext("jpg"), ("image/jpeg", "image"));
        assert_eq!(media_mime_for_ext("png"), ("image/png", "image"));
        assert_eq!(media_mime_for_ext("gif"), ("image/gif", "image"));
        assert_eq!(media_mime_for_ext("bmp"), ("image/bmp", "image"));
        assert_eq!(media_mime_for_ext("wav"), ("audio/wav", "voice"));
        assert_eq!(media_mime_for_ext("m4a"), ("audio/mp4", "voice"));
        assert_eq!(media_mime_for_ext("amr"), ("audio/amr", "voice"));
        assert_eq!(media_mime_for_ext("mp4"), ("video/mp4", "video"));
        assert_eq!(
            media_mime_for_ext("pdf"),
            ("application/octet-stream", "file")
        );
    }
}
