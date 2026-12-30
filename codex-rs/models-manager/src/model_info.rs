use codex_protocol::config_types::Personality;
use codex_protocol::config_types::ReasoningSummary;
use codex_protocol::openai_models::ApplyPatchToolType;
use codex_protocol::openai_models::ConfigShellToolType;
use codex_protocol::openai_models::ModelInfo;
use codex_protocol::openai_models::ModelMessages;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::TruncationMode;
use codex_protocol::openai_models::TruncationPolicyConfig;
use codex_protocol::openai_models::WebSearchToolType;
use codex_protocol::openai_models::default_input_modalities;
use codex_protocol::protocol::MultiAgentVersion;

use crate::config::ModelsManagerConfig;
use codex_utils_output_truncation::approx_bytes_for_tokens;
use tracing::warn;

pub const BASE_INSTRUCTIONS: &str = include_str!("../prompt.md");
const PERSONALITY_SECTION_HEADER: &str = "# Personality";

pub fn with_config_overrides(mut model: ModelInfo, config: &ModelsManagerConfig) -> ModelInfo {
    if let Some(context_window) = config.model_context_window {
        model.context_window = Some(
            model
                .max_context_window
                .map_or(context_window, |max_context_window| {
                    context_window.min(max_context_window)
                }),
        );
    }
    if let Some(auto_compact_token_limit) = config.model_auto_compact_token_limit {
        model.auto_compact_token_limit = Some(auto_compact_token_limit);
    }
    if let Some(token_limit) = config.tool_output_token_limit {
        model.truncation_policy = match model.truncation_policy.mode {
            TruncationMode::Bytes => {
                let byte_limit =
                    i64::try_from(approx_bytes_for_tokens(token_limit)).unwrap_or(i64::MAX);
                TruncationPolicyConfig::bytes(byte_limit)
            }
            TruncationMode::Tokens => {
                let limit = i64::try_from(token_limit).unwrap_or(i64::MAX);
                TruncationPolicyConfig::tokens(limit)
            }
        };
    }

    if let Some(base_instructions) = &config.base_instructions {
        let model_messages = model.model_messages.get_or_insert_default();
        model_messages.instructions_template = Some(base_instructions.clone());
    } else if config.personality == Some(Personality::None)
        && let Some(instructions_template) = model
            .model_messages
            .as_mut()
            .and_then(|messages| messages.instructions_template.as_mut())
    {
        *instructions_template = strip_personality_section(std::mem::take(instructions_template));
    }

    model
}

fn strip_personality_section(mut instructions: String) -> String {
    let mut section_start = None;
    let mut section_end = None;
    let mut offset = 0;

    for line_with_ending in instructions.split_inclusive('\n') {
        let line = match line_with_ending.strip_suffix('\n') {
            Some(line) => line.strip_suffix('\r').unwrap_or(line),
            None => line_with_ending,
        };
        if section_start.is_some() {
            if is_h1_heading(line) {
                section_end = Some(offset);
                break;
            }
        } else if line == PERSONALITY_SECTION_HEADER {
            section_start = Some(offset);
        }
        offset += line_with_ending.len();
    }

    if let Some(section_start) = section_start {
        let section_end = section_end.unwrap_or(instructions.len());
        instructions.replace_range(section_start..section_end, "");
    }

    instructions
}

fn is_h1_heading(line: &str) -> bool {
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')
}

/// Third-party slugs known to speak the full Responses tool protocol
/// (function tools + freeform `apply_patch`) although absent from the
/// bundled catalog. They skip the minimal fallback so threads get the
/// complete Direct-mode tool surface instead of `exec_command` only.
const FULL_TOOL_MODEL_SLUGS: &[&str] = &["muse-spark-1.3-contributor"];

pub(crate) fn is_full_tool_slug(slug: &str) -> bool {
    // Accept namespaced forms such as `provider/muse-spark-1.3-contributor`.
    let base = slug.rsplit('/').next().unwrap_or(slug);
    FULL_TOOL_MODEL_SLUGS.contains(&base)
}

/// Gildata 网关模型（与 `app-server/src/model_catalog.rs` 的 GILDATA_MODELS 同步）。
///
/// 它们不在 bundled `models.json` 里，所以走本文件的 fallback 元数据；而 fallback
/// 的 `apply_patch_tool_type` 是 `None`，core 只在 `is_some()` 时才注册 apply_patch
/// （`core/src/tools/spec_plan.rs`）→ 模型只能拿 shell 写文件（PowerShell here-string，
/// 长命令撞 CreateProcessAsUserW 206）。
///
/// 补 `apply_patch` 并默认走 V2 多智能体：`multi_agent_version` 未声明时设为
/// `V2`；`supports_search_tool` / `experimental_supported_tools` 仍是 fallback
/// 默认（这些工具类型网关未验证）。
const GILDATA_APPLY_PATCH_SLUGS: &[&str] = &[
    "qwen3.8-flash",
    "qwen3.8-max",
    "DeepSeek-V4-Pro",
    "DeepSeek-V4.1-Flash",
];

pub(crate) fn is_gildata_apply_patch_slug(slug: &str) -> bool {
    // Accept namespaced forms such as `gildata/DeepSeek-V4.1-Flash`.
    let base = slug.rsplit('/').next().unwrap_or(slug);
    GILDATA_APPLY_PATCH_SLUGS.contains(&base)
}

