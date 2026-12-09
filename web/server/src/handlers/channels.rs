//! 渠道 REST：`POST /api/channels/webhook/{platform}`、
//! `GET /api/channels/status`、`GET /api/channels/bindings`、
//! 微信扫码：`POST /api/channels/weixin/qrcode`（取码）、
//! `GET /api/channels/weixin/qrcode/{session_key}`（单次轮询）、
//! `POST /api/channels/weixin/qrcode/{session_key}/verify`（配对码）、
//! `GET /api/channels/weixin/accounts`、`DELETE /api/channels/weixin/accounts/{account_id}`。
//! 飞书：`POST/GET /api/channels/feishu/accounts`、`DELETE /api/channels/feishu/accounts/{account_id}`。
//! 企微：`POST/GET /api/channels/wecom/accounts`、`DELETE /api/channels/wecom/accounts/{account_id}`。
//! 钉钉：`POST/GET /api/channels/dingtalk/accounts`、`DELETE /api/channels/dingtalk/accounts/{account_id}`。
//! 邮箱：`GET/POST /api/channels/email/config`（SMTP 发信配置，密码永不回显）、
//! `GET /api/channels/email/binding` + `POST /api/channels/email/code` + `POST /api/channels/email/verify` + `DELETE /api/channels/email/binding`。

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};

use crate::channels::{feishu::FeishuParse, mock};
use crate::channels::{ChannelKind, IMMessage};
use crate::infra::state::AppState;

fn err(status: StatusCode, msg: impl std::fmt::Display) -> axum::response::Response {
    (status, Json(serde_json::json!({"error": msg.to_string()}))).into_response()
}

/// `GET /api/channels/status`。
pub async fn channels_status(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.status_snapshot().await).into_response()
}

/// `GET /api/channels/bindings`。
pub async fn list_bindings(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.list_bindings().await).into_response()
}

/// `GET /api/channels/bindings/{chat_id}`：单绑定（含 cwd），无绑定回 404。
pub async fn get_binding(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let chat = chat_id.trim();
    if chat.is_empty() {
        return err(StatusCode::BAD_REQUEST, "chatId is required");
    }
    match s.channels.get_binding(chat).await {
        Some(b) => Json(b).into_response(),
        None => err(StatusCode::NOT_FOUND, "binding not found"),
    }
}

