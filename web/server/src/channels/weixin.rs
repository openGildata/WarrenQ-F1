//! 微信助手适配器（不引 IM SDK，直调 ilink HTTP JSON）：
//!
//! 源 `extensions/openclaw-weixin` 的 Rust 平替：
//! `src/api/types.ts`（协议类型）+ `src/api/api.ts`（ilink 客户端）+
//! `src/auth/login-qr.ts`（扫码）+ `src/auth/accounts.ts`（账号落盘）+
//! `src/messaging/inbound.ts`（context_token）+ `src/messaging/send.ts`（发送）+
//! `src/monitor/monitor.ts`（getupdates 常驻）+ `src/storage/sync-buf.ts`（游标）+
//! `src/outbound-chunker.ts`（4000 分片）。
//!
//! 本文件负责 webhook 解析、扫码会话和常驻状态。文件附件使用原生 iLink CDN 投递。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::types::{now_ms, IMMessage};
use super::weixin_accounts::{StoredWeixinAccount, WeixinAccountPublic, WeixinAccountStore};

mod attachment;

// ── 常量（对齐源实现） ──

/// 扫码固定基址（源 `login-qr.ts:FIXED_BASE_URL`）。
pub const QR_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
/// 默认业务基址（源 `accounts.ts:DEFAULT_BASE_URL`）。
pub const DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";
/// ilink bot 类型（源 `DEFAULT_ILINK_BOT_TYPE`）。
const BOT_TYPE: &str = "3";
/// 会话超时：-14（源 `session-guard.ts:SESSION_EXPIRED_ERRCODE`）。
const SESSION_EXPIRED_ERRCODE: i64 = -14;
/// 扫码会话 TTL 5 分钟（源 `ACTIVE_LOGIN_TTL_MS`）。
const QR_TTL_MS: i64 = 5 * 60_000;
/// 二维码最大自动刷新 3 次（源 `MAX_QR_REFRESH_COUNT`）。
const QR_MAX_REFRESH: u32 = 3;
/// QR 长轮询 35s（源 `QR_LONG_POLL_TIMEOUT_MS`）。
const QR_POLL_TIMEOUT_MS: u64 = 35_000;
/// getUpdates 长轮询 35s（源 `DEFAULT_LONG_POLL_TIMEOUT_MS`）。
const UPDATES_POLL_TIMEOUT_MS: u64 = 35_000;
/// 普通 API 超时 15s（源 `DEFAULT_API_TIMEOUT_MS`）。
const API_TIMEOUT_MS: u64 = 15_000;
/// ilink 应用标识（源 `package.json:ilink_appid = "bot"`）。
const ILINK_APP_ID: &str = "bot";
/// 客户端版本：对齐源 2.4.3 → 0x00020403（源 `buildClientVersion`）。
const ILINK_APP_CLIENT_VERSION: u32 = (2 << 16) | (4 << 8) | 3;
/// 上报身份（UA 式，源 `bot_agent` 语义，固定本构建）。
const BOT_AGENT: &str = "XiaoQWeixin/0.1.0";
/// 出站分片上限（源 `outbound-chunker.ts` 保守值）。
pub const OUTBOUND_CHUNK_LIMIT: usize = 4000;

// ── webhook 解析（调试入口保留） ──

