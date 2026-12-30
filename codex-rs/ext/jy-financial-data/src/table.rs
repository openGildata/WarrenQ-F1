//! 上游 markdown 表 → `header + rows`（缓存与 JY-Compute 的数据底座）。
//!
//! 上游 `data[].table_markdown` 是 markdown 表；这里把它解析成结构化行列，
//! 供统一 spill store 存进缓存、[`crate::coderun`] 传给脚本。
//!
//! 两条来自线上的口径（踩过坑，勿改）：
//! - **多 block 取 unionHeader 并按列名对齐**：第二块的特有列不能被第一块的 header 截断；
//! - **没有表头的块直接跳过**：上游空结果会回一行占位文本（如“未获取到有效数据”），
//!   把它当表头会污染 unionHeader，也会让行数虚高。

use std::collections::HashMap;

use crate::output::parse_table_cells;

/// 解析出来的一张表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// 从上游响应体里抽表（`data` 或 `results` 数组的 `table_markdown`）。
///
/// 没有表/全空 → `None`（此时不建缓存，也不给模型加 cacheId 提示）。
pub fn extract_tables(parsed: &serde_json::Value) -> Option<Table> {
    let items = parsed
        .get("data")
        .and_then(serde_json::Value::as_array)
        .or_else(|| parsed.get("results").and_then(serde_json::Value::as_array))?;

    let mut blocks: Vec<Table> = Vec::new();
    for item in items {
        let markdown = item
            .get("table_markdown")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        if markdown.is_empty() {
            continue;
        }
        if let Some(table) = parse_markdown_table(markdown) {
            blocks.push(table);
        }
    }
    merge_blocks(blocks)
}

/// 表 → markdown（`| a | b |` + 分隔行 + 各行），供预览重建使用。
pub fn table_to_markdown(header: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push('|');
    for cell in header {
        out.push(' ');
        out.push_str(&markdown_cell(cell));
        out.push_str(" |");
    }
    out.push('\n');
    out.push('|');
    for _ in header {
        out.push_str(" --- |");
    }
    for row in rows {
        out.push('\n');
        out.push('|');
        for cell in row {
            out.push(' ');
            out.push_str(&markdown_cell(cell));
            out.push_str(" |");
        }
    }
    out
}

/// 单元格进 markdown 表：`|` 会切坏列，换成 `¦`；换行压成空格。
fn markdown_cell(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '|' => '¦',
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// 预览用：把 `parsed` 里每块 `table_markdown` 重写成只保留前 `max_rows` 行（跨 block 累计），
/// 额度用完的 block 直接丢掉；非表 block（无 `table_markdown`）原样保留。
///
/// 返回 `(新 parsed, 实际保留的行数)`。渲染仍走既有 `render_financial_response`，
/// 这样 refId / cardDesc / title 一个都不丢。
pub fn preview_parsed(parsed: &serde_json::Value, max_rows: usize) -> (serde_json::Value, usize) {
    let key = if parsed
        .get("data")
        .and_then(serde_json::Value::as_array)
        .is_some()
    {
        "data"
    } else if parsed
        .get("results")
        .and_then(serde_json::Value::as_array)
        .is_some()
    {
        "results"
    } else {
        return (parsed.clone(), 0);
    };
    let Some(items) = parsed.get(key).and_then(serde_json::Value::as_array) else {
        return (parsed.clone(), 0);
    };
    let mut budget = max_rows;
    let mut kept = 0usize;
    let mut out_items: Vec<serde_json::Value> = Vec::with_capacity(items.len());
    for item in items {
        let markdown = item
            .get("table_markdown")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(table) = parse_markdown_table(markdown) else {
            // 非表 block（只有 title/cardDesc）：原样留下，不占行额度。
            out_items.push(item.clone());
            continue;
        };
        if table.rows.is_empty() {
            out_items.push(item.clone());
            continue;
        }
        if budget == 0 {
            // 额度用完：后面的表 block 直接丢掉（其行已在缓存里）。
            continue;
        }
        let take = table.rows.len().min(budget);
        let mut new_item = item.clone();
        if let Some(obj) = new_item.as_object_mut() {
            obj.insert(
                "table_markdown".to_string(),
                serde_json::Value::String(table_to_markdown(&table.header, &table.rows[..take])),
            );
        }
        out_items.push(new_item);
        budget -= take;
        kept += take;
    }
    let mut out = parsed.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.insert(key.to_string(), serde_json::Value::Array(out_items));
    }
    (out, kept)
}

