//! 渠道审批：IM 文本人工确认（`Y/N/YS/NS`）。
//!
//! 背景：`ChannelConn::request/wait_for_turn` 遇到上游反向 `request(id+method)`
//! 旧语义一律回 `channels: non-interactive, approval denied`，模型要写文件/跑命令
//! 的 `turn` 直接失败。本文件提供一期文本授权：支持的两种方法转 IM 提示等人回，
//! 超时默认 `Decline`（turn 继续），其余方法仍明确拒绝并提示去 `web/ui` 处理。

use std::collections::HashMap;

use tokio::sync::{oneshot, RwLock};

/// 单次审批等待超时（秒）：超时按拒绝处理，`turn` 继续。
pub const APPROVAL_WAIT_SECS: u64 = 180;

/// 人工回复（对齐 `ApprovalModal` 四档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalReply {
    Accept,
    AcceptForSession,
    Decline,
    Cancel,
}

impl ApprovalReply {
    /// 线形回包 `decision` 字符串（`command/file` 两类同形）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::AcceptForSession => "acceptForSession",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
        }
    }

    pub fn result_value(self) -> serde_json::Value {
        serde_json::json!({ "decision": self.as_str() })
    }
}

/// 解析 IM 文本为人工决策；非授权文本返回 `None`（调用方当普通消息走 turn）。
pub fn parse_approval_reply(text: &str) -> Option<ApprovalReply> {
    let t = text.trim().to_lowercase();
    match t.as_str() {
        "y" | "yes" | "同意" | "允许" | "批准" | "好" | "可以" | "确认" => {
            Some(ApprovalReply::Accept)
        }
        "ys" | "本会话允许" | "会话允许" | "记住" | "总是允许" | "本会话记住" => {
            Some(ApprovalReply::AcceptForSession)
        }
        "n" | "no" | "拒绝" | "不同意" | "不允许" | "不行" | "否" | "不同意执行" => {
            Some(ApprovalReply::Decline)
        }
        "ns" | "拒绝并中断" | "中断" | "取消" | "cancel" => Some(ApprovalReply::Cancel),
        _ => None,
    }
}

pub fn is_approval_text(text: &str) -> bool {
    parse_approval_reply(text).is_some()
}

/// 一期仅人工处理这两类（`decision` 回包同形）；`permissions` 走工作区信任自动放行，
/// 其余（问答/elicitation/legacy）仍走拒绝并提示去 `web/ui`，缺口显式列出不硬做。
pub fn is_supported_approval_method(method: &str) -> bool {
    method == "item/commandExecution/requestApproval" || method == "item/fileChange/requestApproval"
}

/// 新版 `item/permissions/requestApproval` 是否可走工作区信任自动放行。
/// `cwd` 内纯写请求直接返回 grant（与定时 `cron/approval` 同形），越界/含网/含读返回 `None`。
pub fn trusted_grant_for_cwd(
    params: &serde_json::Value,
    cwd: &std::path::Path,
) -> Option<serde_json::Value> {
    let paths = crate::cron::approval::requested_write_paths(params, cwd)?;
    Some(serde_json::json!({"permissions": {"fileSystem": {"write": paths}}, "scope": "turn"}))
}

/// 信任拒：与定时同形空授权（turn 继续走降级，不抛错中断）。
pub fn deny_permissions_value() -> serde_json::Value {
    crate::cron::approval::deny_permissions()
}

pub fn approval_label(method: &str) -> &str {
    if method.contains("commandExecution") {
        "执行命令"
    } else if method.contains("fileChange") {
        "写文件"
    } else {
        method
    }
}

