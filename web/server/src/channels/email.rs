//! 邮箱渠道（源 `extensions/email` 的 Rust 平替，纯出站）：
//!
//! - SMTP 系统发信配置 + 单收件绑定（`email_store.rs` 落盘，密码永不回显）；
//! - 发信走 `lettre` 异步 SMTP（`STARTTLS`/SSL 自动协商，`smtp.rs` 原生会话语义的等价实现）；
//! - 模板：`mail-template.ts` 最小 markdown→HTML（内联样式）+ 纯文本双体，正文超 20000 字符截断；
//! - 主题：核心传的语义主题直接使用（定时=`定时任务「x」执行完成`/对话=会话标题），未传兜底「您的对话结果」；
//! - 附件：单封邮件多附件（`sendMediaBatch` 语义），总大小超 20MB 降级仅正文（源 `applyAttachmentLimit`）；
//! - 验证码绑定链路：`sendCode/verify`（5 分钟有效，内存存码）。

use std::path::Path;

use lettre::AsyncTransport;

use super::email_store::{EmailStore, is_valid_email};

/// 附件总大小上限（base64 解码后字节数）：超限降级仅正文，不抛错（源 `MAX_ATTACHMENT_TOTAL_BYTES`）。
pub const MAX_ATTACHMENT_TOTAL_BYTES: usize = 20 * 1024 * 1024;
/// 正文安全阈值（字符数），超过即截断并提示见附件（源 `MAX_BODY_LENGTH`）。
const MAX_BODY_LENGTH: usize = 20000;

const TRUNCATION_NOTICE: &str = "（正文过长已截断为摘要，完整内容见附件）";
const ATTACHMENT_DOWNGRADE_NOTICE: &str = "(附件过大未发送)";

pub struct EmailService {
    store: EmailStore,
}

impl EmailService {
    pub fn new(channels_file: std::path::PathBuf, _http: reqwest::Client) -> Self {
        Self {
            store: EmailStore::new(channels_file),
        }
    }

    pub fn store(&self) -> &EmailStore {
        &self.store
    }

    /// 发信连通性校验（注册时调用，对齐源 `verifySmtpConnection`：建连+握手+认证）。
    pub async fn verify_smtp(
        host: &str,
        port: u16,
        secure: bool,
        user: &str,
        pass: &str,
    ) -> Result<(), String> {
        // 建 transport 即完成配置合法性校验；再做一次真实连通测试。
        let transport = build_transport(host, port, secure, user, pass)?;
        let ok = transport
            .test_connection()
            .await
            .map_err(|e| format!("SMTP 连接校验失败：{e}"))?;
        if !ok {
            // `test_connection()` 返回 false 表示服务器拒绝/握手未完成：注册必须失败，
            // 否则"连通校验后落盘"是空话，用户以为配好了、发信时才炸。
            return Err(
                "SMTP 连接校验未通过（服务器拒绝了测试连接，请检查 host/端口/加密方式）"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// 定时/对话统一投递：`to` 为收件邮箱，`subject` 为语义主题（None 兜底），`files` 为产物绝对路径。
    pub async fn send_text(
        &self,
        to: &str,
        subject: Option<&str>,
        text: &str,
        files: &[std::path::PathBuf],
    ) -> Result<(), String> {
        let to = to.trim();
        if to.is_empty() {
            return Err("email missing recipient: no verified mailbox bound".to_string());
        }
        if !is_valid_email(to) {
            return Err(format!("email 收件地址非法：{to}"));
        }
        let smtp = self
            .store
            .smtp_internal()
            .await
            .ok_or_else(|| "邮箱未配置：请先在渠道页完成 SMTP 发信配置".to_string())?;
        let subject = subject
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("您的对话结果");
        // 读附件：单个读失败只跳过并记 warn，不能连坐整封邮件（正文必须送达，
        // 与 IM 侧 `deliver_attachments` 的单文件失败只 warn 同口径）。
        let mut raws: Vec<(String, Vec<u8>)> = Vec::new();
        let mut skipped: Vec<String> = Vec::new();
        for f in files {
            let bytes = match tokio::fs::read(f).await {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!("email 附件读取失败，跳过 {}: {e}", f.display());
                    skipped.push(
                        f.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| f.display().to_string()),
                    );
                    continue;
                }
            };
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "attachment".to_string());
            raws.push((sanitize_filename(&name), bytes));
        }
        // 附件总大小超限降级（源 `applyAttachmentLimit`）。
        let total: usize = raws.iter().map(|(_, b)| b.len()).sum();
        let (attachments, notice) = if total > MAX_ATTACHMENT_TOTAL_BYTES {
            (Vec::new(), Some(ATTACHMENT_DOWNGRADE_NOTICE))
        } else {
            (raws, None)
        };
        // 正文尾部补充"哪些附件没带上"，避免用户以为产物已经发出。
        let mut tail: Vec<&str> = Vec::new();
        if let Some(n) = notice {
            tail.push(n);
        }
        let skipped_note = if skipped.is_empty() {
            None
        } else {
            Some(format!(
                "（以下附件读取失败未发送：{}）",
                skipped.join("、")
            ))
        };
        if let Some(n) = skipped_note.as_deref() {
            tail.push(n);
        }
        let body = if tail.is_empty() {
            text.to_string()
        } else {
            format!("{text}\n\n{}", tail.join("\n"))
        };
        let draft = render_chat_result_mail(&body);
        let transport = build_transport(
            &smtp.host,
            smtp.port,
            smtp.secure,
            &smtp.user,
            smtp.pass.as_deref().unwrap_or(""),
        )?;
        let from_name = smtp.from_name.clone().unwrap_or_default();
        let msg = build_message(&smtp.user, &from_name, to, subject, &draft, &attachments)?;
        transport
            .send(msg)
            .await
            .map(|_| ())
            .map_err(|e| map_smtp_error(&e.to_string()))?;
        Ok(())
    }