/// 自适应预览行数：在 `byte_budget` 内尽量多给，`min_rows` 保底、`max_rows` 封顶。
///
/// 一行可能很长（15 列 × 30 汉字 ≈ 1.4KB），固定 20 行会撑爆 core 的历史截断预算
/// （实测 `history_truncation_token_limit=3000` → 约 12000 字节），所以按字节算。
pub fn preview_row_budget(
    table: &Table,
    byte_budget: usize,
    min_rows: usize,
    max_rows: usize,
) -> usize {
    let header_bytes: usize = table
        .header
        .iter()
        .map(|cell| cell.len() + 4)
        .sum::<usize>()
        + 8;
    let mut used = header_bytes.min(byte_budget);
    let mut take = 0usize;
    for row in &table.rows {
        if take >= max_rows {
            break;
        }
        let row_bytes: usize = row.iter().map(|cell| cell.len() + 4).sum::<usize>() + 2;
        if used + row_bytes > byte_budget && take >= min_rows {
            break;
        }
        used += row_bytes;
        take += 1;
    }
    take.max(min_rows.min(table.rows.len()))
}

/// 解析单张 markdown 表；无表头 / 无分隔行 → `None`。
pub fn parse_markdown_table(markdown: &str) -> Option<Table> {
    let lines: Vec<&str> = markdown
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = lines
        .iter()
        .position(|line| line.trim_start().starts_with('|'))?;
    let separator = lines.get(start + 1)?;
    if !is_separator_line(separator) {
        return None;
    }
    let header = parse_table_cells(lines.get(start)?);
    if header.is_empty() || header.iter().all(|cell| cell.trim().is_empty()) {
        return None;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for line in lines.iter().skip(start + 2) {
        if !line.trim_start().starts_with('|') {
            break;
        }
        let cells = parse_table_cells(line);
        if cells.iter().all(|cell| cell.trim().is_empty()) {
            continue;
        }
        rows.push(cells);
    }
    Some(Table { header, rows })
}

fn is_separator_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty()
        && trimmed.contains('-')
        && trimmed
            .chars()
            .all(|c| c.is_whitespace() || c == '|' || c == ':' || c == '-')
}

/// 多 block 合并：unionHeader（按首次出现顺序）+ 按列名对齐，缺失格填空。
fn merge_blocks(blocks: Vec<Table>) -> Option<Table> {
    if blocks.is_empty() {
        return None;
    }
    let mut header: Vec<String> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut per_block_maps: Vec<Vec<Option<usize>>> = Vec::with_capacity(blocks.len());
    for block in &blocks {
        let mut map: Vec<Option<usize>> = Vec::with_capacity(block.header.len());
        for name in &block.header {
            let key = name.trim().to_string();
            if key.is_empty() {
                map.push(None);
                continue;
            }
            let slot = match index.get(&key) {
                Some(slot) => *slot,
                None => {
                    let slot = header.len();
                    header.push(key.clone());
                    index.insert(key, slot);
                    slot
                }
            };
            map.push(Some(slot));
        }
        per_block_maps.push(map);
    }
    if header.is_empty() {
        return None;
    }
    let mut rows: Vec<Vec<String>> = Vec::new();
    for (block, map) in blocks.iter().zip(per_block_maps.iter()) {
        for row in &block.rows {
            let mut out = vec![String::new(); header.len()];
            for (src_idx, slot) in map.iter().enumerate() {
                let Some(slot) = slot else { continue };
                let Some(value) = row.get(src_idx) else {
                    continue;
                };
                out[*slot] = value.clone();
            }
            rows.push(out);
        }
    }
    if rows.is_empty() {
        return None;
    }
    Some(Table { header, rows })
}

