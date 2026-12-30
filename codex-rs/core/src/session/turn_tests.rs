use super::*;
use codex_extension_api::ExtensionData;
use codex_extension_api::TurnItemContributor;
use codex_protocol::ResponseItemId;
use codex_protocol::items::AgentMessageContent;
use pretty_assertions::assert_eq;
use std::sync::Arc;
use tracing_subscriber::prelude::*;

struct RewriteAgentMessageContributor;

impl TurnItemContributor for RewriteAgentMessageContributor {
    fn contribute<'a>(
        &'a self,
        _thread_store: &'a ExtensionData,
        _turn_store: &'a ExtensionData,
        item: &'a mut TurnItem,
    ) -> codex_extension_api::ExtensionFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if let TurnItem::AgentMessage(agent_message) = item {
                agent_message.content = vec![AgentMessageContent::Text {
                    text: "plan contributed assistant text".to_string(),
                }];
            }
            Ok(())
        })
    }
}

fn assistant_output_text(text: &str) -> ResponseItem {
    ResponseItem::Message {
        status: None,
        encrypted_content: None,
        id: Some(ResponseItemId::with_suffix("msg", "1")),
        role: "assistant".to_string(),
        content: vec![ContentItem::OutputText {
            annotations: None,
            logprobs: None,
            text: text.to_string(),
        }],
        phase: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

#[test]
fn post_sampling_token_estimate_is_disabled_by_always_on_sinks() {
    let feedback = codex_feedback::CodexFeedback::new();
    let subscriber = tracing_subscriber::registry()
        .with(feedback.logger_layer())
        .with(tracing_subscriber::fmt::layer().with_filter(codex_state::log_db::default_filter()));

    static METADATA: tracing::Metadata<'static> = tracing::metadata! {
        name: "post sampling token estimate filter probe",
        target: POST_SAMPLING_TOKEN_ESTIMATE_TARGET,
        level: tracing::Level::TRACE,
        fields: &["turn_id", "estimated_token_count", "message"],
        callsite: &CALLSITE,
        kind: tracing::metadata::Kind::EVENT.hint(),
    };
    static CALLSITE: tracing::callsite::DefaultCallsite =
        tracing::callsite::DefaultCallsite::new(&METADATA);

    assert!(tracing::Subscriber::register_callsite(&subscriber, &METADATA).is_never());
}

#[tokio::test]
async fn plan_mode_uses_contributed_turn_item_for_last_agent_message() {
    let (mut session, turn_context) = crate::session::tests::make_session_and_context().await;
    let mut builder = codex_extension_api::ExtensionRegistryBuilder::new();
    builder.turn_item_contributor(Arc::new(RewriteAgentMessageContributor));
    session.services.extensions = Arc::new(builder.build());
    let turn_store = ExtensionData::new(turn_context.sub_id.clone());
    let mut state = PlanModeStreamState::new(&turn_context.sub_id);
    let mut last_agent_message = None;
    let item = assistant_output_text("original assistant text");

    let step_context = StepContext::for_test(Arc::new(turn_context));
    let handled = handle_assistant_item_done_in_plan_mode(
        &session,
        &step_context,
        &turn_store,
        &item,
        &mut state,
        /*previously_active_item*/ None,
        &mut last_agent_message,
    )
    .await;

    assert!(handled);
    assert_eq!(
        last_agent_message.as_deref(),
        Some("plan contributed assistant text")
    );
}

fn live_agent(thread_id: ThreadId, path: Option<&str>, status: AgentStatus) -> LiveAgent {
    LiveAgent {
        thread_id,
        metadata: crate::agent::types::AgentMetadata {
            agent_id: Some(thread_id),
            agent_path: path
                .map(|path| AgentPath::try_from(path).expect("test agent path should be valid")),
            ..Default::default()
        },
        status,
    }
}

#[test]
fn completion_gate_decision_bounds_reminders() {
    assert_eq!(
        subagent_completion_gate_decision(0, 0),
        SubagentCompletionGateDecision::Proceed
    );
    assert_eq!(
        subagent_completion_gate_decision(0, SUBAGENT_COMPLETION_GATE_MAX_REMINDERS),
        SubagentCompletionGateDecision::Proceed
    );
    assert_eq!(
        subagent_completion_gate_decision(1, 0),
        SubagentCompletionGateDecision::Remind
    );
    assert_eq!(
        subagent_completion_gate_decision(2, SUBAGENT_COMPLETION_GATE_MAX_REMINDERS - 1),
        SubagentCompletionGateDecision::Remind
    );
    assert_eq!(
        subagent_completion_gate_decision(1, SUBAGENT_COMPLETION_GATE_MAX_REMINDERS),
        SubagentCompletionGateDecision::WarnAndFinish
    );
}

#[test]
fn completion_gate_applies_only_to_user_facing_sessions() {
    assert!(subagent_completion_gate_applies(
        &SessionSource::Cli,
        MultiAgentVersion::V2
    ));
    assert!(subagent_completion_gate_applies(
        &SessionSource::Cli,
        MultiAgentVersion::V1
    ));
    assert!(!subagent_completion_gate_applies(
        &SessionSource::Cli,
        MultiAgentVersion::Disabled
    ));
    assert!(!subagent_completion_gate_applies(
        &SessionSource::Internal(InternalSessionSource::MemoryConsolidation),
        MultiAgentVersion::V2
    ));
}

#[test]
fn running_descendant_labels_only_include_executing_descendants() {
    let current = ThreadId::new();
    let agents = vec![
        // Self, still running this turn: excluded by thread id.
        live_agent(current, Some("/root"), AgentStatus::Running),
        // Running descendant of root: included.
        live_agent(ThreadId::new(), Some("/root/worker"), AgentStatus::Running),
        // Pending-init grandchild: included.
        live_agent(
            ThreadId::new(),
            Some("/root/worker/leaf"),
            AgentStatus::PendingInit,
        ),
        // Completed descendant: final, excluded.
        live_agent(
            ThreadId::new(),
            Some("/root/done"),
            AgentStatus::Completed(None),
        ),
        // Interrupted descendant is idle awaiting input, not executing.
        live_agent(
            ThreadId::new(),
            Some("/root/idle"),
            AgentStatus::Interrupted,
        ),
    ];

    let labels = running_descendant_labels(&agents, current, None);
    assert_eq!(labels.len(), 2, "{labels:?}");
    assert!(labels[0].starts_with("/root/worker ("), "{labels:?}");
    assert!(labels[1].starts_with("/root/worker/leaf ("), "{labels:?}");

    // From a sub-agent's perspective, siblings are not descendants.
    let worker_path = AgentPath::try_from("/root/worker").expect("agent path");
    let labels = running_descendant_labels(&agents, ThreadId::new(), Some(&worker_path));
    assert_eq!(labels.len(), 1, "{labels:?}");
    assert!(labels[0].starts_with("/root/worker/leaf ("), "{labels:?}");
}

#[test]
fn completion_gate_only_applies_with_final_assistant_message() {
    assert!(has_final_assistant_message(Some("done")));
    assert!(!has_final_assistant_message(Some("   ")));
    assert!(!has_final_assistant_message(Some("")));
    assert!(!has_final_assistant_message(None));
}

#[test]
fn completion_gate_message_names_running_agents_and_wait_action() {
    let message = subagent_completion_gate_message(&["/root/worker (Running)".to_string()], true);
    assert!(
        message.contains("still running: /root/worker (Running)"),
        "{message}"
    );
    assert!(message.contains("wait_agent"), "{message}");
    assert!(message.contains("not completion"), "{message}");

    let disabled_message =
        subagent_completion_gate_message(&["/root/worker (Running)".to_string()], false);
    assert!(
        disabled_message.contains("`wait_agent` is disabled"),
        "{disabled_message}"
    );
    assert!(
        disabled_message.contains("list_agents"),
        "{disabled_message}"
    );
}

#[test]
fn realtime_user_verification_notice_excludes_request_payload() {
    let event = EventMsg::ElicitationRequest(codex_protocol::approvals::ElicitationRequestEvent {
        turn_id: None,
        server_name: "private-server-name".to_string(),
        id: codex_protocol::mcp::RequestId::String("private-request-id".to_string()),
        request: codex_protocol::approvals::ElicitationRequest::UserVerification {
            meta: None,
            title: "private-title".to_string(),
            description: "private-description".to_string(),
            challenge: "private-challenge".to_string(),
        },
    });
    assert_eq!(
        realtime_text_for_event(&event),
        Some(RealtimeEventText::Handoff(
            "<user_verification_notice>User verification is required. Please respond in the app.</user_verification_notice>".to_string(),
            None,
        )),
    );
}