    /// 发验证码（SMTP 未配直接报错；码 6 位随机数字，5 分钟有效，同邮箱 60s 内限一次）。
    pub async fn send_code(&self, email: &str) -> Result<(), String> {
        let email = email.trim();
        if !is_valid_email(email) {
            return Err("邮箱地址非法".to_string());
        }
        let smtp = self
            .store
            .smtp_internal()
            .await
            .ok_or_else(|| "邮箱未配置：请先完成 SMTP 发信配置再绑定收件邮箱".to_string())?;
        // 码由 store 生成（密码学随机 + 节流 + 失败计数），不在这里用时间戳派生。
        let code = self.store.issue_code(email).await?;
        let draft = render_verify_code_mail(&code);
        let transport = build_transport(
            &smtp.host,
            smtp.port,
            smtp.secure,
            &smtp.user,
            smtp.pass.as_deref().unwrap_or(""),
        )?;
        let from_name = smtp.from_name.clone().unwrap_or_default();
        let msg = build_message(&smtp.user, &from_name, email, "邮箱绑定验证码", &draft, &[])?;
        let sent = transport
            .send(msg)
            .await
            .map(|_| ())
            .map_err(|e| map_smtp_error(&e.to_string()));
        if sent.is_err() {
            // 发信失败：撤销刚写入的码，用户可立即重试（不被 60s 节流误伤）。
            self.store.discard_code(email).await;
        }
        sent
    }
}

fn build_transport(
    host: &str,
    port: u16,
    secure: bool,
    user: &str,
    pass: &str,
) -> Result<lettre::AsyncSmtpTransport<lettre::Tokio1Executor>, String> {
    use lettre::transport::smtp::authentication::Credentials;
    if host.trim().is_empty() {
        return Err("SMTP host 不能为空".to_string());
    }
    if user.trim().is_empty() || pass.is_empty() {
        return Err("SMTP 发信账号/密码不能为空".to_string());
    }
    let port = if port == 0 { 587 } else { port };
    // secure=true 走 465 式直连 TLS；否则走 STARTTLS（与源 secure=false 一致）。
    let builder = if secure {
        lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::relay(host.trim())
            .map_err(|e| format!("SMTP relay 构建失败：{e}"))?
    } else {
        lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::starttls_relay(host.trim())
            .map_err(|e| format!("SMTP starttls 构建失败：{e}"))?
    };
    let creds = Credentials::new(user.trim().to_string(), pass.to_string());
    let builder = builder.credentials(creds).port(port);
    // lettre 的 relay/starttls_relay 已内置正确 TLS 模式；显式 timeout 防永久挂起。
    let builder = builder.timeout(Some(std::time::Duration::from_secs(30)));
    Ok(builder.build())
}

