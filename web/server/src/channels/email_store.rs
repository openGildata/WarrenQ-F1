//! 邮箱存储：`web-email.json`（与 `channels_file` 同目录）。
//!
//! 源语义平替：
//! - `extensions/email/register-contract.ts` SMTP 系统发信配置（`EMAIL_SMTP_*` 落盘版，不再读 env）；
//! - `src/integration/email-binding.ts` 单条已验证收件邮箱绑定（`channels.email.bindings[0]`，覆盖写/清空删）。
//!
//! `pass` 只存服务端文件，公开接口自动剥离，API 永不回显明文密码。

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::types::now_ms;

/// SMTP 系统发信配置（落盘内部用，含密码）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StoredSmtpConfig {
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub pass: Option<String>,
    #[serde(default)]
    pub from_name: Option<String>,
}

/// 公开 SMTP 配置（无密码，仅示意是否已配）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmtpConfigPublic {
    pub host: String,
    pub port: u16,
    pub secure: bool,
    pub user_masked: String,
    pub from_name: Option<String>,
    pub configured: bool,
}

/// 单条已验证收件绑定（源 `EmailBinding`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmailBinding {
    pub email: String,
    pub verified_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct EmailFile {
    #[serde(default)]
    smtp: StoredSmtpConfig,
    #[serde(default)]
    bindings: Vec<EmailBinding>,
}

/// 验证码有效期（毫秒）。
const CODE_TTL_MS: i64 = 5 * 60 * 1000;
/// 同一邮箱重发最小间隔（毫秒）：防 `POST /api/channels/email/code` 被刷成短信/邮件轰炸。
const CODE_RESEND_INTERVAL_MS: i64 = 60 * 1000;
/// 单个验证码允许的错误次数：超过即作废，防 5 分钟内 90 万组合穷举。
const CODE_MAX_ATTEMPTS: u32 = 5;

/// 内存验证码条目（重启即失效，与源内存队列同口径）。
#[derive(Debug, Clone)]
struct CodeEntry {
    code: String,
    expires_at_ms: i64,
    /// 上次下发时刻（节流用）。
    sent_at_ms: i64,
    /// 已失败次数。
    attempts: u32,
}

pub struct EmailStore {
    file: PathBuf,
    inner: tokio::sync::RwLock<EmailFile>,
    /// 验证码：email -> 条目，仅内存（重启失效，与源内存队列同口径）。
    codes: tokio::sync::RwLock<HashMap<String, CodeEntry>>,
}

