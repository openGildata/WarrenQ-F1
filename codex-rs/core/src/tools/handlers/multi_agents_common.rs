use crate::agent::types::SpawnAgentForkMode;
use crate::config::HARD_MAX_MULTI_AGENT_V2_TIMEOUT_MS;
use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use codex_otel::SessionTelemetry;
use codex_protocol::AgentPath;
use codex_protocol::ThreadId;
use codex_protocol::error::CodexErr;
use codex_protocol::error::CodexErrorDetails;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::protocol::MultiAgentVersion;
use codex_protocol::protocol::SessionSource;
use codex_protocol::protocol::SubAgentSource;
use codex_protocol::user_input::UserInput;
use serde::Serialize;
use serde_json::Value as JsonValue;

/// Minimum V1 wait timeout to prevent tight polling loops from burning CPU.
/// V1 keeps its own floor/defaults; V2 defaults live in `config` and are
/// intentionally longer (3 minutes) now that its wait returns on first finish.
pub(crate) const MIN_WAIT_TIMEOUT_MS: i64 = 10_000;
pub(crate) const DEFAULT_WAIT_TIMEOUT_MS: i64 = 30_000;
pub(crate) const MAX_WAIT_TIMEOUT_MS: i64 = HARD_MAX_MULTI_AGENT_V2_TIMEOUT_MS;
pub(crate) fn function_arguments(payload: ToolPayload) -> Result<String, FunctionCallError> {
    match payload {
        ToolPayload::Function { arguments } => Ok(arguments),
        _ => Err(FunctionCallError::RespondToModel(
            "collab handler received unsupported payload".to_string(),
        )),
    }
}

pub(crate) fn tool_output_json_text<T>(value: &T, tool_name: &str) -> String
where
    T: Serialize,
{
    serde_json::to_string(value).unwrap_or_else(|err| {
        JsonValue::String(format!("failed to serialize {tool_name} result: {err}")).to_string()
    })
}

pub(crate) fn tool_output_response_item<T>(
    call_id: &str,
    payload: &ToolPayload,
    value: &T,
    success: Option<bool>,
    tool_name: &str,
) -> ResponseInputItem
where
    T: Serialize,
{
    FunctionToolOutput::from_text(tool_output_json_text(value, tool_name), success)
        .to_response_item(call_id, payload)
}

pub(crate) fn tool_output_code_mode_result<T>(value: &T, tool_name: &str) -> JsonValue
where
    T: Serialize,
{
    serde_json::to_value(value).unwrap_or_else(|err| {
        JsonValue::String(format!("failed to serialize {tool_name} result: {err}"))
    })
}

pub(crate) fn collab_spawn_error(err: CodexErr) -> FunctionCallError {
    match err.details() {
        CodexErrorDetails::UnsupportedOperation(message) if message == "thread manager dropped" => {
            FunctionCallError::RespondToModel("collab manager unavailable".to_string())
        }
        CodexErrorDetails::AgentLimitReached { max_threads } => {
            FunctionCallError::RespondToModel(format!(
                "agent thread limit reached (max {max_threads} concurrent threads). Do not retry immediately and do not rename the task to bypass the limit: wait for a running sub-agent to finish, then retry once; if the task duplicates an in-flight sub-agent, reuse it with followup_task/send_input instead."
            ))
        }
        CodexErrorDetails::UnsupportedOperation(message) if message.contains("already exists") => {
            FunctionCallError::RespondToModel(format!(
                "{message}. Do not rename the task to bypass this collision: if that sub-agent is still running, wait for it or send it a message; if it already finished, reuse it with followup_task/send_input."
            ))
        }
        CodexErrorDetails::UnsupportedOperation(message) => {
            FunctionCallError::RespondToModel(message.clone())
        }
        _ => FunctionCallError::RespondToModel(format!("collab spawn failed: {err}")),
    }
}