fn map_smtp_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("missing recipient") || lower.contains("no verified mailbox") {
        return "email missing recipient: no verified mailbox bound".to_string();
    }
    // 精确匹配认证类错误：不能用 `contains("auth")`（"author"、"authority" 都会误命中）。
    if lower.contains("authentication")
        || lower.contains("invalid credentials")
        || lower.contains("535")
        || lower.contains("534")
        || lower.contains("530")
    {
        return format!("邮箱认证失败（请检查发信账号/授权码）：{raw}");
    }
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("connection") {
        return format!("邮箱服务连接失败（请检查 host/端口/加密方式）：{raw}");
    }
    format!("邮箱发送失败：{raw}")
}

#[derive(Debug, Clone)]
pub struct MailDraft {
    pub html: String,
    pub text: String,
}

fn build_message(
    from_user: &str,
    from_name: &str,
    to: &str,
    subject: &str,
    draft: &MailDraft,
    attachments: &[(String, Vec<u8>)],
) -> Result<lettre::Message, String> {
    use lettre::message::{Attachment, MultiPart};
    let from_header = if from_name.trim().is_empty() {
        from_user.trim().to_string()
    } else {
        format!("{} <{}>", from_name.trim(), from_user.trim())
    };
    let builder = lettre::Message::builder()
        .from(
            from_header
                .parse()
                .map_err(|e| format!("发件地址非法：{e}"))?,
        )
        .to(to.parse().map_err(|e| format!("收件地址非法：{e}"))?)
        .subject(subject);
    // 附件：`multipart/mixed` 里先放 **一个** `multipart/alternative`（正文双体），再挂附件。
    // 不能把 text/plain 与 text/html 并列为 mixed 的两个同级 part——那样客户端会把
    // 两段正文都显示出来（先纯文本再 HTML）。
    if attachments.is_empty() {
        builder
            .multipart(MultiPart::alternative_plain_html(
                draft.text.clone(),
                draft.html.clone(),
            ))
            .map_err(|e| format!("邮件组装失败：{e}"))
    } else {
        let alt = MultiPart::alternative_plain_html(draft.text.clone(), draft.html.clone());
        let mut mixed = MultiPart::mixed().multipart(alt);
        for (name, bytes) in attachments {
            let mime: &str = mime_for_filename(name);
            let content_type: lettre::message::header::ContentType = mime
                .parse()
                .unwrap_or(lettre::message::header::ContentType::TEXT_PLAIN);
            mixed =
                mixed.singlepart(Attachment::new(name.clone()).body(bytes.clone(), content_type));
        }
        builder
            .multipart(mixed)
            .map_err(|e| format!("邮件组装失败：{e}"))
    }
}

