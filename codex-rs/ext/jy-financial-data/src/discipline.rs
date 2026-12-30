//! JY 全局提示（warrenq-0.4.0 `call-retriever-prompt.ts` / `agents/data-executor.md` /
//! `SYSTEM(3).md §3.5` 精简迁移）。
//!
//! 原「JY取数纪律」9 条硬约束（3 次上限 / 禁并发 / 违规预判 / 筛选强制首调 / 分批 …）
//! 已整段删除：复盘显示硬上限 + 禁上网会让模型在“非空但正文残缺”时直接停手
//! （wq-f1-harness 失分复盘 V22-013 / LEG-035）。此处只保留 JY-WebSearch 一条使用建议。
//!
//! 挂载方式：`JyExtension` 以 `ContextContributor::contribute_thread_context`
//! 下发一条 `DeveloperCapabilities` fragment，每轮一次（见 `extension.rs`）。
//! 逐工具路由与口径默认值由各工具 `description`（`defs.rs`）承担，此处不重复。
//! 决策层（T1-T5/探索收敛/证伪闸门）与 DSH 宿主件（`[[E-xxx]]`/canvas/`file:`）不迁移。

use codex_extension_api::ExtensionData;
use codex_extension_api::PromptFragment;
use codex_protocol::models::ContentItemKind;

/// JY 全局提示正文（模型可见，一次生效）：只留 JY-WebSearch 使用建议。
///
/// 原 9 条硬约束（调用上限 / 禁并发 / 违规预判 / 筛选强制首调 / 分批）已整段删除，
/// 逐工具路由与口径默认值仍由各工具 `description`（`defs.rs`）承担。
pub const JY_DISCIPLINE: &str = "JY-WebSearch 使用建议：优先走 JY 相关链路；链路查空或返回正文不完整时，可用 JY-WebSearch 补充证据。";

/// discipline fragment 的内容分类（归属 JY 扩展）。
pub fn jy_discipline_kind() -> ContentItemKind {
    ContentItemKind("jy.retrieval_discipline".to_string())
}

/// 构造模型可见的提示 fragment（`DeveloperCapabilities` 槽位）。
pub fn jy_discipline_fragment() -> PromptFragment {
    PromptFragment::developer_capability(JY_DISCIPLINE, jy_discipline_kind())
}

/// 线程可用时返回提示 fragment，否则返回空（避免无 JY 环境时污染提示词）。
pub fn jy_discipline_for_thread(thread_store: &ExtensionData) -> Vec<PromptFragment> {
    let available = thread_store
        .get::<crate::extension::JyExtensionConfig>()
        .is_some_and(|cfg| cfg.available);
    if available {
        vec![jy_discipline_fragment()]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::JY_DISCIPLINE;

    #[test]
    fn keeps_only_websearch_hint() {
        for key in ["JY-WebSearch", "补充证据"] {
            assert!(JY_DISCIPLINE.contains(key), "missing hint: {key}");
        }
    }

    #[test]
    fn drops_hard_rules() {
        // 硬约束整段删除：不得再出现“禁/必停/违规/强制/上限”这类措辞，
        // 否则模型在“非空但正文残缺”时会保守停手（复盘 V22-013 / LEG-035）。
        for banned in ["禁", "必停", "违规", "强制", "上限", "≤20"] {
            assert!(
                !JY_DISCIPLINE.contains(banned),
                "hard rule leaked: {banned}"
            );
        }
    }

    #[test]
    fn discipline_stays_within_token_budget() {
        // 全局提示每轮发送一次，长度必须收敛：上限 2000 chars。
        assert!(JY_DISCIPLINE.chars().count() < 2000);
    }

    #[test]
    fn discipline_does_not_carry_decision_layer() {
        // 决策层（T1-T5/探索收敛/证伪）不迁移，避免给 dev 提效加轮次。
        for banned in ["T1", "T5", "探索收敛", "证伪", "[[E-"] {
            assert!(!JY_DISCIPLINE.contains(banned), "banned: {banned}");
        }
    }
}
