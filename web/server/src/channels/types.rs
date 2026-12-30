//! channels 域类型：源 `src/channels/ids.ts + registry.ts + channel-config.ts` 的 Rust 平替。
//!
//! 收 `feishu/lark/wecom/weixin/dingtalk/email/mock` 七值，`telegram` 明确拒绝（本期不做）。
//! `weixin` 源为 `extensions/openclaw-weixin`（个人微信扫码渠道），本期只做 webhook 最小闭环。

use serde::{Deserialize, Serialize};

/// 支持的渠道（线形统一小写）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelKind {
    Feishu,
    Lark,
    Wecom,
    Weixin,
    Dingtalk,
    Email,
    Mock,
}

impl ChannelKind {
    /// 解析平台名；`telegram` 单独报错以便 handler 回 400 明确提示。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let v = raw.trim().to_lowercase();
        match v.as_str() {
            "feishu" => Ok(Self::Feishu),
            "lark" => Ok(Self::Lark),
            "wecom" => Ok(Self::Wecom),
            "weixin" | "wechat" => Ok(Self::Weixin),
            "dingtalk" | "ding" | "dd" => Ok(Self::Dingtalk),
            "email" => Ok(Self::Email),
            "mock" => Ok(Self::Mock),
            "telegram" => {
                Err("unsupported platform: telegram is disabled in this build".to_string())
            }
            "" => Err("platform is required".to_string()),
            other => Err(format!("unknown platform: {other}")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Feishu => "feishu",
            Self::Lark => "lark",
            Self::Wecom => "wecom",
            Self::Weixin => "weixin",
            Self::Dingtalk => "dingtalk",
            Self::Email => "email",
            Self::Mock => "mock",
        }
    }

    /// `turn_trigger / thread_source` 透传常量（拼错会静默降级，集中一处）。
    pub fn trigger(self) -> String {
        format!("im_{}", self.as_str())
    }

    /// 渠道对话初始名：`xx小Q`（`weixin/wechat→微信小Q、feishu/lark→飞书小Q、wecom→企微小Q、dingtalk→钉钉小Q、email→邮箱小Q、mock→模拟小Q`）。
    /// 只在建线程时写一次（`thread/name/set`），之后用户改名/AI 标题优先。
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Weixin => "微信小Q",
            Self::Feishu | Self::Lark => "飞书小Q",
            Self::Wecom => "企微小Q",
            Self::Dingtalk => "钉钉小Q",
            Self::Email => "邮箱小Q",
            Self::Mock => "模拟小Q",
        }
    }
}

/// 入站统一消息（源 `IMMessage` 语义子集）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IMMessage {
    pub platform: String,
    pub message_id: String,
    pub chat_id: String,
    pub user_id: String,
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub text: String,
}

impl IMMessage {
    pub fn kind(&self) -> Result<ChannelKind, String> {
        ChannelKind::parse(&self.platform)
    }
}

/// `chatId -> thread` 绑定（源 `session.ts + thread-bindings-*.ts` 平替）。
/// `platform` 为后加字段（老数据缺失即 `None`，视为未归属，不计入任何卡的已连接）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Binding {
    pub chat_id: String,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// 渠道对话工作区：thread/start cwd 唯一来源；None/空=回退默认工作区。
    /// 由 `/cwd` 命令或 `PUT /api/channels/bindings/{chatId}/cwd` 写入，`start_channel_thread` 兜底。
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub allowed_user_ids: Vec<String>,
    #[serde(default)]
    pub updated_at_ms: i64,
    /// 本会话已授权（对应 `AcceptForSession`）：同 chat 后续审批自动放行，`/reset` 清空。
    #[serde(default)]
    pub session_approved: bool,
}

impl Binding {
    pub fn new(chat_id: String) -> Self {
        Self {
            chat_id,
            platform: None,
            thread_id: None,
            model: None,
            cwd: None,
            allowed_user_ids: Vec::new(),
            updated_at_ms: now_ms(),
            session_approved: false,
        }
    }

    /// 白名单：空=放行全部（生产必须配置）。
    pub fn is_user_allowed(&self, user_id: &str) -> bool {
        if self.allowed_user_ids.is_empty() {
            return true;
        }
        self.allowed_user_ids.iter().any(|u| u == user_id)
    }
}

/// 状态快照（`GET /api/channels/status` 用）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelStatus {
    pub connected: bool,
    pub bindings: usize,
    pub platforms: Vec<String>,
    /// 已登录微信账号数（`GET /api/channels/weixin/accounts` 明细）。
    #[serde(default)]
    pub weixin_accounts: usize,
    /// 已配置飞书账号数（`GET /api/channels/feishu/accounts` 明细）。
    #[serde(default)]
    pub feishu_accounts: usize,
    /// 已配置企微账号数（`GET /api/channels/wecom/accounts` 明细）。
    #[serde(default)]
    pub wecom_accounts: usize,
    /// 已配置钉钉账号数（`GET /api/channels/dingtalk/accounts` 明细）。
    #[serde(default)]
    pub dingtalk_accounts: usize,
    /// 邮箱 SMTP 是否已配置（`GET /api/channels/email/config` 明细）。
    #[serde(default)]
    pub email_configured: bool,
    /// 已验证收件邮箱数（`GET /api/channels/email/binding` 明细，0/1）。
    #[serde(default)]
    pub email_bindings: usize,
    /// 渠道内 IM 授权开关：`true=prompt`（`Y/N/YS/NS`），`false=deny` 一律拒绝。
    /// 对应 `CODEX_CHANNELS_APPROVAL` / `--channels-approval`。
    #[serde(default)]
    pub approval_prompt: bool,
    /// 当前在等人工的 `chat` 数（`ApprovalHub` 常驻计数）。
    #[serde(default)]
    pub approval_pending: usize,
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rejects_telegram() {
        let e = ChannelKind::parse("telegram").unwrap_err();
        assert!(e.contains("disabled"));
    }

    #[test]
    fn allowlist_empty_allows_all() {
        let b = Binding::new("c1".to_string());
        assert!(b.is_user_allowed("anyone"));
    }

    #[test]
    fn binding_platform_defaults_none_and_compat() {
        // 老数据无 platform 反序列化为 None（视为未归属）。
        let b: Binding = serde_json::from_value(serde_json::json!({"chatId": "c1"})).expect("json");
        assert!(b.platform.is_none());
        // 新数据携带 platform。
        let b2: Binding =
            serde_json::from_value(serde_json::json!({"chatId": "c2", "platform": "weixin"}))
                .expect("json");
        assert_eq!(b2.platform.as_deref(), Some("weixin"));
    }
}
