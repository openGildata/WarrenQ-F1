use super::*;
use crate::agent::api::AgentInput;
use crate::agent::api::SpawnRequest;
use crate::agent::child_config::SpawnConfigOptions;
use crate::agent::child_config::SpawnConfigVersion;
use crate::agent::child_config::prepare_agent_spawn_config;
use crate::agent::next_thread_spawn_depth;
use crate::agent::role::DEFAULT_ROLE_NAME;
use crate::agent::types::MessageDeliveryMode;
use crate::agent::types::SpawnAgentForkMode;
use crate::agent::types::SpawnAgentOptions;
use crate::codex_thread::ThreadConfigSnapshot;
use crate::session::multi_agents::resolve_usage_hints;
use crate::tools::handlers::multi_agents::collab_tool_call_status;
use crate::tools::handlers::multi_agents_spec::SpawnAgentToolOptions;
use crate::tools::handlers::multi_agents_spec::create_spawn_agent_tool_v2;
use crate::tools::handlers::multi_agents_v2::message_tool::message_content;
use crate::turn_timing::now_unix_timestamp_ms;
use codex_prompts::ResolvedModelMessages;
use codex_protocol::ThreadId;
use codex_protocol::protocol::MultiAgentVersion;
use codex_tools::ToolSpec;
use std::num::NonZeroUsize;

#[derive(Default)]
pub(crate) struct Handler {
    options: SpawnAgentToolOptions,
    description_override: Option<String>,
}

impl Handler {
    pub(crate) fn new(
        options: SpawnAgentToolOptions,
        description_override: Option<String>,
    ) -> Self {
        Self {
            options,
            description_override,
        }
    }
}

impl ToolExecutor<ToolInvocation> for Handler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("spawn_agent")
    }

    fn spec(&self) -> ToolSpec {
        create_spawn_agent_tool_v2(self.options.clone(), self.description_override.as_deref())
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(async move {
            let analytics = invocation.session.services.analytics_events_client.clone();
            let sender_thread_id = invocation.session.thread_id;
            let turn_id = invocation.step_context.turn.sub_id.clone();
            let call_id = invocation.call_id.clone();
            let started_at_ms = now_unix_timestamp_ms();
            let result = handle_spawn_agent(invocation).await;
            let completed_at_ms = now_unix_timestamp_ms();
            let (status, receiver_thread_ids, agents_states) = match &result {
                Ok((_, thread_id, agent_status, _)) => (
                    collab_tool_call_status(agent_status, Some(*thread_id)),
                    vec![*thread_id],
                    [(*thread_id, agent_status.clone())].into_iter().collect(),
                ),
                Err(_) => (
                    CollabAgentToolCallStatus::Failed,
                    Vec::new(),
                    Default::default(),
                ),
            };
            let agent_snapshot = result.as_ref().ok().map(|(_, _, _, snapshot)| snapshot);

            analytics.track_collab_tool_call(
                turn_id,
                CollabAgentToolCallItem {
                    id: call_id,
                    tool: CollabAgentTool::SpawnAgent,
                    status,
                    sender_thread_id,
                    receiver_thread_ids,
                    receiver_agents: Vec::new(),
                    prompt: None,
                    model: agent_snapshot.map(|snapshot| snapshot.model.clone()),
                    reasoning_effort: agent_snapshot
                        .and_then(|snapshot| snapshot.reasoning_effort.clone()),
                    agents_states,
                },
                started_at_ms,
                completed_at_ms,
            );

            result.map(|(output, _, _, _)| boxed_tool_output(output))
        })
    }
}

async fn handle_spawn_agent(
    invocation: ToolInvocation,
) -> Result<
    (
        SpawnAgentResult,
        ThreadId,
        AgentStatus,
        ThreadConfigSnapshot,
    ),
    FunctionCallError,
