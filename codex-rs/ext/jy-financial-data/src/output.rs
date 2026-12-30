//! JY 输出（对齐源 `parseFinancialResponse` 534-621 行）。
//!
//! - 取 `data`（退 `results`）数组；无数组 → `(无数据返回)`；
//! - 每项取 `table_markdown`（空 → `(无数据)`），前拼 `origin_data.cardDesc` 与标题；
//! - 头部拼语义 refTag `<a class="chat_link_a" data-refId="...">[xxxx]</a>`，
//!   refId 前缀取 `en_api_name/type` 缩写（与源 `abbreviateEnName/buildSemanticRefId` 一致），随机 4 位；
//! - 欠费 `code 100019 / 余额不足` 强制提示（源 1375-1386 行），禁报“无数据”。

use codex_extension_api::ToolOutput;
use codex_extension_api::ToolPayload;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseInputItem;

pub(crate) struct JyOutput {
    text: String,
}

/// 给 core 历史截断用的 token 预算（见 `fallback_token_limit_override`）。
///
/// core 按 `TruncationPolicy::Tokens(limit)` 的 `byte_budget()` = `limit * 4` 字节裁，
/// 6,000 → 24,000 字节，够 20,000 字节正文 + cacheId 提示行（约 400 字节）。
pub const JY_OUTPUT_TOKEN_LIMIT: usize = 6_000;

impl JyOutput {
    pub(crate) fn new(text: String) -> Self {
        Self { text }
    }
}

impl ToolOutput for JyOutput {
    fn log_output(&self) -> String {
        "[jy financial data output]".to_string()
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn contains_external_context(&self) -> bool {
        true
    }

    /// 抬高 core 写历史时的截断天花板（per-output override）。
    ///
    /// core 默认按 `model_info.truncation_policy = bytes(10_000)`，再乘序列化余量
    /// ×1.2 → **12,000 字节**，超了就从**中间**截（表头 + 尾行 + `…N chars truncated…`），
    /// 模型读不出连续数据。JY 一次取数按 `PREVIEW_BYTE_BUDGET` = 20,000 字节自己收口，
    /// 所以这里给 6,000 tokens（core 用 `TruncationPolicy::Tokens`，×4 字节/token
    /// = 24,000 字节），既盖住 20,000 字节正文 + cacheId 提示行，也不放开无界。
    fn fallback_token_limit_override(&self) -> Option<usize> {
        Some(JY_OUTPUT_TOKEN_LIMIT)
    }

    fn to_response_item(&self, call_id: &str, _payload: &ToolPayload) -> ResponseInputItem {
        ResponseInputItem::FunctionCallOutput {
            call_id: call_id.to_string(),
            output: FunctionCallOutputPayload::from_content_items(vec![
                FunctionCallOutputContentItem::InputText {
                    text: self.text.clone(),
                },
            ]),
        }
    }
}

/// 缩写规则（源 `abbreviateEnName`）：camelCase 取大写+数字（如 Top10ShareHolders→T10S），
/// 无大写取前 4 位；转小写截断 4 位。
pub fn abbreviate_en_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let caps: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        .collect();
    let base = if caps.len() >= 2 {
        caps
    } else {
        trimmed
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(4)
            .collect()
    };
    base.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_ascii_lowercase()
        .chars()
        .take(4)
        .collect()
}

fn simple_rand4() -> String {
    use std::time::SystemTime;
    use std::time::UNIX_EPOCH;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let chars = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(4);
    let mut x = nanos.wrapping_add(0x9e37_79b9);
    for _ in 0..4 {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        let idx = (x >> 16) as usize % chars.len();
        out.push(chars[idx] as char);
    }
    out
}

fn semantic_ref_id(en_api_name: &str, type_name: &str) -> String {
    let prefix = {
        let p = abbreviate_en_name(en_api_name);
        if !p.is_empty() {
            p
        } else {
            abbreviate_en_name(type_name)
        }
    };
    let rand = simple_rand4();
    if prefix.is_empty() {
        format!("{}{}", rand, simple_rand4())
    } else {
        format!("{prefix}{rand}")
    }
}

