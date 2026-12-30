//! Implements the MultiAgentV2 collaboration tool surface.

use crate::agent::AgentStatus;
use crate::agent::agent_resolver::resolve_agent_target;
use crate::agent::types::AgentMessage;
use crate::function_tool::FunctionCallError;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::multi_agents_common::*;
use crate::tools::handlers::parse_arguments;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_protocol::items::CollabAgentTool;
use codex_protocol::items::CollabAgentToolCallItem;
use codex_protocol::items::CollabAgentToolCallStatus;
use codex_protocol::items::SubAgentActivityItem;
use codex_protocol::items::TurnItem;
use codex_protocol::models::ResponseInputItem;
use codex_protocol::openai_models::ReasoningEffort;
use codex_protocol::protocol::SubAgentActivityKind;
use codex_tools::ToolName;
use serde::Deserialize;
use serde::Serialize;
use serde_json::Value as JsonValue;

pub(crate) use followup_task::Handler as FollowupTaskHandler;
pub(crate) use interrupt_agent::Handler as InterruptAgentHandler;
pub(crate) use list_agents::Handler as ListAgentsHandler;
pub(crate) use send_message::Handler as SendMessageHandler;
pub(crate) use spawn::Handler as SpawnAgentHandler;
pub(crate) use wait::Handler as WaitAgentHandler;

mod analytics;
mod followup_task;
mod interrupt_agent;
mod list_agents;
mod message_tool;
mod send_message;
mod spawn;
pub(crate) mod wait;

pub(crate) async fn emit_sub_agent_activity(
    session: &crate::session::session::Session,
    turn: &crate::session::turn_context::TurnContext,
    item: SubAgentActivityItem,
) {
    let item = TurnItem::SubAgentActivity(item);
    session.emit_turn_item_started(turn, &item).await;
    session.emit_turn_item_completed(turn, item).await;
}

/// Whether the turn's provider can carry an inter-agent message body as an
/// `encrypted_content` content part.
///
/// Only OpenAI-backed gateways interpret that part. Everywhere else the body is
/// dropped, so a sub-agent spawned with a task would start with an empty
/// `NEW_TASK`; those providers always send the message as plaintext, which is
/// the same shape the child→parent final answer already uses.
pub(crate) fn provider_supports_encrypted_agent_messages(
    turn: &crate::session::turn_context::TurnContext,
) -> bool {
    turn.provider.info().is_openai()
}

pub(crate) fn agent_message_from_tool(
    message: String,
    source: &crate::tools::context::ToolCallSource,
    turn: &crate::session::turn_context::TurnContext,
) -> AgentMessage {
    if !provider_supports_encrypted_agent_messages(turn)
        || matches!(
            source,
            crate::tools::context::ToolCallSource::DirectPlaintextMessage
        )
    {
        AgentMessage::Plaintext(message)
    } else {
        AgentMessage::Encrypted(message)
    }
}

/// Rejects a V2 management tool call from a leaf sub-agent.
///
/// Leaves keep `send_message` (to their parent) and nothing else: every other
/// management tool would let a leaf observe or steer its siblings. The tool
/// plan already withholds them; this is the defense-in-depth check for a stale
/// or deferred tool list that still offers one.
pub(crate) fn reject_leaf_management_call(
    turn: &crate::session::turn_context::TurnContext,
    tool: &str,
) -> Result<(), FunctionCallError> {
    if !crate::tools::spec_plan::is_leaf_thread_spawn_caller(&turn.session_source) {
        return Ok(());
    }
    Err(FunctionCallError::RespondToModel(format!(
        "{tool} rejected: you are a leaf sub-agent. Other agents are not yours to inspect or steer; finish your own task and report blockers to your parent in your final answer."
    )))
}