impl EmailStore {
    pub fn new(channels_file: PathBuf) -> Self {
        let dir = channels_file
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));
        let file = dir.join("web-email.json");
        let loaded = load_file(&file);
        tracing::info!(
            "loaded email config from {} (smtp configured={}, bindings={})",
            file.display(),
            !loaded.smtp.host.trim().is_empty(),
            loaded.bindings.len()
        );
        Self {
            file,
            inner: tokio::sync::RwLock::new(loaded),
            codes: tokio::sync::RwLock::new(HashMap::new()),
        }
    }

    pub async fn smtp_public(&self) -> SmtpConfigPublic {
        let g = self.inner.read().await;
        let s = &g.smtp;
        SmtpConfigPublic {
            host: s.host.clone(),
            port: s.port,
            secure: s.secure,
            user_masked: mask_email(&s.user),
            from_name: s.from_name.clone(),
            configured: !s.host.trim().is_empty()
                && !s.user.trim().is_empty()
                && s.pass
                    .as_deref()
                    .map(|p| !p.trim().is_empty())
                    .unwrap_or(false),
        }
    }

    pub async fn smtp_internal(&self) -> Option<StoredSmtpConfig> {
        let g = self.inner.read().await;
        let s = g.smtp.clone();
        if s.host.trim().is_empty()
            || s.user.trim().is_empty()
            || s.pass
                .as_deref()
                .map(|p| p.trim().is_empty())
                .unwrap_or(true)
        {
            return None;
        }
        Some(s)
    }

    pub async fn set_smtp(&self, cfg: StoredSmtpConfig) {
        let mut g = self.inner.write().await;
        g.smtp = cfg;
        save_file(&self.file, &g);
    }

    pub async fn binding(&self) -> Option<EmailBinding> {
        let g = self.inner.read().await;
        g.bindings.first().cloned()
    }

    pub async fn set_binding(&self, email: &str) -> EmailBinding {
        let b = EmailBinding {
            email: email.trim().to_string(),
            verified_at: now_ms(),
        };
        let mut g = self.inner.write().await;
        g.bindings = vec![b.clone()];
        save_file(&self.file, &g);
        b
    }

    pub async fn clear_binding(&self) -> bool {
        let mut g = self.inner.write().await;
        let had = !g.bindings.is_empty();
        g.bindings = Vec::new();
        save_file(&self.file, &g);
        had
    }

    /// 生成并存验证码（5 分钟有效），返回待下发的明文码。
    ///
    /// 码源必须是密码学随机（`uuid::Uuid::new_v4` 的 32 位随机），**不能**用
    /// `now_ms()` 之类时间戳派生：那样知道大致发送时刻即可反推。
    /// 同一邮箱 60s 内重复请求直接拒绝（节流，防刷发信）。
    pub async fn issue_code(&self, email: &str) -> Result<String, String> {
        let key = email.trim().to_ascii_lowercase();
        let now = now_ms();
        let mut g = self.codes.write().await;
        if let Some(prev) = g.get(&key) {
            let wait = CODE_RESEND_INTERVAL_MS - (now - prev.sent_at_ms);
            if wait > 0 {
                return Err(format!(
                    "验证码发送过于频繁，请 {} 秒后再试",
                    (wait + 999) / 1000
                ));
            }
        }
        // 随机 6 位（100000..=999999），不依赖时间。
        let bytes = uuid::Uuid::new_v4();
        let raw = bytes.as_bytes();
        let n = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) % 900_000 + 100_000;
        let code = format!("{n:06}");
        g.insert(
            key,
            CodeEntry {
                code: code.clone(),
                expires_at_ms: now + CODE_TTL_MS,
                sent_at_ms: now,
                attempts: 0,
            },
        );
        Ok(code)
    }

    /// 校验验证码：过期即删；错 5 次即作废（不可再重试），防穷举。
    pub async fn verify_code(&self, email: &str, code: &str) -> bool {
        let key = email.trim().to_ascii_lowercase();
        let mut g = self.codes.write().await;
        let Some(entry) = g.get(&key).cloned() else {
            return false;
        };
        if now_ms() > entry.expires_at_ms {
            g.remove(&key);
            return false;
        }
        if entry.code.trim() != code.trim() {
            let attempts = entry.attempts + 1;
            if attempts >= CODE_MAX_ATTEMPTS {
                // 作废：必须重新发码，避免离线穷举。
                g.remove(&key);
            } else if let Some(slot) = g.get_mut(&key) {
                slot.attempts = attempts;
            }
            return false;
        }
        g.remove(&key);
        true
    }

    /// 撤销已生成的验证码（发信失败时调用：不让用户白等 60s 节流）。
    pub async fn discard_code(&self, email: &str) {
        let key = email.trim().to_ascii_lowercase();
        self.codes.write().await.remove(&key);
    }
}

/// 发信账号脱敏：只保留本地部分首个**字符**（不是首个字节）。
///
/// 不能用 `&local[..1]`：本地部分含多字节字符（`中文@x.com`、`josé@x.com`）时
/// 该索引落在字符中间，会 panic `byte index 1 is not a char boundary`，
/// 而 `smtp_public()` 同时被 `/api/channels/email/config` 与 `/api/channels/status`
/// 调用，一次输入就让状态接口整体 500。
pub fn mask_email(email: &str) -> String {
    match email.find('@') {
        // `@` 是 ASCII，`find` 返回的字节索引必定落在字符边界，`split_at` 安全。
        Some(i) if i > 0 => {
            let (local, domain) = email.split_at(i);
            match local.chars().next() {
                Some(first) => format!("{first}***{domain}"),
                None => "***".to_string(),
            }
        }
        _ => "***".to_string(),
    }
}