> {
    let ToolInvocation {
        session,
        step_context,
        payload,
        call_id,
        source,
        ..
    } = invocation;
    let turn = &step_context.turn;
    // Defense in depth: thread-spawned sub-agents are leaves. The tool plan
    // already withholds spawn_agent from them; reject here too in case a
    // stale or deferred tool list still offers it.
    if next_thread_spawn_depth(&turn.session_source) > 1 {
        return Err(FunctionCallError::RespondToModel(
            "spawn_agent rejected: you are a leaf sub-agent and cannot spawn further sub-agents. Complete the task yourself (aim to finish within about 5 minutes); if you are blocked, report the blocker to your parent in your final answer instead of delegating."
                .to_string(),
        ));
    }
    let arguments = function_arguments(payload)?;
    let args: SpawnAgentArgs = parse_spawn_agent_args(&arguments)?;
    let agent_title = args
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            FunctionCallError::RespondToModel(
                "spawn_agent rejected: missing required `title` (the user-facing subtask name). Retry spawn_agent with `task_name`, a short non-empty `title` such as 获取需求数据, and a mandatory non-empty, self-contained `message`."
                    .to_string(),
            )
        })?;
    let fork_mode = args.fork_mode()?;
    let message = compose_structured_task(
        args.message,
        args.goal.as_deref(),
        args.scope.as_deref(),
        args.deliverables.as_deref(),
        args.acceptance_criteria.as_deref(),
    )?;
    let role_name = args
        .agent_type
        .as_deref()
        .map(str::trim)
        .filter(|role| !role.is_empty());

    let session_source = turn.session_source.clone();
    let child_depth = next_thread_spawn_depth(&session_source);
    let prepared = prepare_agent_spawn_config(
        &session,
        step_context.as_ref(),
        SpawnConfigOptions {
            version: SpawnConfigVersion::V2,
            full_history_fork: matches!(fork_mode, Some(SpawnAgentForkMode::FullHistory)),
            role_name,
            model: args.model.as_deref(),
            reasoning_effort: args.reasoning_effort.clone(),
        },
    )
    .await
    .map_err(FunctionCallError::RespondToModel)?;
    let config = prepared.config;
    let is_full_history_fork = matches!(fork_mode, Some(SpawnAgentForkMode::FullHistory));
    let spawn_source = thread_spawn_source(
        session.thread_id,
        &turn.session_source,
        child_depth,
        prepared.role_name.as_deref(),
        Some(args.task_name.clone()),
        Some(agent_title.clone()),
    )?;
    let new_agent_path = spawn_source.get_agent_path().ok_or_else(|| {
        FunctionCallError::RespondToModel(
            "spawned agent is missing a canonical task name".to_string(),
        )
    })?;
    let multi_agent_v2_usage_hints =
        if is_full_history_fork && turn.multi_agent_version == MultiAgentVersion::V2 {
            let child_model_info = match config.model.as_deref() {
                Some(model) if model != turn.model_info().slug => Some(
                    session
                        .services
                        .models_manager
                        .get_model_info(model, &config.to_models_manager_config())
                        .await,
                ),
                _ => None,
            };
            let child_multi_agent_messages = ResolvedModelMessages::from_model(
                child_model_info.as_ref().unwrap_or(turn.model_info()),
            )
            .multi_agent();
            Some(resolve_usage_hints(
                &config.multi_agent_v2,
                child_multi_agent_messages,
                !config.update_plan_enabled && config.model_catalog.is_none(),
            ))
        } else {
            None
        };
    let (spawned_agent, agent_snapshot) = session
        .services
        .agent_control
        .spawn(SpawnRequest {
            caller: session.thread_id,
            config,
            input: AgentInput::Message {
                message: agent_message_from_tool(message, &source, turn),
                mode: MessageDeliveryMode::TriggerTurn,
            },
            source: spawn_source,
            options: SpawnAgentOptions {
                fork_parent_spawn_call_id: fork_mode.as_ref().map(|_| call_id.clone()),
                fork_mode: fork_mode.clone(),
                parent_thread_id: Some(session.thread_id),
                parent_turn_id: Some(turn.sub_id.clone()),
                root_turn_id: turn.turn_metadata_state.root_turn_id(),
                turn_trigger: turn.turn_metadata_state.current_turn_trigger(),
                environments: Some(step_context.environments.clone()),
                disabled_plugin_ids: Some(turn.disabled_plugin_ids.clone()),
                multi_agent_v2_usage_hints,
                cyber_access_program: turn.cyber_access_program,
                agent_title: Some(agent_title.clone()),
            },
        })
        .await
        .map_err(|err| {
            record_collab_spawn_failure(
                &turn.session_telemetry,
                turn.config.apps_mcp_product_sku.as_deref(),
                &err,
                &call_id,
                &turn.sub_id,
                fork_mode.as_ref(),
                MultiAgentVersion::V2,
            );
            collab_spawn_error(err)
        })?;
    let new_thread_id = spawned_agent.thread_id;
    let agent_status = spawned_agent.status;
    let nickname = agent_snapshot
        .session_source
        .get_nickname()
        .or(spawned_agent.metadata.agent_nickname);
    emit_sub_agent_activity(
        &session,
        turn,
        SubAgentActivityItem {
            model: Some(agent_snapshot.model.clone()),
            reasoning_effort: agent_snapshot.reasoning_effort.clone(),
            id: call_id,
            agent_thread_id: new_thread_id,
            agent_path: new_agent_path.clone(),
            agent_title: spawned_agent.metadata.agent_title.clone(),
            kind: SubAgentActivityKind::Started,
        },
    )
    .await;
    let role_tag = role_name.unwrap_or(DEFAULT_ROLE_NAME);
    turn.session_telemetry.counter(
        "codex.multi_agent.spawn",
        /*inc*/ 1,
        &[("role", role_tag), ("version", "v2")],
    );
    let task_name = String::from(new_agent_path);

    let hide_agent_metadata = turn.config.multi_agent_v2.hide_spawn_agent_metadata;
    let output = if hide_agent_metadata {
        SpawnAgentResult::HiddenMetadata { task_name }
    } else {
        SpawnAgentResult::WithNickname {
            task_name,
            nickname,
        }
    };
    Ok((output, new_thread_id, agent_status, agent_snapshot))
}