fn str_field(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(|x| x.as_str()) {
            let s = s.trim();
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

/// 审批提示文案（纯文本，一期全渠道兜底；飞书卡片按钮放二期）。
pub fn approval_prompt_text(
    method: &str,
    params: &serde_json::Value,
    chat_id: &str,
    timeout_secs: u64,
) -> String {
    let label = approval_label(method);
    let command = str_field(params, &["command"]);
    let cwd = str_field(params, &["cwd"]);
    let reason = str_field(params, &["reason"]);
    let grant_root = params
        .get("grantRoot")
        .or_else(|| params.get("grant_root"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut lines = vec![format!("【需授权】{label} chat={chat_id}")];
    if let Some(c) = command {
        let short: String = c.chars().take(300).collect();
        lines.push(format!("命令: {short}"));
    }
    if let Some(c) = cwd {
        lines.push(format!("cwd: {c}"));
    }
    if let Some(r) = reason {
        let short: String = r.chars().take(300).collect();
        lines.push(format!("原因: {short}"));
    }
    if let Some(g) = grant_root {
        lines.push(format!("grantRoot: {g}"));
    }
    lines.push(format!(
        "回复 Y批准 / N拒绝 / YS本会话允许 / NS拒绝并中断（{timeout_secs}s超时=拒绝，turn继续）"
    ));
    lines.push("详情去 web/ui 同 thread 弹窗确认（command/file 全量参数）".to_string());
    lines.join("\n")
}

/// 待人工队列：`chat_id -> 一次性应答器`（单 chat 串行，同时最多一笔在等）。
pub struct ApprovalHub {
    inner: RwLock<HashMap<String, oneshot::Sender<ApprovalReply>>>,
}

impl ApprovalHub {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    pub async fn insert(&self, chat_id: &str, tx: oneshot::Sender<ApprovalReply>) {
        self.inner.write().await.insert(chat_id.to_string(), tx);
    }

    pub async fn take(&self, chat_id: &str) -> Option<oneshot::Sender<ApprovalReply>> {
        self.inner.write().await.remove(chat_id)
    }

    pub async fn has(&self, chat_id: &str) -> bool {
        self.inner.read().await.contains_key(chat_id)
    }

    pub async fn len(&self) -> usize {
        self.inner.read().await.len()
    }
}

/// `CODEX_CHANNELS_APPROVAL=prompt|1|true|yes|y` 显式开渠道内 IM 授权，默认 `deny`。
/// 单一来源：`infra::config` 与 `ChannelManager::new` 共用，避免两处解析漂移。
pub fn approval_prompt_from_env() -> bool {
    std::env::var("CODEX_CHANNELS_APPROVAL")
        .map(|v| parse_approval_prompt_value(&v))
        .unwrap_or(false)
}

pub fn parse_approval_prompt_value(raw: &str) -> bool {
    let t = raw.trim().to_lowercase();
    t == "prompt" || t == "1" || t == "true" || t == "yes" || t == "y" || t == "on"
}

impl Default for ApprovalHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_y_n_ys_ns() {
        assert_eq!(parse_approval_reply("Y"), Some(ApprovalReply::Accept));
        assert_eq!(parse_approval_reply(" 同意 "), Some(ApprovalReply::Accept));
        assert_eq!(parse_approval_reply("n"), Some(ApprovalReply::Decline));
        assert_eq!(parse_approval_reply("拒绝"), Some(ApprovalReply::Decline));
        assert_eq!(
            parse_approval_reply("YS"),
            Some(ApprovalReply::AcceptForSession)
        );
        assert_eq!(
            parse_approval_reply("本会话允许"),
            Some(ApprovalReply::AcceptForSession)
        );
        assert_eq!(parse_approval_reply("NS"), Some(ApprovalReply::Cancel));
        assert_eq!(parse_approval_reply("hello world"), None);
    }

    #[test]
    fn only_command_and_file_are_supported() {
        assert!(is_supported_approval_method(
            "item/commandExecution/requestApproval"
        ));
        assert!(is_supported_approval_method(
            "item/fileChange/requestApproval"
        ));
        assert!(!is_supported_approval_method(
            "item/permissions/requestApproval"
        ));
        assert!(!is_supported_approval_method("item/tool/requestUserInput"));
    }

    #[test]
    fn prompt_contains_reply_hint() {
        let t = approval_prompt_text(
            "item/fileChange/requestApproval",
            &serde_json::json!({"reason": "need write"}),
            "c1",
            180,
        );
        assert!(t.contains("写文件"));
        assert!(t.contains("Y批准"));
        assert!(t.contains("c1"));
    }

    #[tokio::test]
    async fn hub_insert_take_roundtrip() {
        let hub = ApprovalHub::new();
        let (tx, rx) = oneshot::channel();
        hub.insert("c1", tx).await;
        assert!(hub.has("c1").await);
        assert_eq!(hub.len().await, 1);
        let tx = hub.take("c1").await.expect("pending");
        assert!(!hub.has("c1").await);
        assert_eq!(hub.len().await, 0);
        let _ = tx.send(ApprovalReply::Accept);
        let got = rx.await.expect("reply");
        assert_eq!(got, ApprovalReply::Accept);
    }

    #[test]
    fn parse_prompt_value() {
        assert!(parse_approval_prompt_value("prompt"));
        assert!(parse_approval_prompt_value("1"));
        assert!(parse_approval_prompt_value("YES"));
        assert!(!parse_approval_prompt_value("deny"));
        assert!(!parse_approval_prompt_value(""));
    }
}