/// 解析微信回调：兼容 `event/message` 裸体 + 通用 `{chatId,text}` 调试形状。
pub fn parse_weixin_webhook(body: &serde_json::Value) -> Result<IMMessage, String> {
    // ilink `getupdates` 对齐：`message` 或 `event.message` 包一层时先拆开，否则按顶层调试形状读。
    let msg = body
        .get("message")
        .or_else(|| body.get("event").and_then(|e| e.get("message")))
        .unwrap_or(body);
    // 顶层 `event` 本身就是消息体时（如 `event.from_user_id`），优先用它。
    let evt = body.get("event").unwrap_or(msg);
    let message_id = string_or_number(msg, &["messageId", "message_id"])
        .or_else(|| string_or_number(evt, &["messageId", "message_id"]))
        .or_else(|| string_or_number(body, &["messageId", "message_id"]))
        .unwrap_or_else(|| "weixin-msg-1".to_string());
    let chat_id = pick_str(
        msg,
        &["chatId", "chat_id", "from_user_id", "to_user_id"],
        "weixin-chat",
    )
    .or_else(|| {
        evt.get("sender")
            .and_then(|s| {
                s.get("user_id")
                    .or_else(|| s.get("open_id"))
                    .and_then(|v| v.as_str())
                    .map(|v| v.to_string())
            })
            .filter(|v| !v.trim().is_empty())
    })
    .unwrap_or_else(|| "weixin-chat".to_string());
    let user_id = pick_str(
        msg,
        &["userId", "user_id", "from_user_id", "sender_id"],
        "weixin-user",
    )
    .or_else(|| pick_str(evt, &["userId", "user_id", "from_user_id"], ""))
    .filter(|v| !v.trim().is_empty())
    .unwrap_or_else(|| "weixin-user".to_string());
    let user_name = body
        .get("userName")
        .or_else(|| body.get("user_name"))
        .and_then(|v| v.as_str())
        .map(|v| v.to_string());
    let text = extract_weixin_text(msg, evt);
    if message_id.trim().is_empty() {
        return Err("messageId is required".to_string());
    }
    Ok(IMMessage {
        platform: "weixin".to_string(),
        message_id,
        chat_id,
        user_id,
        user_name,
        text,
    })
}

fn pick_str(body: &serde_json::Value, keys: &[&str], fallback: &str) -> Option<String> {
    for k in keys {
        if let Some(v) = body.get(*k).and_then(|v| v.as_str()) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    if fallback.is_empty() {
        return None;
    }
    Some(fallback.to_string())
}

fn string_or_number(body: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = body.get(*k) {
            if let Some(s) = v.as_str() {
                let s = s.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            } else if let Some(n) = v.as_u64() {
                return Some(n.to_string());
            } else if let Some(n) = v.as_i64() {
                return Some(n.to_string());
            }
        }
    }
    None
}

/// 取文本：`text/content` 直读，缺失时从 `item_list[type=1].text_item.text` 提取（源 `process-message.ts:extractTextBody` 平替）。
fn extract_weixin_text(msg: &serde_json::Value, evt: &serde_json::Value) -> String {
    for b in [msg, evt] {
        if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
            if !t.is_empty() {
                return t.to_string();
            }
        }
        if let Some(c) = b.get("content").and_then(|v| v.as_str()) {
            if !c.is_empty() {
                // `content` 可能为 JSON 字符串 `{"text":"..."}`（沿用飞书提取语义）。
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(c) {
                    if let Some(t) = v.get("text").and_then(|t| t.as_str()) {
                        return t.to_string();
                    }
                }
                return c.to_string();
            }
        }
        if let Some(items) = b.get("item_list").and_then(|v| v.as_array()) {
            for item in items {
                let ty = item.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
                if ty == 1 {
                    if let Some(t) = item
                        .get("text_item")
                        .and_then(|t| t.get("text"))
                        .and_then(|v| v.as_str())
                    {
                        return t.to_string();
                    }
                }
            }
        }
    }
    String::new()
}

/// 超长按 4000 字符分片（源 `outbound-chunker.ts:chunkWeixinText` 保守值，不放大到平台未证实上限）。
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

// ── ilink HTTP 客户端（源 `src/api/api.ts` 平替） ──

fn ensure_trailing_slash(url: &str) -> String {
    if url.ends_with('/') {
        url.to_string()
    } else {
        format!("{url}/")
    }
}