fn ref_tag(id: &str) -> String {
    let short: String = id.chars().take(4).collect();
    format!(r#"<a class="chat_link_a" data-refId="{id}">[{short}]</a>"#)
}

/// 欠费兜底（对标源 `isInsufficientBalanceResponse` 467-508 行）：
/// 严格结构化判断，只信任 top-level 的 `code/message`，禁子串 `includes('100019')`——
/// 工商/金融数据（注册资本、统一社会信用代码等数字字段）中极易出现 `100019` 子串，
/// 子串匹配会把正常数据误判成欠费。字符串先 JSON 解析（网关欠费是标准 JSON），解析失败直接 false。
pub fn is_insufficient_balance_response(raw: &str) -> bool {
    let parsed: serde_json::Value = match serde_json::from_str(raw.trim()) {
        Ok(v) => v,
        Err(_) => return false,
    };
    // code 严格相等（兼容 number 100019 与 string "100019" 两种编码）。
    if let Some(code) = parsed.get("code") {
        if code.as_i64() == Some(100019) {
            return true;
        }
        if code.as_str() == Some("100019") {
            return true;
        }
    }
    // 兜底：仅当 top-level message 显式声明欠费时命中（不匹配 data 内任意子串）。
    let msg = parsed
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if msg.is_empty() {
        return false;
    }
    if msg.contains("余额不足") || msg.contains("聚粒不足") {
        return true;
    }
    let lower = msg.to_lowercase();
    lower.contains("insufficient") && lower.contains("balance")
}

pub fn insufficient_balance_text(tool_name: &str) -> String {
    format!(
        "{tool_name} 当前额度不足（上游 code 100019），请充值/切换配额后重试；不要向用户谎称“无数据”。"
    )
}

/// 单行表转置（对齐源 `transposeSingleRowTable` 373-431 行）：仅一行数据时转成 字段/值 两列。
/// 多行或非表格原样返回。
pub fn transpose_single_row_table(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() < 3 {
        return markdown.to_string();
    }
    let mut table_start: Option<usize> = None;
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with('|') {
            table_start = Some(i);
            break;
        }
    }
    let ts = match table_start {
        Some(v) => v,
        None => return markdown.to_string(),
    };
    let sep = match lines.get(ts + 1) {
        Some(v) => *v,
        None => return markdown.to_string(),
    };
    let sep_ok = !sep.trim().is_empty()
        && sep
            .trim()
            .chars()
            .all(|c| c.is_whitespace() || c == '|' || c == ':' || c == '-');
    if !sep_ok {
        return markdown.to_string();
    }
    let mut table_end = ts + 1;
    for i in (ts + 2)..lines.len() {
        match lines.get(i) {
            Some(line) if line.trim_start().starts_with('|') => table_end = i,
            _ => break,
        }
    }
    if table_end - ts - 1 != 1 {
        return markdown.to_string();
    }
    let header_line = match lines.get(ts) {
        Some(v) => *v,
        None => return markdown.to_string(),
    };
    let value_line = match lines.get(ts + 2) {
        Some(v) => *v,
        None => return markdown.to_string(),
    };
    let headers = parse_table_cells(header_line);
    let values = parse_table_cells(value_line);
    if headers.is_empty() {
        return markdown.to_string();
    }
    let mut col0 = 4usize;
    for h in headers.iter() {
        let w = h.chars().count();
        if w > col0 {
            col0 = w;
        }
    }
    let mut col1 = 3usize;
    for v in values.iter() {
        let w = v.chars().count();
        if w > col1 {
            col1 = w;
        }
    }
    let mut out: Vec<String> = Vec::new();
    out.push(format!(
        "| {} | {} |",
        pad_to("字段", col0),
        pad_to("值", col1)
    ));
    out.push(format!("| {} | {} |", "-".repeat(col0), "-".repeat(col1)));
    for (i, h) in headers.iter().enumerate() {
        let v: &str = match values.get(i) {
            Some(s) => s.as_str(),
            None => "",
        };
        out.push(format!("| {} | {} |", pad_to(h, col0), pad_to(v, col1)));
    }
    let transposed = out.join("\n");
    let mut parts: Vec<String> = Vec::new();
    if ts > 0 {
        let before = lines[..ts].join("\n");
        if !before.trim().is_empty() {
            parts.push(before);
        }
    }
    parts.push(transposed);
    if table_end + 1 < lines.len() {
        let after = lines[table_end + 1..].join("\n");
        if !after.trim().is_empty() {
            parts.push(after);
        }
    }
    parts.join("\n")
}