impl CoreToolRuntime for Handler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SpawnAgentArgs {
    message: Option<String>,
    task_name: String,
    title: Option<String>,
    goal: Option<String>,
    scope: Option<String>,
    deliverables: Option<String>,
    acceptance_criteria: Option<String>,
    agent_type: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<ReasoningEffort>,
    fork_turns: Option<String>,
    fork_context: Option<bool>,
}

/// Parse spawn arguments with errors that tell the model how to retry.
///
/// The tool schema marks `message` required, but non-strict gateways/models
/// often omit it; a bare serde "missing field" error reads as opaque and the
/// model tends to continue without delegating. Name the missing piece and
/// the exact retry shape instead. `message` itself is mandatory: the four
/// structured fields may supplement it, but they never replace it.
const MAX_AGENT_TITLE_CHARS: usize = 80;

fn parse_spawn_agent_args(arguments: &str) -> Result<SpawnAgentArgs, FunctionCallError> {
    let retry_hint = "Retry spawn_agent with `task_name`, a short non-empty user-facing `title` (for example: 获取需求数据; no `/` or newlines, at most 80 characters), and a mandatory non-empty, self-contained `message` stating goal, scope/files, deliverables, and acceptance criteria. Structured fields (goal, scope, deliverables, acceptance_criteria) may supplement `message`, but cannot replace it.";
    let value: JsonValue = serde_json::from_str(arguments).map_err(|err| {
        FunctionCallError::RespondToModel(format!(
            "spawn_agent rejected: invalid arguments ({err}). {retry_hint}"
        ))
    })?;
    let Some(object) = value.as_object() else {
        return Err(FunctionCallError::RespondToModel(format!(
            "spawn_agent rejected: arguments must be a JSON object. {retry_hint}"
        )));
    };
    match object.get("task_name") {
        Some(task_name)
            if task_name
                .as_str()
                .is_some_and(|text| !text.trim().is_empty()) => {}
        Some(_) => {
            return Err(FunctionCallError::RespondToModel(format!(
                "spawn_agent rejected: `task_name` must be a non-empty string. {retry_hint}"
            )));
        }
        None => {
            return Err(FunctionCallError::RespondToModel(format!(
                "spawn_agent rejected: missing required `task_name`. {retry_hint}"
            )));
        }
    }
    match object.get("message") {
        Some(message) if message.as_str().is_some_and(|text| !text.trim().is_empty()) => {}
        Some(_) => {
            return Err(FunctionCallError::RespondToModel(format!(
                "spawn_agent rejected: `message` must be a non-empty string; structured fields cannot replace it. {retry_hint}"
            )));
        }
        None => {
            return Err(FunctionCallError::RespondToModel(format!(
                "spawn_agent rejected: missing required `message` (the sub-agent task); structured fields cannot replace it. {retry_hint}"
            )));
        }
    }
    match object.get("title") {
        Some(title) => {
            let Some(title) = title
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            else {
                return Err(FunctionCallError::RespondToModel(format!(
                    "spawn_agent rejected: `title` must be a non-empty string. {retry_hint}"
                )));
            };
            if title.contains('/') || title.contains('\n') || title.contains('\r') {
                return Err(FunctionCallError::RespondToModel(format!(
                    "spawn_agent rejected: `title` must be one short phrase without `/` or newlines. {retry_hint}"
                )));
            }
            if title.chars().count() > MAX_AGENT_TITLE_CHARS {
                return Err(FunctionCallError::RespondToModel(format!(
                    "spawn_agent rejected: `title` must be at most {MAX_AGENT_TITLE_CHARS} characters. {retry_hint}"
                )));
            }
        }
        None => {
            return Err(FunctionCallError::RespondToModel(format!(
                "spawn_agent rejected: missing required `title` (the user-facing subtask name). {retry_hint}"
            )));
        }
    }
    serde_json::from_value(value).map_err(|err| {
        FunctionCallError::RespondToModel(format!("spawn_agent rejected: {err}. {retry_hint}"))
    })
}