/// 简易 base64（标准表，无新增依赖；仅用于短 ASCII 如 UIN）。
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    let mut i = 0;
    while i < input.len() {
        let b0 = input[i] as u32;
        let b1 = if i + 1 < input.len() {
            input[i + 1] as u32
        } else {
            0
        };
        let b2 = if i + 2 < input.len() {
            input[i + 2] as u32
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if i + 1 < input.len() {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < input.len() {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

/// `X-WECHAT-UIN`：随机 uint32 十进制串的 base64（源 `randomWechatUin`）。
fn random_wechat_uin() -> String {
    let b = uuid::Uuid::new_v4();
    let bytes = b.as_bytes();
    let n = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    base64_encode(n.to_string().as_bytes())
}

fn base_info() -> serde_json::Value {
    serde_json::json!({ "channel_version": "0.1.0", "bot_agent": BOT_AGENT })
}

async fn api_post(
    http: &reqwest::Client,
    base_url: &str,
    endpoint: &str,
    token: Option<&str>,
    body: serde_json::Value,
    timeout_ms: u64,
    label: &str,
) -> Result<String, String> {
    let url = format!("{}{}", ensure_trailing_slash(base_url), endpoint);
    let mut req = http
        .post(&url)
        .header("Content-Type", "application/json")
        .header("AuthorizationType", "ilink_bot_token")
        .header("X-WECHAT-UIN", random_wechat_uin())
        .header("iLink-App-Id", ILINK_APP_ID)
        .header(
            "iLink-App-ClientVersion",
            ILINK_APP_CLIENT_VERSION.to_string(),
        )
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .body(serde_json::to_string(&body).map_err(|e| format!("{label} encode: {e}"))?);
    if let Some(t) = token.map(str::trim).filter(|t| !t.is_empty()) {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("{label} network: {e}"))?;
    let status = res.status();
    let text = res.text().await.map_err(|e| format!("{label} body: {e}"))?;
    if !status.is_success() {
        return Err(format!("{label} {status}: {}", truncate(&text, 300)));
    }
    Ok(text)
}

async fn api_get(
    http: &reqwest::Client,
    base_url: &str,
    endpoint: &str,
    timeout_ms: u64,
    label: &str,
) -> Result<String, String> {
    let url = format!("{}{}", ensure_trailing_slash(base_url), endpoint);
    let text = http
        .get(&url)
        .header("iLink-App-Id", ILINK_APP_ID)
        .header(
            "iLink-App-ClientVersion",
            ILINK_APP_CLIENT_VERSION.to_string(),
        )
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .send()
        .await
        .map_err(|e| format!("{label} network: {e}"))?
        .text()
        .await
        .map_err(|e| format!("{label} body: {e}"))?;
    Ok(text)
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n).collect::<String>())
    }
}

/// 取码（源 `fetchQRCode`）：`POST ilink/bot/get_bot_qrcode?bot_type=3`。
async fn fetch_qrcode(
    http: &reqwest::Client,
    local_tokens: &[String],
) -> Result<(String, String), String> {
    let raw = api_post(
        http,
        QR_BASE_URL,
        &format!("ilink/bot/get_bot_qrcode?bot_type={BOT_TYPE}"),
        None,
        serde_json::json!({ "local_token_list": local_tokens }),
        API_TIMEOUT_MS,
        "fetchQRCode",
    )
    .await?;
    let v: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("fetchQRCode decode: {e}"))?;
    let qrcode = v
        .get("qrcode")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let img = v
        .get("qrcode_img_content")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if qrcode.is_empty() || img.is_empty() {
        return Err("fetchQRCode: empty qrcode".to_string());
    }
    Ok((qrcode, img))
}

