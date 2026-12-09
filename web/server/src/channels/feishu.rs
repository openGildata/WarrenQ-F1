//! 飞书适配器（重写最小版，不引 `openlark`）：
//! `appId/appSecret 换 tenant_token -> WS 建连 -> P2 帧 3s 内 ACK -> message_id 去重 -> interactive 回文`。
//!
//! 本期 MVP：webhook 解析 + interactive 卡片拼装 + WS 常驻任务骨架（无凭据时空转待命）。

use super::types::IMMessage;
use std::path::Path;
use tokio::io::AsyncReadExt;

/// 飞书 webhook 解析结果：URL 校验挑战或业务消息。
pub enum FeishuParse {
    Challenge(String),
    Message(IMMessage),
}

/// 解析飞书回调：优先 `challenge`（URL 校验），其次兼容 P2/事件裸体 + 通用 `{chatId,text}` 调试形状。
pub fn parse_feishu_webhook(body: &serde_json::Value) -> Result<FeishuParse, String> {
    if let Some(ch) = body.get("challenge").and_then(|v| v.as_str()) {
        if ch.trim().is_empty() {
            return Err("empty challenge".to_string());
        }
        return Ok(FeishuParse::Challenge(ch.to_string()));
    }
    // 标准事件：`header.event_id + event.message.{message_id,chat_id,sender,sender_id,content}`。
    if let Some(event) = body.get("event") {
        let header_id = body
            .get("header")
            .and_then(|h| h.get("event_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("feishu-msg-1");
        let msg = event.get("message").unwrap_or(event);
        let message_id = msg
            .get("message_id")
            .and_then(|v| v.as_str())
            .unwrap_or(header_id);
        let chat_id = msg
            .get("chat_id")
            .and_then(|v| v.as_str())
            .unwrap_or("feishu-chat");
        let user_id = event
            .get("sender")
            .and_then(|s| s.get("sender_id"))
            .and_then(|s| s.get("user_id").or_else(|| s.get("open_id")))
            .and_then(|v| v.as_str())
            .or_else(|| msg.get("sender_id").and_then(|v| v.as_str()))
            .unwrap_or("feishu-user");
        let text = extract_feishu_text(msg);
        return Ok(FeishuParse::Message(IMMessage {
            platform: "feishu".to_string(),
            message_id: message_id.to_string(),
            chat_id: chat_id.to_string(),
            user_id: user_id.to_string(),
            user_name: None,
            text,
        }));
    }
    // 调试形状：直接 `{chatId/chat_id, text}`。
    let chat_id = body
        .get("chatId")
        .or_else(|| body.get("chat_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("feishu-chat");
    let text = body
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let message_id = body
        .get("messageId")
        .or_else(|| body.get("message_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("feishu-msg-1");
    let user_id = body
        .get("userId")
        .or_else(|| body.get("user_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("feishu-user");
    Ok(FeishuParse::Message(IMMessage {
        platform: "feishu".to_string(),
        message_id: message_id.to_string(),
        chat_id: chat_id.to_string(),
        user_id: user_id.to_string(),
        user_name: None,
        text: text.to_string(),
    }))
}

fn extract_feishu_text(msg: &serde_json::Value) -> String {
    // `content` 常为 JSON 字符串 `{"text":"..."}`。
    if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(c) {
            if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                return t.to_string();
            }
        }
        return c.to_string();
    }
    msg.get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string()
}

/// 拼 interactive 卡片（纯文本降级，Codex 回复按纯文本设计）。
pub fn build_interactive_card(text: &str) -> serde_json::Value {
    let safe = if text.trim().is_empty() {
        "(empty)".to_string()
    } else {
        text.to_string()
    };
    serde_json::json!({
        "msg_type": "interactive",
        "card": {
            "header": {"title": {"tag": "plain_text", "content": "小Q"}},
            "elements": [{"tag": "div", "text": {"tag": "lark_md", "content": safe}}]
        }
    })
}

/// 超长按 4000 字符分片（飞书文本上限宽松，与 TG 4096 对齐策略，按字符数防中文多切）。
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

/// 出站分片上限（与微信 4000 对齐）。
pub const OUTBOUND_CHUNK_LIMIT: usize = 4000;

/// 飞书开放平台基址（国内默认域，校验/发消息共用）。
pub const FEISHU_BASE_URL: &str = "https://open.feishu.cn";
const TENANT_TOKEN_PATH: &str = "/open-apis/auth/v3/tenant_access_token/internal";
const SEND_PATH: &str = "/open-apis/im/v1/messages?receive_id_type=chat_id";
const UPLOAD_FILE_PATH: &str = "/open-apis/im/v1/files";
const MAX_FILE_BYTES: u64 = 30 * 1024 * 1024;
/// tenant_token 缓存 TTL：官方 7200s，提前 10 分钟刷新。
const TOKEN_TTL_MS: i64 = 110 * 60 * 1000;

/// 飞书服务：账号 + tenant_token 缓存 + 真发送（`ChannelManager` 持有）。
pub struct FeishuService {
    accounts: super::feishu_accounts::FeishuAccountStore,
    http: reqwest::Client,
    base_url: String,
    tokens: tokio::sync::RwLock<std::collections::HashMap<String, (String, i64)>>,
}

impl FeishuService {
    pub fn new(channels_file: std::path::PathBuf, http: reqwest::Client) -> Self {
        let dir = channels_file
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let accounts =
            super::feishu_accounts::FeishuAccountStore::new(dir.join("web-feishu-accounts.json"));
        Self {
            accounts,
            http,
            base_url: FEISHU_BASE_URL.to_string(),
            tokens: tokio::sync::RwLock::new(std::collections::HashMap::new()),
        }
    }

    pub async fn list_public(&self) -> Vec<super::feishu_accounts::FeishuAccountPublic> {
        self.accounts.list_public().await
    }

    pub async fn get_internal(
        &self,
        account_id: &str,
    ) -> Option<super::feishu_accounts::StoredFeishuAccount> {
        self.accounts.get(account_id).await
    }

    pub async fn remove_account(&self, account_id: &str) -> bool {
        let existed = self.accounts.remove(account_id).await;
        if existed {
            self.tokens.write().await.remove(account_id);
        }
        existed
    }

    /// 注册：直调 `tenant_access_token` 校验 `appId/appSecret`，通过后落盘并返回公开账号。
    pub async fn register(
        &self,
        app_id: &str,
        app_secret: &str,
    ) -> Result<super::feishu_accounts::FeishuAccountPublic, String> {
        let app_id = app_id.trim().to_string();
        let secret = app_secret.trim().to_string();
        if app_id.is_empty() {
            return Err("appId 不能为空".to_string());
        }
        if secret.is_empty() {
            return Err("appSecret 不能为空".to_string());
        }
        // 先直调校验，不通过直接抛错不落盘（源 `fetchTenantAccessToken` 语义）。
        self.fetch_token_fresh(&app_id, &secret).await?;
        let stored = super::feishu_accounts::StoredFeishuAccount {
            account_id: app_id.clone(),
            app_id: app_id.clone(),
            app_secret: Some(secret),
            domain: None,
            created_at: None,
        };
        self.accounts.upsert(stored).await;
        self.accounts
            .get(&app_id)
            .await
            .map(|s| super::feishu_accounts::FeishuAccountPublic::from(&s))
            .ok_or_else(|| "register ok but account missing".to_string())
    }

    /// 取缓存 token（失效自动刷新）。
    pub async fn tenant_token(&self, account_id: &str) -> Result<String, String> {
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
            .ok_or_else(|| "feishu account not found".to_string())?;
        let secret = acc.app_secret.clone().unwrap_or_default();
        if acc.app_id.trim().is_empty() || secret.trim().is_empty() {
            return Err("feishu account has no credentials".to_string());
        }
        let tok = self.fetch_token_fresh(&acc.app_id, &secret).await?;
        self.tokens.write().await.insert(
            account_id.to_string(),
            (tok.clone(), super::types::now_ms() + TOKEN_TTL_MS),
        );
        Ok(tok)
    }

    /// 直调 `tenant_access_token`（校验 + 发消息前刷新共用）。
    async fn fetch_token_fresh(&self, app_id: &str, app_secret: &str) -> Result<String, String> {
        let url = format!("{}{TENANT_TOKEN_PATH}", self.base_url);
        let res = self
            .http
            .post(&url)
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({"app_id": app_id, "app_secret": app_secret}))
            .send()
            .await
            .map_err(|e| format!("tenant_access_token network: {e}"))?;
        let status = res.status();
        let v: serde_json::Value = res
            .json()
            .await
            .map_err(|e| format!("tenant_access_token body: {e}"))?;
        let code = v.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
        if !status.is_success() || code != 0 {
            let msg = v.get("msg").and_then(|m| m.as_str()).unwrap_or("unknown");
            return Err(format!("飞书凭据无效 (code={code}): {msg}"));
        }
        v.get("tenant_access_token")
            .and_then(|t| t.as_str())
            .map(|t| t.to_string())
            .filter(|t| !t.trim().is_empty())
            .ok_or_else(|| "tenant_access_token empty".to_string())
    }

    /// 真发送：按 4000 分片逐条 `im.message.create`（interactive 卡片）。
    pub async fn send_texts(
        &self,
        account_id: &str,
        chat_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let token = self.tenant_token(account_id).await?;
        let chunks = split_text(text, OUTBOUND_CHUNK_LIMIT);
        for c in chunks {
            if let Err(e) = self.send_one(&token, chat_id, &c).await {
                // token 失效（99991663/401）刷新一次重试。
                if token_expired(&e) {
                    self.tokens.write().await.remove(account_id);
                    let fresh = self.tenant_token(account_id).await?;
                    self.send_one(&fresh, chat_id, &c).await?;
                } else {
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    /// 上传文件并在同一会话发送原生文件消息。
    pub async fn send_file(
        &self,
        account_id: &str,
        chat_id: &str,
        path: &Path,
    ) -> Result<(), String> {
        let name: String = path
            .file_name()
            .ok_or_else(|| "飞书附件缺少文件名".to_string())?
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
            .map_err(|e| format!("无法读取飞书附件属性: {e}"))?;
        if !metadata.is_file() {
            return Err("飞书附件必须是普通文件".to_string());
        }
        check_upload_size(metadata.len())?;
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|e| format!("无法打开飞书附件: {e}"))?;
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|e| format!("无法读取飞书附件: {e}"))?;
        check_upload_size(bytes.len() as u64)?;
        let bytes = axum::body::Bytes::from(bytes);

        let mut token = self.tenant_token(account_id).await?;
        let file_key = match self.upload_file(&token, &name, bytes.clone()).await {
            Err(error) if token_expired(&error) => {
                self.tokens.write().await.remove(account_id);
                token = self.tenant_token(account_id).await?;
                self.upload_file(&token, &name, bytes).await?
            }
            result => result?,
        };
        let content = serde_json::json!({"file_key": file_key}).to_string();
        match self.send_message(&token, chat_id, "file", &content).await {
            Err(error) if token_expired(&error) => {
                self.tokens.write().await.remove(account_id);
                let fresh = self.tenant_token(account_id).await?;
                self.send_message(&fresh, chat_id, "file", &content).await
            }
            result => result,
        }
    }

    async fn upload_file(
        &self,
        token: &str,
        name: &str,
        bytes: axum::body::Bytes,
    ) -> Result<String, String> {
        let extension = Path::new(name)
            .extension()
            .and_then(|part| part.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let file_type = match extension.as_str() {
            "pdf" => "pdf",
            "doc" | "docx" => "doc",
            "xls" | "xlsx" => "xls",
            "ppt" | "pptx" => "ppt",
            _ => "stream",
        };
        let len = bytes.len() as u64;
        let part = reqwest::multipart::Part::stream_with_length(reqwest::Body::from(bytes), len)
            .file_name(name.to_string())
            .mime_str("application/octet-stream")
            .map_err(|e| format!("feishu upload multipart: {e}"))?;
        let form = reqwest::multipart::Form::new()
            .text("file_type", file_type)
            .text("file_name", name.to_string())
            .part("file", part);
        let url = format!("{}{UPLOAD_FILE_PATH}", self.base_url);
        let response = self
            .http
            .post(url)
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(60))
            .multipart(form)
            .send()
            .await
            .map_err(|e| format!("feishu upload network: {e}"))?;
        let payload = checked_response(response, "upload").await?;
        payload
            .pointer("/data/file_key")
            .and_then(|value| value.as_str())
            .filter(|key| !key.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "feishu upload empty file_key".to_string())
    }

    async fn send_one(&self, token: &str, chat_id: &str, text: &str) -> Result<(), String> {
        let card = build_interactive_card(text);
        let content = card
            .get("card")
            .map(|c| serde_json::to_string(c).unwrap_or_else(|_| "{}".to_string()))
            .unwrap_or_else(|| "{}".to_string());
        self.send_message(token, chat_id, "interactive", &content)
            .await
    }

    async fn send_message(
        &self,
        token: &str,
        chat_id: &str,
        msg_type: &str,
        content: &str,
    ) -> Result<(), String> {
        let url = format!("{}{SEND_PATH}", self.base_url);
        let res = self
            .http
            .post(&url)
            .bearer_auth(token)
            .timeout(std::time::Duration::from_secs(15))
            .json(&serde_json::json!({
                "receive_id": chat_id,
                "msg_type": msg_type,
                "content": content,
            }))
            .send()
            .await
            .map_err(|e| format!("feishu send network: {e}"))?;
        checked_response(res, "send").await?;
        Ok(())
    }
}

fn check_upload_size(bytes: u64) -> Result<(), String> {
    match bytes {
        0 => Err("飞书不支持上传空文件".to_string()),
        bytes if bytes > MAX_FILE_BYTES => Err("飞书附件不能超过 30 MB".to_string()),
        _ => Ok(()),
    }
}

fn token_expired(error: &str) -> bool {
    error.contains("99991663") || error.contains("401 Unauthorized") || error.contains("expired")
}

async fn checked_response(
    response: reqwest::Response,
    operation: &str,
) -> Result<serde_json::Value, String> {
    let status = response.status();
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|e| format!("feishu {operation} body ({status}): {e}"))?;
    let code = body.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
    if !status.is_success() || code != 0 {
        let msg = body
            .get("msg")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown");
        return Err(format!(
            "feishu {operation} failed (code={code} {status}): {msg}"
        ));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_passthrough() {
        let v = serde_json::json!({"challenge": "abc"});
        match parse_feishu_webhook(&v).expect("parse") {
            FeishuParse::Challenge(c) => assert_eq!(c, "abc"),
            FeishuParse::Message(_) => panic!("expected challenge"),
        }
    }

    #[test]
    fn card_shape() {
        let card = build_interactive_card("hi");
        assert_eq!(
            card.get("msg_type").and_then(|v| v.as_str()),
            Some("interactive")
        );
    }

    #[tokio::test]
    async fn sends_uploaded_file_to_the_configured_chat() -> Result<(), Box<dyn std::error::Error>>
    {
        use axum::body::Bytes;
        use axum::extract::Query;
        use axum::http::HeaderMap;
        use axum::routing::post;
        use axum::Json;
        use axum::Router;
        use serde_json::json;
        use serde_json::Value;
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let directory = tempfile::tempdir()?;
        let path = directory.path().join("测试报告.PDF");
        tokio::fs::write(&path, b"%PDF-fixture").await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut service = FeishuService::new(
            directory.path().join("channels.json"),
            reqwest::Client::builder().no_proxy().build()?,
        );
        service.base_url = format!("http://{}", listener.local_addr()?);
        let sent_messages = Arc::new(Mutex::new(Vec::<String>::new()));
        let mock_messages = Arc::clone(&sent_messages);
        let mock = Router::new()
            .route(
                TENANT_TOKEN_PATH,
                post(|Json(body): Json<Value>| async move {
                    assert_eq!(
                        body,
                        json!({"app_id": "app-test", "app_secret": "test-secret"})
                    );
                    Json(json!({"code": 0, "tenant_access_token": "test-token"}))
                }),
            )
            .route(
                UPLOAD_FILE_PATH,
                post(|headers: HeaderMap, body: Bytes| async move {
                    assert_eq!(headers["authorization"], "Bearer test-token");
                    assert!(headers["content-type"]
                        .to_str()
                        .is_ok_and(|value| value.starts_with("multipart/form-data; boundary=")));
                    let raw = String::from_utf8_lossy(&body);
                    assert!(raw.contains("name=\"file_type\"\r\n\r\npdf\r\n"));
                    assert!(raw.contains("name=\"file_name\"\r\n\r\n测试报告.PDF\r\n"));
                    assert!(raw.contains("name=\"file\"; filename="));
                    assert!(raw.contains("%PDF-fixture"));
                    Json(json!({"code": 0, "data": {"file_key": "file-fixture"}}))
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(
                    move |Query(query): Query<HashMap<String, String>>,
                          headers: HeaderMap,
                          Json(body): Json<Value>| {
                        let messages = Arc::clone(&mock_messages);
                        async move {
                            assert_eq!(
                                query.get("receive_id_type").map(String::as_str),
                                Some("chat_id")
                            );
                            assert_eq!(headers["authorization"], "Bearer test-token");
                            assert_eq!(body["receive_id"], "oc_fixture");
                            if body["msg_type"] == "interactive" {
                                assert!(body["content"]
                                    .as_str()
                                    .is_some_and(|text| text.contains("本轮结果")));
                                if let Ok(mut calls) = messages.lock() {
                                    calls.push("content".into());
                                }
                                return Json(json!({"code": 0}));
                            }
                            assert_eq!(
                                body,
                                json!({
                                    "receive_id": "oc_fixture",
                                    "msg_type": "file",
                                    "content": "{\"file_key\":\"file-fixture\"}",
                                })
                            );
                            if let Ok(mut calls) = messages.lock() {
                                calls.push("file".into());
                            }
                            Json(json!({"code": 0}))
                        }
                    },
                ),
            );
        let server = tokio::spawn(async move { axum::serve(listener, mock).await });
        let account = service.register("app-test", "test-secret").await?;
        let mut manager = super::super::ChannelManager::new(
            directory.path().join("channels.json"),
            "ws://127.0.0.1:1".into(),
            reqwest::Client::builder().no_proxy().build()?,
            directory.path().to_owned(),
        );
        manager.feishu = Arc::new(service);
        let sent = manager
            .send_cron_content(
                "feishu",
                None,
                Some("oc_fixture"),
                Some(&account.account_id),
                "本轮结果",
                &[path, directory.path().join("missing.pdf")],
                None,
            )
            .await;
        server.abort();
        let result = sent?;
        assert_eq!(result.sent, 2);
        assert_eq!(result.errors.len(), 1);
        assert!(result.errors[0].contains("missing.pdf"));
        let messages = sent_messages
            .lock()
            .map_err(|_| std::io::Error::other("mock lock"))?;
        assert_eq!(messages.as_slice(), ["content", "file"]);
        Ok(())
    }
}