/// Validate the structured task fields and compose the task text for the child.
///
/// If any structured field is present, all four must be present and non-empty;
/// they are prepended to the mandatory `message` as labeled sections.
/// Without structured fields the caller's `message` is used as-is after the
/// shared non-empty check.
fn compose_structured_task(
    message: Option<String>,
    goal: Option<&str>,
    scope: Option<&str>,
    deliverables: Option<&str>,
    acceptance_criteria: Option<&str>,
) -> Result<String, FunctionCallError> {
    let fields = [
        ("goal", "Goal", goal),
        ("scope", "Scope", scope),
        ("deliverables", "Deliverables", deliverables),
        (
            "acceptance_criteria",
            "Acceptance criteria",
            acceptance_criteria,
        ),
    ];
    let any_present = fields.iter().any(|(_, _, value)| value.is_some());
    if any_present {
        let mut missing = Vec::new();
        let mut sections = Vec::new();
        for (field, label, value) in fields {
            match value {
                Some(text) if !text.trim().is_empty() => {
                    sections.push(format!("{label}: {}", text.trim()));
                }
                Some(_) => {
                    return Err(FunctionCallError::RespondToModel(format!(
                        "spawn_agent rejected: structured field `{field}` must not be empty when provided. Retry with a non-empty value or omit all structured fields and use `message`."
                    )));
                }
                None => missing.push(field),
            }
        }
        if !missing.is_empty() {
            return Err(FunctionCallError::RespondToModel(format!(
                "spawn_agent rejected: structured task fields must be supplied together; missing: {}. Retry with goal, scope, deliverables, and acceptance_criteria all filled, or omit them and use a self-contained `message`.",
                missing.join(", ")
            )));
        }
        let header = sections.join("\n");
        let message = match message {
            Some(message) if !message.trim().is_empty() => message_content(message)?,
            _ => {
                return Err(FunctionCallError::RespondToModel(
                    "spawn_agent rejected: missing required `message` (the sub-agent task); structured fields cannot replace it. Retry spawn_agent with `task_name` and a mandatory non-empty, self-contained `message` stating goal, scope/files, deliverables, and acceptance criteria."
                        .to_string(),
                ));
            }
        };
        return Ok(format!("{header}\n\n{message}"));
    }
    match message {
        Some(message) => message_content(message),
        None => Err(FunctionCallError::RespondToModel(
            "spawn_agent rejected: missing required `message` (the sub-agent task). Retry spawn_agent with `task_name` and a mandatory non-empty, self-contained `message` stating goal, scope/files, deliverables, and acceptance criteria."
                .to_string(),
        )),
    }
}