/// `PUT /api/channels/bindings/{chat_id}/cwd`：`{cwd}` 为空=清空回默认，需绝对路径。
pub async fn update_binding_cwd(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(chat_id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let cwd = body
        .get("cwd")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    match s.channels.set_binding_cwd(chat_id.trim(), &cwd).await {
        Ok(b) => Json(b).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// `POST /api/channels/webhook/{platform}`：IM 入站统一入口，3s 内先 ACK 再跑 turn 由 manager 保证串行。
pub async fn channel_webhook(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(platform): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let kind = match ChannelKind::parse(&platform) {
        Ok(k) => k,
        Err(e) => {
            if e.contains("disabled") {
                return err(StatusCode::BAD_REQUEST, e);
            }
            return err(StatusCode::BAD_REQUEST, e);
        }
    };
    // 飞书 URL 校验挑战直接回包，不进 turn。
    if kind == ChannelKind::Feishu || kind == ChannelKind::Lark {
        match crate::channels::feishu::parse_feishu_webhook(&body) {
            Ok(FeishuParse::Challenge(c)) => {
                return Json(serde_json::json!({"challenge": c})).into_response();
            }
            Ok(FeishuParse::Message(m)) => return dispatch(s, m).await,
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        }
    }
    if kind == ChannelKind::Mock {
        let m = mock::parse_mock_inbound(&body);
        return dispatch(s, m).await;
    }
    if kind == ChannelKind::Weixin {
        match crate::channels::weixin::parse_weixin_webhook(&body) {
            Ok(m) => return dispatch(s, m).await,
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        }
    }
    if kind == ChannelKind::Wecom {
        match crate::channels::wecom::parse_wecom_webhook(&body) {
            Ok(m) => return dispatch(s, m).await,
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        }
    }
    if kind == ChannelKind::Dingtalk {
        match crate::channels::dingtalk::parse_dingtalk_webhook(&body) {
            Ok(m) => return dispatch(s, m).await,
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        }
    }
    if kind == ChannelKind::Email {
        return err(
            StatusCode::BAD_REQUEST,
            "email is outbound-only: no inbound webhook (use cron/push to send)",
        );
    }
    // 兜底：未知形状按通用调试处理（理论不可达，防御）。
    let msg = IMMessage {
        platform: kind.as_str().to_string(),
        message_id: body
            .get("messageId")
            .or_else(|| body.get("message_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("wecom-msg-1")
            .to_string(),
        chat_id: body
            .get("chatId")
            .or_else(|| body.get("chat_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("wecom-chat")
            .to_string(),
        user_id: body
            .get("userId")
            .or_else(|| body.get("user_id"))
            .and_then(|v| v.as_str())
            .unwrap_or("wecom-user")
            .to_string(),
        user_name: None,
        text: body
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
    };
    dispatch(s, msg).await
}

/// `POST /api/channels/weixin/qrcode`：取码建会话，返回 `{sessionKey, qrcodeUrl}`。
pub async fn weixin_start_qr(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match s.channels.weixin_start_qr().await {
        Ok((key, url)) => Json(serde_json::json!({
            "sessionKey": key,
            "qrcodeUrl": url,
            "message": "用手机微信扫描二维码确认连接。",
        }))
        .into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `GET /api/channels/weixin/qrcode/{session_key}`：单次长轮询查扫码状态，前端串行调用。
pub async fn weixin_poll_qr(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.weixin_poll_qr(session_key.trim()).await).into_response()
}

/// `POST /api/channels/weixin/qrcode/{session_key}/verify`：`{code}` 配对码暂存，waiting 下次轮询携带。
pub async fn weixin_verify_qr(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(session_key): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let code = body
        .get("code")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    match s
        .channels
        .weixin_submit_verify(session_key.trim(), &code)
        .await
    {
        Ok(()) => Json(serde_json::json!({"ok": true})).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// `GET /api/channels/weixin/accounts`：公开账号列表（无 token）。
pub async fn list_weixin_accounts(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.list_weixin_accounts().await).into_response()
}

/// `DELETE /api/channels/weixin/accounts/{account_id}`：解绑（轮询自停，token/游标同步清理）。
pub async fn delete_weixin_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if s.channels.delete_weixin_account(account_id.trim()).await {
        Json(serde_json::json!({"ok": true})).into_response()
    } else {
        err(StatusCode::NOT_FOUND, "account not found")
    }
}

/// `POST /api/channels/feishu/accounts`：`{appId, appSecret}` 校验落盘并起 WS，返回公开账号。
pub async fn create_feishu_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let app_id = body
        .get("appId")
        .or_else(|| body.get("app_id"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let app_secret = body
        .get("appSecret")
        .or_else(|| body.get("app_secret"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    match s.channels.register_feishu(&app_id, &app_secret).await {
        Ok(acc) => Json(acc).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `GET /api/channels/feishu/accounts`：公开账号列表（无 secret）。
pub async fn list_feishu_accounts(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.list_feishu_accounts().await).into_response()
}

/// `DELETE /api/channels/feishu/accounts/{account_id}`：解绑（WS 自停，token 缓存同步清理）。
pub async fn delete_feishu_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if s.channels.delete_feishu_account(account_id.trim()).await {
        Json(serde_json::json!({"ok": true})).into_response()
    } else {
        err(StatusCode::NOT_FOUND, "account not found")
    }
}

/// `POST /api/channels/wecom/accounts`：Bot `{botId, secret}` 或 Agent `{corpId/corpSecret/agentId/token/encodingAESKey}`。
/// 双模式可共存（源 `accounts.ts`）：同 `accountId` 合并落盘；Bot 走 WS 握手校验，Agent 走 `gettoken` 校验。
pub async fn create_wecom_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let str_of = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = body.get(*k).and_then(|v| v.as_str()) {
                if !v.trim().is_empty() {
                    return v.trim().to_string();
                }
            }
        }
        String::new()
    };
    let account_id = str_of(&["accountId", "account_id"]);
    let bot_id = str_of(&["botId", "bot_id"]);
    let secret = str_of(&["secret"]);
    let corp_id = str_of(&["corpId", "corp_id", "corpid"]);
    let corp_secret = str_of(&["corpSecret", "corp_secret", "corpsecret"]);
    let agent_id = str_of(&["agentId", "agent_id", "agentid"]);
    let token = str_of(&["token"]);
    let encoding_aes_key = str_of(&["encodingAESKey", "encoding_aes_key", "encodingAesKey"]);
    // Agent 优先（corpId+corpSecret 在即按 Agent 注册，Bot 字段合并）。
    if !corp_id.is_empty() && !corp_secret.is_empty() {
        match s
            .channels
            .register_wecom_agent(
                &account_id,
                &corp_id,
                &corp_secret,
                &agent_id,
                &token,
                &encoding_aes_key,
                &bot_id,
                &secret,
            )
            .await
        {
            Ok(acc) => return Json(acc).into_response(),
            Err(e) => return err(StatusCode::BAD_GATEWAY, e),
        }
    }
    match s.channels.register_wecom(&bot_id, &secret).await {
        Ok(acc) => Json(acc).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `GET /api/channels/wecom/accounts`：公开账号列表（无 secret）。
pub async fn list_wecom_accounts(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.list_wecom_accounts().await).into_response()
}

/// `DELETE /api/channels/wecom/accounts/{account_id}`：解绑（WS 自停）。
pub async fn delete_wecom_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if s.channels.delete_wecom_account(account_id.trim()).await {
        Json(serde_json::json!({"ok": true})).into_response()
    } else {
        err(StatusCode::NOT_FOUND, "account not found")
    }
}

async fn dispatch(s: AppState, msg: IMMessage) -> axum::response::Response {
    let kind = msg.kind().unwrap_or(ChannelKind::Mock);
    let chat_id = msg.chat_id.clone();
    match s.channels.handle_inbound(msg).await {
        Ok(reply) => {
            // webhook 回调模式兜底真发（WS 模式走常驻循环，不依赖这里；无账号时静默跳过）。
            if kind == ChannelKind::Feishu
                || kind == ChannelKind::Lark
                || kind == ChannelKind::Wecom
                || kind == ChannelKind::Dingtalk
            {
                s.channels.proactive_send(kind, &chat_id, &reply.text).await;
                s.channels
                    .proactive_send_files(kind, &chat_id, &reply.attachments)
                    .await;
            }
            Json(serde_json::json!({"ok": true, "reply": reply.text})).into_response()
        }
        Err(e) if e.starts_with("duplicate:") => {
            Json(serde_json::json!({"ok": true, "deduplicated": true})).into_response()
        }
        Err(e) if e.starts_with("denied:") => err(StatusCode::FORBIDDEN, e),
        Err(e) if e.contains("dial upstream") || e.contains("upstream closed") => {
            err(StatusCode::BAD_GATEWAY, e)
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// `POST /api/channels/dingtalk/accounts`：`{clientId, clientSecret}` 校验落盘并起 Stream，返回公开账号。
pub async fn create_dingtalk_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let str_of = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = body.get(*k).and_then(|v| v.as_str()) {
                if !v.trim().is_empty() {
                    return v.trim().to_string();
                }
            }
        }
        String::new()
    };
    let client_id = str_of(&["clientId", "client_id", "appKey", "app_key"]);
    let client_secret = str_of(&["clientSecret", "client_secret", "appSecret", "app_secret"]);
    match s
        .channels
        .register_dingtalk(&client_id, &client_secret)
        .await
    {
        Ok(acc) => Json(acc).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `GET /api/channels/dingtalk/accounts`：公开账号列表（无 secret）。
pub async fn list_dingtalk_accounts(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.list_dingtalk_accounts().await).into_response()
}

/// `DELETE /api/channels/dingtalk/accounts/{account_id}`：解绑（Stream 自停，token 缓存同步清理）。
pub async fn delete_dingtalk_account(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(account_id): Path<String>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if s.channels.delete_dingtalk_account(account_id.trim()).await {
        Json(serde_json::json!({"ok": true})).into_response()
    } else {
        err(StatusCode::NOT_FOUND, "account not found")
    }
}

/// `GET /api/channels/email/config`：SMTP 公开配置（无密码）。
pub async fn get_email_config(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.channels.email_smtp_public().await).into_response()
}

/// `POST /api/channels/email/config`：`{host, port, secure, user, pass, fromName?}` 校验连通后落盘。
pub async fn set_email_config(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let str_of = |keys: &[&str]| -> String {
        for k in keys {
            if let Some(v) = body.get(*k).and_then(|v| v.as_str()) {
                if !v.trim().is_empty() {
                    return v.trim().to_string();
                }
            }
        }
        String::new()
    };
    let host = str_of(&["host"]);
    let user = str_of(&["user", "username"]);
    let pass = str_of(&["pass", "password"]);
    let from_name = {
        let v = str_of(&["fromName", "from_name", "fromname"]);
        if v.is_empty() {
            None
        } else {
            Some(v)
        }
    };
    // 端口：非法/越界一律 400，不能 `as u16` 静默截断（70000 -> 4464）。
    let port = match body.get("port") {
        None | Some(serde_json::Value::Null) => 587,
        Some(v) => match v.as_u64() {
            Some(n) if (1..=65535).contains(&n) => n as u16,
            _ => {
                return err(
                    StatusCode::BAD_REQUEST,
                    "port 必须是 1-65535 的整数",
                )
            }
        },
    };
    let secure = body
        .get("secure")
        .and_then(|v| v.as_bool())
        .unwrap_or_else(|| {
            body.get("secure")
                .and_then(|v| v.as_str())
                .map(|s| s == "true" || s == "1")
                .unwrap_or(false)
        });
    match s
        .channels
        .set_email_smtp(&host, port, secure, &user, &pass, from_name)
        .await
    {
        Ok(cfg) => Json(cfg).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `GET /api/channels/email/binding`：已验证收件邮箱（0/1）。
pub async fn get_email_binding(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match s.channels.email_binding().await {
        Some(b) => Json(b).into_response(),
        None => err(StatusCode::NOT_FOUND, "email not bound"),
    }
}

/// `POST /api/channels/email/code`：`{email}` 发 6 位验证码（SMTP 必须已配）。
pub async fn send_email_code(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let email = body
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    match s.channels.email_send_code(&email).await {
        Ok(()) => Json(serde_json::json!({"ok": true})).into_response(),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

/// `POST /api/channels/email/verify`：`{email, code}` 校验后绑定（覆盖式单条）。
pub async fn verify_email_binding(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<serde_json::Value>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let email = body
        .get("email")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let code = body
        .get("code")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    match s.channels.email_verify_and_bind(&email, &code).await {
        Ok(b) => Json(b).into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// `DELETE /api/channels/email/binding`：解绑收件邮箱。
pub async fn delete_email_binding(
    State(s): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if s.channels.delete_email_binding().await {
        Json(serde_json::json!({"ok": true})).into_response()
    } else {
        err(StatusCode::NOT_FOUND, "email not bound")
    }
}