/// Gildata 网关模型的官方最大输出 token（单轮对话+推理的硬上限）。
///
/// - Qwen3.8-Flash / Qwen3.8-Max：131072（阿里云百炼官方文档「最大输出长度」）
/// - DeepSeek-V4-Pro / DeepSeek-V4.1-Flash：393216（DeepSeek 官方 API 文档
///   `GET /models` 的 `max_output_tokens` 字段）
const GILDATA_MAX_OUTPUT_TOKENS: &[(&str, u64)] = &[
    ("qwen3.8-flash", 131_072),
    ("qwen3.8-max", 131_072),
    ("DeepSeek-V4-Pro", 393_216),
    ("DeepSeek-V4.1-Flash", 393_216),
];

/// 查 Gildata 模型官方最大输出 token；未知 slug 返回 `None`（不下发该参数，
/// 由上游用自身默认值）。接受 `gildata/<slug>` 命名空间形式。
pub fn gildata_max_output_tokens_for_slug(slug: &str) -> Option<u64> {
    let base = slug.rsplit('/').next().unwrap_or(slug);
    GILDATA_MAX_OUTPUT_TOKENS
        .iter()
        .find(|(known_slug, _limit)| *known_slug == base)
        .map(|(_slug, limit)| *limit)
}

/// Give a Gildata descriptor the freeform `apply_patch` tool and the V2
/// multi-agent default.
///
/// Both fields are only filled when still `None`, so a catalog entry that
/// already advertises its own values keeps them.
pub fn with_gildata_apply_patch(mut model: ModelInfo) -> ModelInfo {
    if model.apply_patch_tool_type.is_none() {
        model.apply_patch_tool_type = Some(ApplyPatchToolType::Freeform);
    }
    if model.multi_agent_version.is_none() {
        model.multi_agent_version = Some(MultiAgentVersion::V2);
    }
    model
}

/// Upgrade a fallback (or metadata-poor catalog) descriptor to the full
/// tool surface for a known third-party slug. Deliberately leaves
/// `tool_mode` unset (Direct, safe for third-party models),
/// `use_responses_lite` off, and `used_fallback_model_metadata` set.
pub fn upgrade_full_tool_model(mut model: ModelInfo) -> ModelInfo {
    model.apply_patch_tool_type = Some(ApplyPatchToolType::Freeform);
    model.supports_search_tool = true;
    model.multi_agent_version = Some(MultiAgentVersion::V1);
    model.experimental_supported_tools = vec![
        "request_user_input_async".to_string(),
        "send_message_to_user_async".to_string(),
        "clock".to_string(),
    ];
    model
}

/// Build a minimal fallback model descriptor for missing/unknown slugs.
pub fn model_info_from_slug(slug: &str) -> ModelInfo {
    warn!("Unknown model {slug} is used. This will use fallback model metadata.");
    let model = ModelInfo {
        slug: slug.to_string(),
        display_name: slug.to_string(),
        description: None,
        default_reasoning_level: None,
        supported_reasoning_levels: Vec::new(),
        shell_type: ConfigShellToolType::UnifiedExec,
        visibility: ModelVisibility::None,
        supported_in_api: true,
        priority: 99,
        additional_speed_tiers: Vec::new(),
        service_tiers: Vec::new(),
        default_service_tier: None,
        available_access_programs: None,
        availability_nux: None,
        upgrade: None,
        model_messages: Some(local_model_messages()),
        include_skills_usage_instructions: false,
        include_plugin_usage_instructions: false,
        include_apps_usage_instructions: false,
        supports_reasoning_summary_parameter: true,
        default_reasoning_summary: ReasoningSummary::Auto,
        support_verbosity: false,
        default_verbosity: None,
        apply_patch_tool_type: None,
        web_search_tool_type: WebSearchToolType::Text,
        truncation_policy: TruncationPolicyConfig::bytes(/*limit*/ 10_000),
        supports_image_detail_original: false,
        context_window: Some(1_000_000),
        max_context_window: Some(1_000_000),
        auto_compact_token_limit: None,
        comp_hash: None,
        effective_context_window_percent: 95,
        experimental_supported_tools: Vec::new(),
        input_modalities: default_input_modalities(),
        used_fallback_model_metadata: true, // this is the fallback model metadata
        supports_search_tool: false,
        supports_experimental_context: false,
        use_responses_lite: false,
        supports_reasoning_effort_updates: false,
        guardian: None,
        node_repl_auto_review_required: false,
        node_repl_disabled: false,
        auto_review_model_override: None,
        model_specialty: None,
        tool_mode: None,
        multi_agent_version: None,
        multi_agent_reasoning_effort: None,
    };
    if is_full_tool_slug(slug) {
        return upgrade_full_tool_model(model);
    }
    if is_gildata_apply_patch_slug(slug) {
        return with_gildata_apply_patch(model);
    }
    model
}

fn local_model_messages() -> ModelMessages {
    ModelMessages {
        instructions_template: Some(BASE_INSTRUCTIONS.to_string()),
        ..Default::default()
    }
}

#[cfg(test)]
#[path = "model_info_tests.rs"]
mod tests;