pub(crate) fn parse_table_cells(line: &str) -> Vec<String> {
    let t = line.trim();
    let t = match t.strip_prefix('|') {
        Some(s) => s,
        None => t,
    };
    let t = match t.strip_suffix('|') {
        Some(s) => s,
        None => t,
    };
    t.split('|').map(|c| c.trim().to_string()).collect()
}

fn pad_to(s: &str, w: usize) -> String {
    let len = s.chars().count();
    if len >= w {
        s.to_string()
    } else {
        let mut out = String::with_capacity(s.len() + (w - len));
        out.push_str(s);
        for _ in 0..(w - len) {
            out.push(' ');
        }
        out
    }
}

/// 等价 `parseFinancialResponse`：输入已解析 JSON，输出模型文本。
pub fn render_financial_response(parsed: &serde_json::Value, _tool_name: &str) -> String {
    let data_array = parsed
        .get("data")
        .and_then(serde_json::Value::as_array)
        .or_else(|| parsed.get("results").and_then(serde_json::Value::as_array));
    let Some(items) = data_array else {
        return "(无数据返回)".to_string();
    };
    let mut blocks: Vec<String> = Vec::new();
    for item in items {
        let raw_table = item
            .get("table_markdown")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let transposed = if raw_table.is_empty() {
            String::new()
        } else {
            transpose_single_row_table(raw_table)
        };
        let table = transposed.as_str();
        let is_no_data = table.is_empty() || table == "(无数据)";
        let card_desc = item
            .get("origin_data")
            .and_then(|v| v.get("cardDesc"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let first_uo = item
            .get("url_object")
            .and_then(serde_json::Value::as_array)
            .and_then(|arr| arr.first())
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let title = first_uo
            .get("title")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let en_name = first_uo
            .get("en_api_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let type_name = first_uo
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let ref_id = semantic_ref_id(en_name, type_name);
        if is_no_data && first_uo.is_null() {
            continue;
        }
        let mut body = if table.is_empty() {
            "(无数据)".to_string()
        } else {
            table.to_string()
        };
        if !card_desc.is_empty() {
            body = format!("{card_desc}\n{body}");
        }
        if !title.is_empty() && !body.starts_with(&title) {
            body = format!("{title}\n{body}");
        }
        blocks.push(format!("{} {body}", ref_tag(&ref_id)));
    }
    if blocks.is_empty() {
        "(无数据返回)".to_string()
    } else {
        blocks.join("\n\n")
    }
}

/// 等价源 `parseWebSearchResponse`（`index.ts` 641-702 行）：
/// 解析 `{ data: [{ name/snippet/url/position/datePublishedDisplayText }] }`，
/// 每条拼 `refTag + title + snippet(+发布时间)`；空则 `(无搜索结果)`。
/// 注意与金融表解析区分：WebSearch 无 `table_markdown/url_object`，误用金融解析必空。
pub fn render_websearch_response(parsed: &serde_json::Value) -> String {
    let Some(items) = parsed.get("data").and_then(serde_json::Value::as_array) else {
        return "(无搜索结果)".to_string();
    };
    let mut blocks: Vec<String> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let name = item
            .get("name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let snippet = item
            .get("snippet")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let position = item
            .get("position")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or((idx as u64) + 1);
        let date_published = item
            .get("datePublishedDisplayText")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let mut body = snippet.to_string();
        if !date_published.is_empty() {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str("发布时间：");
            body.push_str(date_published);
        }
        if body.is_empty() || body == "(无数据)" {
            continue;
        }
        let title = if name.is_empty() {
            format!("搜索结果 {position}")
        } else {
            name.to_string()
        };
        let ref_id = semantic_ref_id("", "news");
        let text = if body.starts_with(&title) {
            format!("{} {body}", ref_tag(&ref_id))
        } else {
            format!("{} {title}\n{body}", ref_tag(&ref_id))
        };
        blocks.push(text);
    }
    if blocks.is_empty() {
        "(无搜索结果)".to_string()
    } else {
        blocks.join("\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::JY_OUTPUT_TOKEN_LIMIT;
    use super::abbreviate_en_name;
    use super::is_insufficient_balance_response;
    use super::render_financial_response;
    use pretty_assertions::assert_eq;

    #[test]
    fn output_token_limit_covers_the_byte_budget() {
        // core 按 TruncationPolicy::Tokens(limit) 的 byte_budget() = limit * 4 字节裁；
        // 必须盖住 PREVIEW_BYTE_BUDGET(20,000) + cacheId 提示行（约 400 字节），
        // 否则正文会被 core 从中间截断。
        let core_ceiling_bytes = JY_OUTPUT_TOKEN_LIMIT * 4;
        assert!(
            core_ceiling_bytes >= crate::tool::PREVIEW_BYTE_BUDGET + 2_000,
            "ceiling={core_ceiling_bytes} budget={}",
            crate::tool::PREVIEW_BYTE_BUDGET
        );
        assert_eq!(JY_OUTPUT_TOKEN_LIMIT, 6_000);
    }

    #[test]
    fn abbreviate_matches_source_rule() {
        assert_eq!(abbreviate_en_name("Top10ShareHolders"), "t10s".to_string());
        assert_eq!(abbreviate_en_name("stock"), "stoc".to_string());
        assert_eq!(abbreviate_en_name(""), "".to_string());
    }

    #[test]
    fn insufficient_balance_detected() {
        assert!(is_insufficient_balance_response(
            r#"{"code":100019,"message":"余额不足"}"#
        ));
        // string 编码 code 同样命中。
        assert!(is_insufficient_balance_response(
            r#"{"code":"100019","message":"余额不足,请及时充值"}"#
        ));
        // message 兜底：聚粒不足 / 英文变体。
        assert!(is_insufficient_balance_response(
            r#"{"code":0,"message":"聚粒不足，请充值"}"#
        ));
        assert!(is_insufficient_balance_response(
            r#"{"code":402,"message":"insufficient balance, please recharge"}"#
        ));
    }

    #[test]
    fn insufficient_balance_rejects_normal_data_with_100019_substring() {
        // 工商数字字段含 100019 子串：非欠费结构不得误判。
        assert!(!is_insufficient_balance_response(
            r#"{"data":[{"reg_capital":"100019万元"}]}"#
        ));
        assert!(!is_insufficient_balance_response("not json at all"));
    }

    #[test]
    fn empty_data_returns_no_data_text() {
        let v = serde_json::json!({"data": []});
        assert_eq!(
            render_financial_response(&v, "JY-FinQuery"),
            "(无数据返回)".to_string()
        );
    }

    #[test]
    fn single_row_table_is_transposed() {
        let md = "| 列1 | 列2 |\n|---|---|\n| 值1 | 值2 |";
        let out = super::transpose_single_row_table(md);
        assert!(out.contains("| 字段"), "missing header: {out}");
        assert!(out.contains("列1"), "missing 列1: {out}");
        assert!(out.contains("值1"), "missing 值1: {out}");
    }

    #[test]
    fn multi_row_table_is_untouched() {
        let md = "| a | b |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |";
        assert_eq!(super::transpose_single_row_table(md), md.to_string());
    }
}