pub fn is_valid_email(email: &str) -> bool {
    let t = email.trim();
    if t.is_empty() || t.len() > 254 || t.contains(' ') {
        return false;
    }
    let parts: Vec<&str> = t.split('@').collect();
    if parts.len() != 2 {
        return false;
    }
    let (local, domain) = (parts[0], parts[1]);
    if local.is_empty() || domain.is_empty() || !domain.contains('.') {
        return false;
    }
    true
}

fn load_file(path: &std::path::Path) -> EmailFile {
    let Ok(bytes) = std::fs::read(path) else {
        return EmailFile::default();
    };
    match serde_json::from_slice::<EmailFile>(&bytes) {
        Ok(f) => f,
        Err(err) => {
            // 静默回默认会让 SMTP 配置/绑定“凭空消失”且无迹可查：留日志并备份原文。
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let backup = path.with_extension(format!("recover-{stamp}.json"));
            let backup_note = match std::fs::copy(path, &backup) {
                Ok(_) => backup.display().to_string(),
                Err(e) => format!("备份失败：{e}"),
            };
            tracing::error!(
                "email config {} 解析失败，本次按空配置加载（{}）：{err}",
                path.display(),
                backup_note
            );
            EmailFile::default()
        }
    }
}

fn save_file(path: &std::path::Path, data: &EmailFile) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = match serde_json::to_string_pretty(data) {
        Ok(t) => t,
        Err(err) => {
            tracing::error!("email config 序列化失败（未写盘）：{err}");
            return;
        }
    };
    // 写盘失败必须留日志：静默吞掉会让用户以为“保存成功”，重启后配置消失。
    if let Err(err) = std::fs::write(path, text) {
        tracing::error!("email config 写盘失败 {}：{err}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：多字节本地部分曾用 `&local[..1]` 直接 panic（char boundary）。
    #[test]
    fn mask_email_handles_multibyte_local_part() {
        assert_eq!(mask_email("abc@x.com"), "a***@x.com");
        // 中文 / 重音字符不得 panic
        assert_eq!(mask_email("中文@x.com"), "中***@x.com");
        assert_eq!(mask_email("josé@x.com"), "j***@x.com");
        // 无本地部分 / 无 @ 走掩码兜底
        assert_eq!(mask_email("@x.com"), "***");
        assert_eq!(mask_email("nope"), "***");
    }

    fn store_at(dir: &std::path::Path) -> EmailStore {
        EmailStore::new(dir.join("web-channels.json"))
    }

    #[tokio::test]
    async fn code_is_random_not_clock_derived() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store_at(temp.path());
        let code = store.issue_code("a@b.com").await.expect("issue");
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()));
        assert!(store.verify_code("a@b.com", &code).await);
        // 一次性：验过即失效
        assert!(!store.verify_code("a@b.com", &code).await);
    }

    /// 回归：同邮箱 60s 内重发被节流（防刷发信 / 防轰炸）。
    #[tokio::test]
    async fn resend_is_throttled_then_recoverable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store_at(temp.path());
        store.issue_code("c@d.com").await.expect("first");
        assert!(store.issue_code("c@d.com").await.is_err(), "应被节流");
        // 发信失败时撤销后可立刻重试
        store.discard_code("c@d.com").await;
        assert!(store.issue_code("c@d.com").await.is_ok());
    }

    /// 回归：错 5 次即作废，不能靠无限重试穷举 6 位码。
    #[tokio::test]
    async fn wrong_code_locks_out_after_max_attempts() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store_at(temp.path());
        let code = store.issue_code("e@f.com").await.expect("issue");
        for _ in 0..CODE_MAX_ATTEMPTS {
            assert!(!store.verify_code("e@f.com", "000000").await);
        }
        // 达上限后即使给对的码也失效
        assert!(!store.verify_code("e@f.com", &code).await);
    }

    /// 过期码不得通过。
    #[tokio::test]
    async fn expired_code_is_rejected() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store_at(temp.path());
        let code = store.issue_code("g@h.com").await.expect("issue");
        {
            let mut g = store.codes.write().await;
            if let Some(slot) = g.get_mut("g@h.com") {
                slot.expires_at_ms = now_ms() - 1;
            }
        }
        assert!(!store.verify_code("g@h.com", &code).await);
    }
}
