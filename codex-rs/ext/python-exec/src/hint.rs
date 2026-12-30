//! `python_exec` 使用建议（模型可见，每轮一次）。
//!
//! 工具 description 里那句“Prefer this over exec_command+shell for Python work”
//! 只在模型读到 description 后才生效；实测（2026-12-25 光伏报告会话）模型仍习惯
//! 在 `exec_command` 里拼 `python -c` / heredoc，且 PowerShell 直接 ParserError。
//! 所以在 `DeveloperCapabilities` 槽位补一条常驻提示，形式与
//! `ext/jy-financial-data/src/discipline.rs` 的 JY 提示一致：
//! 每轮一次、<2000 字符、只给正向建议，不下硬约束。

use codex_extension_api::PromptFragment;
use codex_protocol::models::ContentItemKind;

/// 全局提示正文（模型可见，一次生效）。
pub const PYTHON_EXEC_USAGE_HINT: &str = "python_exec 使用建议：纯 Python 的取数计算、数据处理、docx/xlsx/pdf 读写与校验，直接调用 python_exec 传代码字符串即可（不经 shell，无引号/换行转义问题，UTF-8 直出，工作区可 import）。不要用 exec_command 拼 `python -c`、`python - <<PY` 这类内联脚本（部分 shell 不支持 heredoc，直接 ParserError）。只有需要与 shell 命令组合（管道、进程管理、切换目录）、需要长驻或交互式进程、或要按路径跑工作区里已有脚本时，才用 exec_command。";

/// hint fragment 的内容分类（归属 python_exec 扩展）。
pub fn python_exec_hint_kind() -> ContentItemKind {
    ContentItemKind("python_exec.usage_hint".to_string())
}

/// 构造模型可见的提示 fragment（`DeveloperCapabilities` 槽位）。
pub fn python_exec_hint_fragment() -> PromptFragment {
    PromptFragment::developer_capability(PYTHON_EXEC_USAGE_HINT, python_exec_hint_kind())
}

#[cfg(test)]
mod tests {
    use super::PYTHON_EXEC_USAGE_HINT;

    #[test]
    fn points_inline_python_at_the_tool() {
        for key in ["python_exec", "exec_command", "python -c"] {
            assert!(PYTHON_EXEC_USAGE_HINT.contains(key), "missing hint: {key}");
        }
    }

    #[test]
    fn hint_stays_within_token_budget() {
        // 全局提示每轮发送一次，长度必须收敛：上限 2000 chars。
        assert!(PYTHON_EXEC_USAGE_HINT.chars().count() < 2000);
    }

    #[test]
    fn hint_is_advice_not_a_hard_rule() {
        // 与 JY 提示同口径：只给正向建议，硬约束措辞会让模型在非 Python 场景也保守停手。
        for banned in ["禁", "必停", "违规", "强制", "上限"] {
            assert!(
                !PYTHON_EXEC_USAGE_HINT.contains(banned),
                "hard rule leaked: {banned}"
            );
        }
    }
}