/// 扫码状态（源 `pollQRStatus`，单次长轮询；网络超时按 `wait` 处理继续轮询）。
async fn poll_qr_status(
    http: &reqwest::Client,
    base_url: &str,
    qrcode: &str,
    verify_code: Option<&str>,
) -> Result<QrStatusResponse, String> {
    let mut endpoint = format!("ilink/bot/get_qrcode_status?qrcode={}", url_encode(qrcode));
    if let Some(c) = verify_code.map(str::trim).filter(|c| !c.is_empty()) {
        endpoint.push_str(&format!("&verify_code={}", url_encode(c)));
    }
    match api_get(
        http,
        base_url,
        &endpoint,
        QR_POLL_TIMEOUT_MS,
        "pollQRStatus",
    )
    .await
    {
        Ok(raw) => serde_json::from_str::<QrStatusResponse>(&raw)
            .map_err(|e| format!("pollQRStatus decode: {e}")),
        Err(e) if is_timeout(&e) => Ok(QrStatusResponse {
            status: "wait".to_string(),
            ..Default::default()
        }),
        Err(e) => {
            tracing::warn!("pollQRStatus network error, treat as wait: {e}");
            Ok(QrStatusResponse {
                status: "wait".to_string(),
                ..Default::default()
            })
        }
    }
}