pub(crate) fn record_collab_spawn_failure(
    telemetry: &SessionTelemetry,
    product_sku: Option<&str>,
    err: &CodexErr,
    call_id: &str,
    turn_id: &str,
    fork_mode: Option<&SpawnAgentForkMode>,
    multi_agent_version: MultiAgentVersion,
) {
    let reason = match err.details() {
        CodexErrorDetails::AgentLimitReached { .. } => "limit_reached",
        CodexErrorDetails::InvalidRequest(_) => "invalid_request",
        CodexErrorDetails::ThreadNotFound(_) => "thread_not_found",
        CodexErrorDetails::UnsupportedOperation(_) => "unsupported_operation",
        _ => "internal",
    };
    let fork_mode = match fork_mode {
        None => "none",
        Some(SpawnAgentForkMode::FullHistory) => "all",
    };
    let multi_agent_version = match multi_agent_version {
        MultiAgentVersion::Disabled => "disabled",
        MultiAgentVersion::V1 => "v1",
        MultiAgentVersion::V2 => "v2",
    };
    telemetry
        .clone()
        .with_product_sku(product_sku)
        .record_multi_agent_spawn_failure(
            reason,
            err,
            call_id,
            turn_id,
            fork_mode,
            multi_agent_version,
        );
}

pub(crate) fn collab_agent_error(agent_id: ThreadId, err: CodexErr) -> FunctionCallError {
    match err.details() {
        CodexErrorDetails::ThreadNotFound(id) => {
            FunctionCallError::RespondToModel(format!("agent with id {id} not found"))
        }
        CodexErrorDetails::InternalAgentDied => {
            FunctionCallError::RespondToModel(format!("agent with id {agent_id} is closed"))
        }
        CodexErrorDetails::UnsupportedOperation(_) => {
            FunctionCallError::RespondToModel("collab manager unavailable".to_string())
        }
        _ => FunctionCallError::RespondToModel(format!("collab tool failed: {err}")),
    }
}

/// Keeps V2 request validation distinct from a dropped local manager.
pub(crate) fn collab_v2_agent_error(agent_id: ThreadId, err: CodexErr) -> FunctionCallError {
    match err.details() {
        CodexErrorDetails::UnsupportedOperation(message) if message != "thread manager dropped" => {
            FunctionCallError::RespondToModel(message.clone())
        }
        _ => collab_agent_error(agent_id, err),
    }
}

pub(crate) fn thread_spawn_source(
    parent_thread_id: ThreadId,
    parent_session_source: &SessionSource,
    depth: i32,
    agent_role: Option<&str>,
    task_name: Option<String>,
    agent_title: Option<String>,
) -> Result<SessionSource, FunctionCallError> {
    let agent_path = task_name
        .as_deref()
        .map(|task_name| {
            parent_session_source
                .get_agent_path()
                .unwrap_or_else(AgentPath::root)
                .join(task_name)
                .map_err(FunctionCallError::RespondToModel)
        })
        .transpose()?;
    Ok(SessionSource::SubAgent(SubAgentSource::ThreadSpawn {
        parent_thread_id,
        depth,
        agent_path,
        agent_nickname: None,
        agent_role: agent_role.map(str::to_string),
        agent_title,
    }))
}

pub(crate) fn parse_collab_input(
    message: Option<String>,
    items: Option<Vec<UserInput>>,
) -> Result<Vec<UserInput>, FunctionCallError> {
    match (message, items) {
        (Some(_), Some(_)) => Err(FunctionCallError::RespondToModel(
            "Provide either message or items, but not both. Retry with a single task payload: a self-contained message stating goal, scope/files, deliverables, and acceptance criteria, or structured items."
                .to_string(),
        )),
        (None, None) => Err(FunctionCallError::RespondToModel(
            "No task was passed: provide one of `message` or `items`. Retry spawn_agent with a self-contained message stating goal, scope/files, deliverables, and acceptance criteria, or with structured items."
                .to_string(),
        )),
        (Some(message), None) => {
            if message.trim().is_empty() {
                return Err(FunctionCallError::RespondToModel(
                    "Empty message can't be sent to an agent. Retry with a non-empty, self-contained message stating goal, scope/files, deliverables, and acceptance criteria."
                        .to_string(),
                ));
            }
            Ok(vec![UserInput::Text {
                text: message,
                text_elements: Vec::new(),
            }])
        }
        (None, Some(items)) => {
            if items.is_empty() {
                return Err(FunctionCallError::RespondToModel(
                    "Items can't be empty. Retry with at least one structured item, or with a self-contained message stating goal, scope/files, deliverables, and acceptance criteria."
                        .to_string(),
                ));
            }
            Ok(items)
        }
    }
}