/// 把脚本 stdout 的 JSON（对象数组 / 二维数组）落成表，供 `JY-Compute(cacheSave=true)` 建新缓存。
///
/// - `[{"a":1,"b":"x"}, …]` → 键的并集做表头；
/// - `[["a","b"],[1,"x"], …]` → 首行做表头。
pub fn table_from_json(text: &str) -> Option<Table> {
    let trimmed = text.trim();
    if !trimmed.starts_with('[') {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let items = parsed.as_array()?;
    if items.is_empty() {
        return None;
    }
    if items.iter().all(serde_json::Value::is_object) {
        let mut header: Vec<String> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            for key in obj.keys() {
                if !index.contains_key(key) {
                    let slot = header.len();
                    header.push(key.clone());
                    index.insert(key.clone(), slot);
                }
            }
        }
        if header.is_empty() {
            return None;
        }
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(items.len());
        for item in items {
            let Some(obj) = item.as_object() else {
                continue;
            };
            let mut row = vec![String::new(); header.len()];
            for (key, value) in obj {
                let Some(slot) = index.get(key) else { continue };
                row[*slot] = json_cell_to_string(value);
            }
            rows.push(row);
        }
        return Some(Table { header, rows });
    }
    if items.iter().all(serde_json::Value::is_array) {
        let header: Vec<String> = items
            .first()?
            .as_array()?
            .iter()
            .map(json_cell_to_string)
            .collect();
        if header.is_empty() {
            return None;
        }
        let mut rows: Vec<Vec<String>> = Vec::new();
        for item in items.iter().skip(1) {
            let cells = item.as_array()?;
            rows.push(cells.iter().map(json_cell_to_string).collect());
        }
        if rows.is_empty() {
            return None;
        }
        return Some(Table { header, rows });
    }
    None
}