impl SpawnAgentArgs {
    fn fork_mode(&self) -> Result<Option<SpawnAgentForkMode>, FunctionCallError> {
        if self.fork_context.is_some() {
            return Err(FunctionCallError::RespondToModel(
                "fork_context is not supported in MultiAgentV2; use fork_turns instead".to_string(),
            ));
        }

        let fork_turns = self
            .fork_turns
            .as_deref()
            .map(str::trim)
            .filter(|fork_turns| !fork_turns.is_empty())
            .unwrap_or("all");

        if fork_turns.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        // Accept legacy turn counts without limiting the inherited history.
        if fork_turns.eq_ignore_ascii_case("all") || fork_turns.parse::<NonZeroUsize>().is_ok() {
            return Ok(Some(SpawnAgentForkMode::FullHistory));
        }

        Err(FunctionCallError::RespondToModel(
            "fork_turns must be `none` or `all`".to_string(),
        ))
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum SpawnAgentResult {
    WithNickname {
        task_name: String,
        nickname: Option<String>,
    },
    HiddenMetadata {
        task_name: String,
    },
}

impl ToolOutput for SpawnAgentResult {
    fn log_output(&self) -> String {
        tool_output_json_text(self, "spawn_agent")
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn to_response_item(&self, call_id: &str, payload: &ToolPayload) -> ResponseInputItem {
        tool_output_response_item(call_id, payload, self, Some(true), "spawn_agent")
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> JsonValue {
        tool_output_code_mode_result(self, "spawn_agent")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn respond_to_model_text(err: FunctionCallError) -> String {
        match err {
            FunctionCallError::RespondToModel(text) => text,
            other => panic!("expected respond-to-model error, got {other:?}"),
        }
    }

    #[test]
    fn parse_spawn_args_missing_message_gives_retryable_error() {
        let err = parse_spawn_agent_args(r#"{"task_name":"worker"}"#)
            .expect_err("missing message should be rejected");
        let text = respond_to_model_text(err);
        assert!(text.contains("missing required `message`"), "{text}");
        assert!(text.contains("Retry spawn_agent"), "{text}");
    }

    #[test]
    fn parse_spawn_args_missing_task_name_gives_retryable_error() {
        let err = parse_spawn_agent_args(r#"{"message":"do the work"}"#)
            .expect_err("missing task_name should be rejected");
        let text = respond_to_model_text(err);
        assert!(text.contains("missing required `task_name`"), "{text}");
    }

    #[test]
    fn parse_spawn_args_rejects_structured_only_task() {
        let err = parse_spawn_agent_args(
            r#"{"task_name":"worker","goal":"g","scope":"s","deliverables":"d","acceptance_criteria":"a"}"#,
        )
        .expect_err("structured fields must not replace the mandatory message");
        let text = respond_to_model_text(err);
        assert!(text.contains("missing required `message`"), "{text}");
        assert!(text.contains("cannot replace it"), "{text}");
    }

    #[test]
    fn parse_spawn_args_rejects_blank_message_with_structured_fields() {
        let err = parse_spawn_agent_args(
            r#"{"task_name":"worker","message":"  ","goal":"g","scope":"s","deliverables":"d","acceptance_criteria":"a"}"#,
        )
        .expect_err("blank message should be rejected even with structured fields");
        let text = respond_to_model_text(err);
        assert!(
            text.contains("`message` must be a non-empty string"),
            "{text}"
        );
    }

    #[test]
    fn parse_spawn_args_accepts_message_with_structured_fields() {
        let args = parse_spawn_agent_args(
            r#"{"task_name":"worker","title":"获取需求数据","message":"do the work","goal":"g","scope":"s","deliverables":"d","acceptance_criteria":"a"}"#,
        )
        .expect("message plus structured fields should parse");
        assert_eq!(args.message.as_deref(), Some("do the work"));
        assert_eq!(args.title.as_deref(), Some("获取需求数据"));
        assert_eq!(args.goal.as_deref(), Some("g"));
    }

    #[test]
    fn parse_spawn_args_missing_title_gives_retryable_error() {
        let err = parse_spawn_agent_args(r#"{"task_name":"worker","message":"do the work"}"#)
            .expect_err("missing title should be rejected");
        let text = respond_to_model_text(err);
        assert!(text.contains("missing required `title`"), "{text}");
        assert!(text.contains("Retry spawn_agent"), "{text}");
    }

    #[test]
    fn parse_spawn_args_rejects_blank_title() {
        let err = parse_spawn_agent_args(
            r#"{"task_name":"worker","title":"  ","message":"do the work"}"#,
        )
        .expect_err("blank title should be rejected");
        let text = respond_to_model_text(err);
        assert!(
            text.contains("`title` must be a non-empty string"),
            "{text}"
        );
    }

    #[test]
    fn parse_spawn_args_rejects_title_with_slash_or_newline() {
        for title in [r#""title":"a/b""#, r#""title":"a\nb""#] {
            let payload = format!(r#"{{"task_name":"worker",{title},"message":"do the work"}}"#);
            let err = parse_spawn_agent_args(&payload)
                .expect_err("title with slash or newline should be rejected");
            let text = respond_to_model_text(err);
            assert!(
                text.contains("without `/` or newlines"),
                "{text} for {payload}"
            );
        }
    }

    #[test]
    fn parse_spawn_args_rejects_overlong_title() {
        let long_title = "数".repeat(MAX_AGENT_TITLE_CHARS + 1);
        let payload =
            format!(r#"{{"task_name":"worker","title":"{long_title}","message":"do the work"}}"#);
        let err = parse_spawn_agent_args(&payload).expect_err("overlong title should be rejected");
        let text = respond_to_model_text(err);
        assert!(text.contains("at most 80 characters"), "{text}");
    }

    #[test]
    fn compose_structured_task_requires_all_four_fields() {
        let err = compose_structured_task(
            Some("extra context".to_string()),
            Some("g"),
            None,
            Some("d"),
            None,
        )
        .expect_err("partial structured fields should be rejected");
        let text = respond_to_model_text(err);
        assert!(text.contains("scope"), "{text}");
        assert!(text.contains("acceptance_criteria"), "{text}");
    }

    #[test]
    fn compose_structured_task_requires_message() {
        let err = compose_structured_task(None, Some("g"), Some("s"), Some("d"), Some("a"))
            .expect_err("structured fields alone should not compose a task");
        let text = respond_to_model_text(err);
        assert!(text.contains("missing required `message`"), "{text}");
    }

    #[test]
    fn compose_structured_task_prepends_labeled_sections() {
        let composed = compose_structured_task(
            Some("extra context".to_string()),
            Some("g"),
            Some("s"),
            Some("d"),
            Some("a"),
        )
        .expect("full structured fields should compose");
        assert_eq!(
            composed,
            "Goal: g\nScope: s\nDeliverables: d\nAcceptance criteria: a\n\nextra context"
        );
    }

    #[test]
    fn compose_structured_task_rejects_blank_field() {
        let err = compose_structured_task(None, Some("g"), Some("  "), Some("d"), Some("a"))
            .expect_err("blank structured field should be rejected");
        let text = respond_to_model_text(err);
        assert!(text.contains("`scope` must not be empty"), "{text}");
    }

    #[test]
    fn compose_plain_message_passes_through() {
        let composed =
            compose_structured_task(Some("do the work".to_string()), None, None, None, None)
                .expect("plain message should pass through");
        assert_eq!(composed, "do the work");
    }
}