fn mime_for_filename(name: &str) -> &str {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "pdf" => "application/pdf",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn sanitize_filename(name: &str) -> String {
    let safe: String = name
        .replace(['\r', '\n'], " ")
        .replace('"', "'")
        .chars()
        .take(120)
        .collect();
    if safe.trim().is_empty() {
        "attachment".to_string()
    } else {
        safe
    }
}

/// 对话结果邮件渲染（源 `renderChatResultMail`）：markdown 最小转换 + 双体。
pub fn render_chat_result_mail(body_markdown: &str) -> MailDraft {
    let truncated = with_truncation(body_markdown);
    let html_body = render_markdown_body(&truncated);
    let html = wrap_shell(&html_body, "小Q 对话结果");
    MailDraft {
        html,
        text: truncated,
    }
}

fn render_verify_code_mail(code: &str) -> MailDraft {
    let text = format!("您的邮箱绑定验证码为：{code}（5 分钟内有效，请勿泄露）。");
    let html_body = format!(
        "<p style=\"margin:8px 0;\">您的邮箱绑定验证码为：</p><p style=\"font-size:22px;font-weight:bold;letter-spacing:4px;\">{}</p><p style=\"color:#999;\">5 分钟内有效，请勿泄露。</p>",
        escape_html(code)
    );
    MailDraft {
        html: wrap_shell(&html_body, "邮箱绑定验证码"),
        text,
    }
}

fn wrap_shell(inner: &str, title: &str) -> String {
    format!(
        "<div style=\"max-width:640px;margin:0 auto;padding:24px;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;color:#333;font-size:14px;line-height:1.7;\"><h2 style=\"font-size:17px;margin:0 0 12px;color:#1a1a1a;\">{}</h2>{}<hr style=\"border:none;border-top:1px solid #e5e5e5;margin:24px 0 12px;\"/><p style=\"color:#999;font-size:12px;\">本邮件由 WarrenQ F1 系统自动发送，请勿直接回复。</p><p style=\"color:#999;font-size:12px;\">如需关闭邮件推送，请前往 F1 个人中心 → 综合助手集成 → 邮箱集成 解绑。</p></div>",
        escape_html(title),
        inner
    )
}

fn with_truncation(markdown: &str) -> String {
    if markdown.chars().count() <= MAX_BODY_LENGTH {
        return markdown.to_string();
    }
    let kept: String = markdown.chars().take(MAX_BODY_LENGTH).collect();
    format!("{kept}\n\n{TRUNCATION_NOTICE}")
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_inline(line: &str) -> String {
    // 仅支持 **加粗**（在已转义文本上运行）。
    // 未闭合（`**` 出现奇数次）时按普通文本原样输出：旧实现会把后半段
    // 强塞进 `<strong>` 造成未闭合标签，与注释"视为普通文本"不一致。
    let parts: Vec<&str> = line.split("**").collect();
    if parts.len().is_multiple_of(2) {
        // 偶数段 = 奇数个 `**` = 未闭合，还原原文
        return line.to_string();
    }
    let mut out = String::new();
    for (idx, p) in parts.iter().enumerate() {
        if idx % 2 == 0 {
            out.push_str(p);
        } else {
            out.push_str("<strong>");
            out.push_str(p);
            out.push_str("</strong>");
        }
    }
    out
}

fn render_markdown_body(markdown: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut list: Vec<String> = Vec::new();
    let mut code: Vec<String> = Vec::new();
    let mut in_code = false;
    let flush_list = |list: &mut Vec<String>, out: &mut Vec<String>| {
        if list.is_empty() {
            return;
        }
        let items: Vec<String> = list
            .drain(..)
            .map(|i| format!("<li>{}</li>", render_inline(&i)))
            .collect();
        out.push(format!(
            "<ul style=\"margin:8px 0;padding-left:22px;\">{}</ul>",
            items.join("")
        ));
    };
    for raw in escape_html(&with_truncation(markdown)).split('\n') {
        let line = raw;
        if line.trim() == "```" {
            if in_code {
                out.push(format!(
                    "<pre style=\"margin:8px 0;padding:12px;background:#f6f8fa;border:1px solid #e5e5e5;border-radius:4px;font-family:Menlo,Consolas,monospace;font-size:12px;white-space:pre-wrap;word-break:break-all;\">{}</pre>",
                    code.join("\n")
                ));
                code.clear();
                in_code = false;
            } else {
                let mut tmp = Vec::new();
                flush_list(&mut list, &mut tmp);
                out.extend(tmp);
                in_code = true;
            }
            continue;
        }
        if in_code {
            code.push(line.to_string());
            continue;
        }
        if let Some(rest) = parse_heading(line) {
            let mut tmp = Vec::new();
            flush_list(&mut list, &mut tmp);
            out.extend(tmp);
            out.push(format!(
                "<h3 style=\"font-size:17px;margin:16px 0 8px;color:#1a1a1a;\">{}</h3>",
                render_inline(&rest)
            ));
            continue;
        }
        if line.trim_start().starts_with("- ") || line.trim_start().starts_with("* ") {
            let item = line.trim_start()[2..].trim().to_string();
            list.push(item);
            continue;
        }
        if line.trim().is_empty() {
            let mut tmp = Vec::new();
            flush_list(&mut list, &mut tmp);
            out.extend(tmp);
            continue;
        }
        let mut tmp = Vec::new();
        flush_list(&mut list, &mut tmp);
        out.extend(tmp);
        out.push(format!(
            "<p style=\"margin:8px 0;\">{}</p>",
            render_inline(line)
        ));
    }
    let mut tmp = Vec::new();
    flush_list(&mut list, &mut tmp);
    out.extend(tmp);
    if in_code {
        out.push(format!(
            "<pre style=\"margin:8px 0;padding:12px;background:#f6f8fa;border:1px solid #e5e5e5;border-radius:4px;font-family:Menlo,Consolas,monospace;font-size:12px;white-space:pre-wrap;word-break:break-all;\">{}</pre>",
            code.join("\n")
        ));
    }
    out.join("")
}

fn parse_heading(line: &str) -> Option<String> {
    let t = line.trim_start();
    let mut level = 0;
    for c in t.chars() {
        if c == '#' {
            level += 1;
        } else {
            break;
        }
    }
    if (1..=4).contains(&level) && t[level..].starts_with(' ') {
        return Some(t[level..].trim().to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_caps_body() {
        let long = "a".repeat(MAX_BODY_LENGTH + 10);
        let out = with_truncation(&long);
        assert!(out.contains(TRUNCATION_NOTICE));
    }

    #[test]
    fn heading_and_bold_render() {
        let html = render_markdown_body("# Hi\n\nhello **w**");
        assert!(html.contains("<h3"));
        assert!(html.contains("<strong>w</strong>"));
    }

    #[test]
    fn invalid_email_rejected() {
        assert!(!is_valid_email("not-an-email"));
        assert!(is_valid_email("a@b.com"));
    }

    /// 回归：未闭合 `**` 必须原样输出，不能产出未闭合 `<strong>`。
    #[test]
    fn unclosed_bold_is_plain_text() {
        assert_eq!(render_inline("a **b"), "a **b");
        assert_eq!(render_inline("**a**"), "<strong>a</strong>");
        assert_eq!(
            render_inline("**a** and **b**"),
            "<strong>a</strong> and <strong>b</strong>"
        );
    }

    /// 回归：带附件时正文必须是**一个** multipart/alternative，
    /// 不能把 text/plain 与 text/html 并列为 mixed 的同级 part（会显示两段正文）。
    #[test]
    fn attachment_message_uses_alternative_subpart() {
        let draft = render_chat_result_mail("正文");
        let msg = build_message(
            "no-reply@a.com",
            "F1",
            "to@b.com",
            "主题",
            &draft,
            &[("a.txt".to_string(), b"hi".to_vec())],
        )
        .expect("build");
        let raw = String::from_utf8_lossy(&msg.formatted()).to_string();
        assert!(
            raw.contains("multipart/alternative"),
            "正文需要一个 alternative 子体：{raw}"
        );
        assert!(raw.contains("multipart/mixed"), "顶层应为 mixed：{raw}");
        assert!(raw.contains("a.txt"), "附件名必须出现在报文里：{raw}");
        // mixed 直挂 text/html 是错误的旧结构
        assert!(
            !raw.contains("Content-Type: text/html") || raw.contains("multipart/alternative"),
            "html 必须在 alternative 内：{raw}"
        );
    }

    /// 回归：无附件时也走 alternative 双体。
    #[test]
    fn plain_message_uses_alternative() {
        let draft = render_chat_result_mail("正文");
        let msg =
            build_message("no-reply@a.com", "", "to@b.com", "主题", &draft, &[]).expect("build");
        let raw = String::from_utf8_lossy(&msg.formatted()).to_string();
        assert!(raw.contains("multipart/alternative"), "{raw}");
    }

    /// SMTP 错误分类不能靠 `contains("auth")` 误伤 authority 类文案。
    #[test]
    fn smtp_error_mapping_is_precise() {
        assert!(map_smtp_error("535 5.7.8 authentication failed").contains("认证失败"));
        // server authority 属于连接/协议问题，不该被归为认证失败
        assert!(!map_smtp_error("lost authority on connection").contains("认证失败"));
    }
}