fn is_timeout(e: &str) -> bool {
    e.contains("timed out") || e.contains("timeout") || e.contains("Abort")
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct QrStatusResponse {
    #[serde(default)]
    status: String,
    #[serde(default)]
    bot_token: Option<String>,
    #[serde(default)]
    ilink_bot_id: Option<String>,
    #[serde(default)]
    baseurl: Option<String>,
    #[serde(default)]
    ilink_user_id: Option<String>,
    #[serde(default)]
    redirect_host: Option<String>,
}

/// 长轮询收消息（源 `getUpdates`；客户端超时按空包处理由调用方重试）。
async fn fetch_updates(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    buf: &str,
    timeout_ms: u64,
) -> Result<UpdatesResp, String> {
    let raw = api_post(
        http,
        base_url,
        "ilink/bot/getupdates",
        token,
        serde_json::json!({ "get_updates_buf": buf, "base_info": base_info() }),
        timeout_ms,
        "getUpdates",
    )
    .await
    .map_err(|e| {
        if is_timeout(&e) {
            "TIMEOUT".to_string()
        } else {
            e
        }
    })?;
    serde_json::from_str::<UpdatesResp>(&raw).map_err(|e| format!("getUpdates decode: {e}"))
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
pub(crate) struct UpdatesResp {
    #[serde(default)]
    pub(crate) ret: Option<i64>,
    #[serde(default)]
    pub(crate) errcode: Option<i64>,
    #[serde(default)]
    pub(crate) errmsg: Option<String>,
    #[serde(default)]
    pub(crate) msgs: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub(crate) get_updates_buf: Option<String>,
    // ilink `getUpdates` 协议回包字段，仅反序列化占位，暂不参与轮询退避。
    #[serde(default)]
    #[allow(dead_code)]
    pub(crate) longpolling_timeout_ms: Option<u64>,
}

/// 发纯文本（源 `sendMessageWeixin` 单条；多分片由调用方循环）。
async fn send_text_one(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    to: &str,
    context_token: Option<&str>,
    text: &str,
) -> Result<(), String> {
    send_message_item(
        http,
        base_url,
        token,
        to,
        context_token,
        serde_json::json!({ "type": 1, "text_item": { "text": text } }),
    )
    .await
    .map(drop)
}

async fn send_message_item(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    to: &str,
    context_token: Option<&str>,
    item: serde_json::Value,
) -> Result<String, String> {
    let client_id = uuid::Uuid::new_v4().to_string();
    let mut msg = serde_json::json!({
        "from_user_id": "",
        "to_user_id": to,
        "client_id": client_id,
        "message_type": 2,
        "message_state": 2,
        "item_list": [item],
    });
    if let Some(c) = context_token.filter(|c| !c.trim().is_empty()) {
        msg["context_token"] = serde_json::Value::String(c.to_string());
    }
    api_post(
        http,
        base_url,
        "ilink/bot/sendmessage",
        token,
        serde_json::json!({ "msg": msg, "base_info": base_info() }),
        API_TIMEOUT_MS,
        "sendMessage",
    )
    .await
}

/// 分片真发（4000 上限，多片逐条；源 `outbound-chunker + send.ts` 语义）。
pub async fn send_reply_texts(
    http: &reqwest::Client,
    base_url: &str,
    token: Option<&str>,
    to: &str,
    context_token: Option<&str>,
    text: &str,
) -> Result<(), String> {
    let body = if text.trim().is_empty() {
        "(empty)".to_string()
    } else {
        text.to_string()
    };
    let chunks = split_text(&body, OUTBOUND_CHUNK_LIMIT);
    for c in &chunks {
        send_text_one(http, base_url, token, to, context_token, c).await?;
    }
    Ok(())
}

async fn notify_start(http: &reqwest::Client, base_url: &str, token: Option<&str>) {
    let _ = api_post(
        http,
        base_url,
        "ilink/bot/msg/notifystart",
        token,
        serde_json::json!({ "base_info": base_info() }),
        API_TIMEOUT_MS,
        "notifyStart",
    )
    .await;
}

// ── 扫码会话 + 常驻状态 ──

struct QrSession {
    qrcode: String,
    qrcode_url: String,
    started_at_ms: i64,
    current_base_url: String,
    pending_verify_code: Option<String>,
    refresh_count: u32,
}

/// 微信服务：账号 + 扫码会话 + context_token + sync_buf（`ChannelManager` 持有）。
pub struct WeixinService {
    accounts: WeixinAccountStore,
    sessions: tokio::sync::RwLock<HashMap<String, QrSession>>,
    ctx_tokens: tokio::sync::RwLock<HashMap<String, String>>,
    ctx_file: PathBuf,
    sync_bufs: tokio::sync::RwLock<HashMap<String, String>>,
    sync_file: PathBuf,
    http: reqwest::Client,
}

impl WeixinService {
    pub fn new(channels_file: PathBuf, http: reqwest::Client) -> Self {
        let dir = channels_file
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let accounts = WeixinAccountStore::new(dir.join("web-weixin-accounts.json"));
        let ctx_file = dir.join("web-weixin-context-tokens.json");
        let sync_file = dir.join("web-weixin-sync.json");
        let ctx_tokens = load_string_map(&ctx_file);
        let sync_bufs = load_string_map(&sync_file);
        Self {
            accounts,
            sessions: tokio::sync::RwLock::new(HashMap::new()),
            ctx_tokens: tokio::sync::RwLock::new(ctx_tokens),
            ctx_file,
            sync_bufs: tokio::sync::RwLock::new(sync_bufs),
            sync_file,
            http,
        }
    }

    #[allow(dead_code)]
    pub fn http_client(&self) -> reqwest::Client {
        self.http.clone()
    }

    // ── 账号 ──

    pub async fn list_public(&self) -> Vec<WeixinAccountPublic> {
        self.accounts.list_public().await
    }

    pub async fn get_internal(&self, account_id: &str) -> Option<StoredWeixinAccount> {
        self.accounts.get(account_id).await
    }

    pub async fn remove_account(&self, account_id: &str) -> bool {
        let existed = self.accounts.remove(account_id).await;
        // 同步清理该账号的 context_token 与 sync_buf（源 `clearWeixinAccount` 语义子集）。
        {
            let prefix = format!("{account_id}:");
            let mut ctx = self.ctx_tokens.write().await;
            ctx.retain(|k, _| !k.starts_with(&prefix));
            save_string_map(&self.ctx_file, &ctx);
        }
        {
            let mut sync = self.sync_bufs.write().await;
            sync.remove(account_id);
            save_string_map(&self.sync_file, &sync);
        }
        existed
    }

    // ── 扫码 ──

    /// 取码：调 ilink 建会话，返回 `(session_key, qrcode_url)`。
    pub async fn start_qr(&self) -> Result<(String, String), String> {
        let tokens = self.accounts.local_token_list().await;
        let (qrcode, url) = fetch_qrcode(&self.http, &tokens).await?;
        let key = uuid::Uuid::new_v4().to_string();
        let mut sessions = self.sessions.write().await;
        sessions.insert(
            key.clone(),
            QrSession {
                qrcode,
                qrcode_url: url.clone(),
                started_at_ms: now_ms(),
                current_base_url: QR_BASE_URL.to_string(),
                pending_verify_code: None,
                refresh_count: 1,
            },
        );
        Ok((key, url))
    }

    /// 轮询一次（单次长轮询；前端串行调用）。`confirmed` 时落盘账号。
    pub async fn poll_qr_once(&self, session_key: &str) -> serde_json::Value {
        let (qrcode, base_url, verify) = {
            let sessions = self.sessions.read().await;
            let Some(s) = sessions.get(session_key) else {
                return serde_json::json!({"status": "gone", "message": "当前没有进行中的登录，请重新发起。"});
            };
            if now_ms() - s.started_at_ms > QR_TTL_MS {
                return serde_json::json!({"status": "expired", "message": "二维码已过期，请重新生成。"});
            }
            (
                s.qrcode.clone(),
                s.current_base_url.clone(),
                s.pending_verify_code.clone(),
            )
        };
        let st = poll_qr_status(&self.http, &base_url, &qrcode, verify.as_deref()).await;
        let st = match st {
            Ok(v) => v,
            Err(e) => return serde_json::json!({"status": "error", "message": e}),
        };
        match st.status.as_str() {
            "wait" => serde_json::json!({"status": "wait", "message": "等待扫码…"}),
            "scaned" => {
                // 验证码正确时服务端回 scaned，顺手清掉暂存（源语义）。
                if verify.is_some() {
                    if let Some(s) = self.sessions.write().await.get_mut(session_key) {
                        s.pending_verify_code = None;
                    }
                }
                serde_json::json!({"status": "scaned", "message": "已扫码，等待手机确认…"})
            }
            "need_verifycode" => {
                serde_json::json!({"status": "need_verifycode", "message": "请输入手机微信显示的数字继续连接。"})
            }
            "verify_code_blocked" | "expired" => {
                // 自动刷新二维码（上限 3 次），同会话继续，前端换图即可。
                match self.refresh_qr(session_key).await {
                    Ok(url) => {
                        serde_json::json!({"status": "expired", "message": "二维码已刷新，请重新扫描。", "qrcodeUrl": url})
                    }
                    Err(e) => serde_json::json!({"status": "error", "message": e}),
                }
            }
            "scaned_but_redirect" => {
                if let Some(host) = st.redirect_host.as_deref().filter(|h| !h.trim().is_empty()) {
                    let new_base = format!("https://{host}");
                    if let Some(s) = self.sessions.write().await.get_mut(session_key) {
                        s.current_base_url = new_base;
                    }
                }
                serde_json::json!({"status": "scaned", "message": "已扫码（线路切换中），等待确认…"})
            }
            "binded_redirect" => {
                self.sessions.write().await.remove(session_key);
                serde_json::json!({"status": "binded_redirect", "alreadyConnected": true, "message": "已连接过此微信，无需重复连接。"})
            }
            "confirmed" => {
                let Some(bot_id) = st.ilink_bot_id.clone().filter(|s| !s.trim().is_empty()) else {
                    return serde_json::json!({"status": "error", "message": "登录失败：服务器未返回账号标识。"});
                };
                let base = st.baseurl.clone().filter(|s| !s.trim().is_empty());
                self.accounts
                    .upsert(StoredWeixinAccount {
                        account_id: bot_id.clone(),
                        user_id: st.ilink_user_id.clone(),
                        base_url: base,
                        saved_at: None,
                        token: st.bot_token.clone(),
                    })
                    .await;
                self.sessions.write().await.remove(session_key);
                serde_json::json!({"status": "confirmed", "message": "已连接到微信。", "accountId": bot_id, "userId": st.ilink_user_id})
            }
            other => {
                serde_json::json!({"status": "error", "message": format!("未知扫码状态：{other}")})
            }
        }
    }

    async fn refresh_qr(&self, session_key: &str) -> Result<String, String> {
        let count = {
            let sessions = self.sessions.read().await;
            sessions
                .get(session_key)
                .map(|s| s.refresh_count)
                .unwrap_or(0)
        };
        if count >= QR_MAX_REFRESH {
            self.sessions.write().await.remove(session_key);
            return Err("二维码多次失效，请重新发起连接。".to_string());
        }
        let tokens = self.accounts.local_token_list().await;
        let (qrcode, url) = fetch_qrcode(&self.http, &tokens).await?;
        if let Some(s) = self.sessions.write().await.get_mut(session_key) {
            s.qrcode = qrcode;
            s.qrcode_url = url.clone();
            s.started_at_ms = now_ms();
            s.pending_verify_code = None;
            s.refresh_count += 1;
        }
        Ok(url)
    }

    /// 验证码：暂存，waiting 下次轮询携带（源 `pendingVerifyCode` 语义）。
    pub async fn submit_verify(&self, session_key: &str, code: &str) -> Result<(), String> {
        let code = code.trim().to_string();
        if code.is_empty() {
            return Err("验证码为空".to_string());
        }
        let mut sessions = self.sessions.write().await;
        let Some(s) = sessions.get_mut(session_key) else {
            return Err("登录会话不存在，请重新发起。".to_string());
        };
        s.pending_verify_code = Some(code);
        Ok(())
    }

    // ── context_token（源 `inbound.ts` 内存+落盘语义） ──

    pub async fn set_context_token(&self, account_id: &str, user_id: &str, token: &str) {
        if token.trim().is_empty() {
            return;
        }
        let mut ctx = self.ctx_tokens.write().await;
        ctx.insert(format!("{account_id}:{user_id}"), token.to_string());
        save_string_map(&self.ctx_file, &ctx);
    }

    pub async fn get_context_token(&self, account_id: &str, user_id: &str) -> Option<String> {
        self.ctx_tokens
            .read()
            .await
            .get(&format!("{account_id}:{user_id}"))
            .cloned()
    }

    // ── sync_buf 游标（源 `sync-buf.ts` 语义） ──

    pub async fn load_sync_buf(&self, account_id: &str) -> String {
        self.sync_bufs
            .read()
            .await
            .get(account_id)
            .cloned()
            .unwrap_or_default()
    }

    pub async fn save_sync_buf(&self, account_id: &str, buf: &str) {
        let mut sync = self.sync_bufs.write().await;
        sync.insert(account_id.to_string(), buf.to_string());
        save_string_map(&self.sync_file, &sync);
    }

    // ── 收消息原文提取（monitor 用） ──

    /// 从 getUpdates 原文提 `(message_id, from, context_token, text)`；无文本返回空串由调用方跳过。
    pub fn extract_wire(msg: &serde_json::Value) -> (String, String, Option<String>, String) {
        let message_id = msg
            .get("message_id")
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(|s| s.to_string()))
            })
            .or_else(|| {
                msg.get("seq")
                    .and_then(|v| v.as_u64())
                    .map(|n| format!("seq-{n}"))
            })
            .unwrap_or_else(|| format!("mid-{}", now_ms()));
        let from = msg
            .get("from_user_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let ctx = msg
            .get("context_token")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let mut text = String::new();
        if let Some(items) = msg.get("item_list").and_then(|v| v.as_array()) {
            for item in items {
                let ty = item.get("type").and_then(|v| v.as_u64()).unwrap_or(0);
                if ty == 1 {
                    if let Some(t) = item
                        .get("text_item")
                        .and_then(|t| t.get("text"))
                        .and_then(|v| v.as_str())
                    {
                        text = t.to_string();
                        break;
                    }
                }
            }
        }
        (message_id, from, ctx, text)
    }

    pub async fn poll_updates(
        &self,
        base_url: &str,
        token: Option<&str>,
        buf: &str,
    ) -> Result<UpdatesResp, String> {
        let r = fetch_updates(&self.http, base_url, token, buf, UPDATES_POLL_TIMEOUT_MS).await;
        match r {
            Err(e) if e == "TIMEOUT" => Ok(UpdatesResp::default()),
            other => other,
        }
    }

    pub async fn send_texts(
        &self,
        base_url: &str,
        token: Option<&str>,
        to: &str,
        context_token: Option<&str>,
        text: &str,
    ) -> Result<(), String> {
        send_reply_texts(&self.http, base_url, token, to, context_token, text).await
    }

    pub async fn send_file(
        &self,
        base_url: &str,
        token: Option<&str>,
        to: &str,
        context_token: Option<&str>,
        path: &Path,
    ) -> Result<(), String> {
        attachment::send_file(&self.http, base_url, token, to, context_token, path).await
    }

    pub async fn announce_start(&self, base_url: &str, token: Option<&str>) {
        notify_start(&self.http, base_url, token).await;
    }

    pub fn session_expired(ret: Option<i64>, errcode: Option<i64>) -> bool {
        ret == Some(SESSION_EXPIRED_ERRCODE) || errcode == Some(SESSION_EXPIRED_ERRCODE)
    }
}