fn json_cell_to_string(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn single_block_table_is_parsed() {
        let md =
            "| 证券简称 | 净利润 |\n| --- | --- |\n| 贵州茅台 | 862.28亿 |\n| 五粮液 | 318.53亿 |";
        let table = parse_markdown_table(md).unwrap_or_else(|| panic!("table parsed"));
        assert_eq!(
            table.header,
            vec!["证券简称".to_string(), "净利润".to_string()]
        );
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][1], "862.28亿");
    }

    #[test]
    fn placeholder_block_without_header_is_skipped() {
        let parsed = serde_json::json!({
            "data": [
                { "table_markdown": "未获取到有效数据" },
                { "table_markdown": "| 证券简称 | 净利润 |\n| --- | --- |\n| 贵州茅台 | 862.28亿 |" }
            ]
        });
        let table = extract_tables(&parsed).unwrap_or_else(|| panic!("table"));
        assert_eq!(
            table.header,
            vec!["证券简称".to_string(), "净利润".to_string()]
        );
        assert_eq!(table.rows.len(), 1);
    }

    #[test]
    fn multi_block_uses_union_header_and_aligns_by_name() {
        let parsed = serde_json::json!({
            "data": [
                { "table_markdown": "| 证券简称 | 净利润 |\n| --- | --- |\n| 贵州茅台 | 862.28亿 |" },
                { "table_markdown": "| 证券简称 | 市盈率 |\n| --- | --- |\n| 五粮液 | 18.2 |" }
            ]
        });
        let table = extract_tables(&parsed).unwrap_or_else(|| panic!("table"));
        assert_eq!(
            table.header,
            vec![
                "证券简称".to_string(),
                "净利润".to_string(),
                "市盈率".to_string()
            ]
        );
        assert_eq!(table.rows.len(), 2);
        // 第一块没有市盈率列 → 补空；第二块没有净利润列 → 补空。
        assert_eq!(table.rows[0], vec!["贵州茅台", "862.28亿", ""]);
        assert_eq!(table.rows[1], vec!["五粮液", "", "18.2"]);
    }

    #[test]
    fn no_table_returns_none() {
        let parsed = serde_json::json!({ "data": [{ "table_markdown": "(无数据)" }] });
        assert!(extract_tables(&parsed).is_none());
        assert!(extract_tables(&serde_json::json!({"code": 0})).is_none());
    }

    #[test]
    fn json_object_array_becomes_table() {
        let table = table_from_json(r#"[{"a":1,"b":"x"},{"a":2,"c":"y"}]"#)
            .unwrap_or_else(|| panic!("json table"));
        assert_eq!(
            table.header,
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
        assert_eq!(table.rows[0], vec!["1", "x", ""]);
        assert_eq!(table.rows[1], vec!["2", "", "y"]);
        assert!(table_from_json("not json").is_none());
        assert!(table_from_json("[]").is_none());
    }

    #[test]
    fn json_matrix_uses_first_row_as_header() {
        let table = table_from_json(r#"[["name","v"],["a",1],["b",2]]"#)
            .unwrap_or_else(|| panic!("json matrix"));
        assert_eq!(table.header, vec!["name".to_string(), "v".to_string()]);
        assert_eq!(table.rows.len(), 2);
    }

    #[test]
    fn markdown_roundtrip_keeps_header_and_rows() {
        let header = vec!["证券简称".to_string(), "净利润".to_string()];
        let rows = vec![
            vec!["贵州茅台".to_string(), "862.28亿".to_string()],
            vec!["五粮液".to_string(), "318.53亿".to_string()],
        ];
        let markdown = table_to_markdown(&header, &rows);
        let parsed = parse_markdown_table(&markdown).unwrap_or_else(|| panic!("roundtrip"));
        assert_eq!(parsed.header, header);
        assert_eq!(parsed.rows, rows);
    }

    #[test]
    fn markdown_cell_neutralizes_pipe_and_newline() {
        let markdown = table_to_markdown(
            &["a".to_string(), "b".to_string()],
            &[vec!["x|y".to_string(), "l1\nl2".to_string()]],
        );
        let parsed = parse_markdown_table(&markdown).unwrap_or_else(|| panic!("parse"));
        assert_eq!(parsed.header.len(), 2);
        assert_eq!(parsed.rows[0].len(), 2);
        assert_eq!(parsed.rows[0][0], "x¦y");
        assert_eq!(parsed.rows[0][1], "l1 l2");
    }

    #[test]
    fn preview_parsed_keeps_only_the_budgeted_rows() {
        let many: String = (0..50)
            .map(|i| format!("| 标的{i} | {i}.00 |"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = serde_json::json!({
            "data": [{ "table_markdown": format!("| 证券简称 | 净利润 |\n| --- | --- |\n{many}") }]
        });
        let (preview, kept) = preview_parsed(&parsed, 5);
        assert_eq!(kept, 5);
        let table = extract_tables(&preview).unwrap_or_else(|| panic!("preview table"));
        assert_eq!(table.rows.len(), 5);
        assert_eq!(table.rows[0][0], "标的0");
        assert_eq!(table.rows[4][0], "标的4");
    }

    #[test]
    fn preview_parsed_keeps_non_table_blocks_and_drops_overflow() {
        let parsed = serde_json::json!({
            "data": [
                { "table_markdown": "| a |\n| --- |\n| 1 |\n| 2 |" },
                { "url_object": [{ "title": "只有标题" }] },
                { "table_markdown": "| a |\n| --- |\n| 3 |\n| 4 |" }
            ]
        });
        let (preview, kept) = preview_parsed(&parsed, 2);
        assert_eq!(kept, 2);
        let items = preview
            .get("data")
            .and_then(serde_json::Value::as_array)
            .unwrap_or_else(|| panic!("items"));
        // 第 1 块吃掉全部额度；非表 block 保留；第 3 块被丢掉。
        assert_eq!(items.len(), 2);
        assert!(items[1].get("url_object").is_some());
    }

    #[test]
    fn preview_row_budget_shrinks_for_wide_rows() {
        let header = vec!["列".to_string(); 12];
        let wide: Vec<Vec<String>> = (0..40)
            .map(|i| vec!["汉字".repeat(10) + &i.to_string(); 12])
            .collect();
        let table = Table { header, rows: wide };
        let n = preview_row_budget(&table, 4_000, 5, 20);
        assert!((5..=20).contains(&n), "n={n}");
        // 宽行（每行约 900+ 字节）在 4000 字节预算下不能给到 20 行。
        assert!(n < 20, "n={n}");

        let narrow = Table {
            header: vec!["a".to_string()],
            rows: (0..40).map(|i| vec![i.to_string()]).collect(),
        };
        assert_eq!(preview_row_budget(&narrow, 4_000, 5, 20), 20);
    }
}