fn load_string_map(path: &PathBuf) -> HashMap<String, String> {
    let Ok(bytes) = std::fs::read(path) else {
        return HashMap::new();
    };
    serde_json::from_slice::<HashMap<String, String>>(&bytes).unwrap_or_default()
}

fn save_string_map(path: &PathBuf, map: &HashMap<String, String>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(map) {
        let _ = std::fs::write(path, bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_defaults() {
        let m = parse_weixin_webhook(&serde_json::json!({})).expect("parse");
        assert_eq!(m.platform, "weixin");
        assert_eq!(m.chat_id, "weixin-chat");
    }

    #[test]
    fn parse_debug_shape() {
        let m = parse_weixin_webhook(&serde_json::json!({
            "chatId": "wxid-1",
            "userId": "u1",
            "messageId": "m1",
            "text": "hi"
        }))
        .expect("parse");
        assert_eq!(m.chat_id, "wxid-1");
        assert_eq!(m.text, "hi");
    }

    #[test]
    fn parse_item_list_text() {
        let m = parse_weixin_webhook(&serde_json::json!({
            "message": {
                "from_user_id": "wxid-2",
                "message_id": 42,
                "item_list": [{"type": 1, "text_item": {"text": "hello"}}]
            }
        }))
        .expect("parse");
        assert_eq!(m.chat_id, "wxid-2");
        assert_eq!(m.message_id, "42");
        assert_eq!(m.text, "hello");
    }

    #[test]
    fn split_chunks() {
        let v = split_text("abcdef", 2);
        assert_eq!(v, vec!["ab", "cd", "ef"]);
    }

    #[test]
    fn wire_extract_text_only() {
        let (mid, from, _, text) = WeixinService::extract_wire(&serde_json::json!({
            "message_id": 7,
            "from_user_id": "wxid-9",
            "item_list": [{"type": 2, "image_item": {}}, {"type": 1, "text_item": {"text": "hi"}}]
        }));
        assert_eq!(mid, "7");
        assert_eq!(from, "wxid-9");
        assert_eq!(text, "hi");
    }

    #[test]
    fn base64_roundtrip_shape() {
        let s = base64_encode(b"12345");
        assert_eq!(s, "MTIzNDU=");
    }
}
