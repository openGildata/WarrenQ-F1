use super::*;
use crate::agent::control::StatusSubscription;
use crate::agent::status::is_final;
use crate::agent::types::LiveAgent;
use crate::session::InputQueueActivity;
use crate::tools::handlers::multi_agents_spec::WaitAgentTimeoutOptions;
use crate::tools::handlers::multi_agents_spec::create_wait_agent_tool_v2;
use codex_protocol::ThreadId;
use codex_protocol::protocol::AgentStatus;
use codex_protocol::protocol::CollabAgentRef;
use codex_tools::ToolSpec;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_output_truncation::truncate_text;
use futures::FutureExt;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use std::collections::HashMap;
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio::time::Instant;
use tokio::time::sleep_until;

/// Cap on error text echoed into a finished entry, mirroring the completion
/// notification budget in `session_prefix`.
const WAIT_ERROR_MAX_TOKENS: usize = 900;

#[derive(Default)]
pub(crate) struct Handler {
    options: WaitAgentTimeoutOptions,
}

impl Handler {
    pub(crate) fn new(options: WaitAgentTimeoutOptions) -> Self {
        Self { options }
    }
}

impl ToolExecutor<ToolInvocation> for Handler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain("wait_agent")
    }

    fn spec(&self) -> ToolSpec {
        create_wait_agent_tool_v2(self.options)
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(self.handle_call(invocation))
    }
}

impl Handler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let ToolInvocation {
            session,
            turn,
            payload,
            call_id,
            ..
        } = invocation;
        let arguments = function_arguments(payload)?;
        reject_leaf_management_call(&turn, "wait_agent")?;
        let args: WaitArgs = parse_arguments(&arguments)?;
        let min_timeout_ms = turn.config.multi_agent_v2.min_wait_timeout_ms;
        let max_timeout_ms = turn.config.multi_agent_v2.max_wait_timeout_ms;
        let default_timeout_ms = turn.config.multi_agent_v2.default_wait_timeout_ms;
        let requested_timeout_ms = args.timeout_ms;
        let timeout_ms = match requested_timeout_ms {
            Some(ms) if ms > max_timeout_ms => {
                return Err(FunctionCallError::RespondToModel(format!(
                    "timeout_ms must be at most {max_timeout_ms}"
                )));
            }
            Some(ms) => ms.max(min_timeout_ms),
            None => default_timeout_ms,
        };

        // Subscribe to turn activity before taking the baseline snapshot so a
        // steered input arriving during setup is not missed.
        let turn_state = session
            .input_queue
            .turn_state_for_sub_id(&session.active_turn, &turn.sub_id)
            .await;
        let (mut activity_rx, pending_activity) = session
            .input_queue
            .subscribe_activity(turn_state.as_deref())
            .await;

        // Baseline snapshot of the tree (excluding the caller). Agents already
        // final or interrupted here were reported by an earlier wait round, so
        // they must not re-trigger this one; only PendingInit/Running agents
        // are subscribed for a resting status.
        let baseline_agents = list_tree_agents(&session, &turn).await.unwrap_or_default();
        let mut baseline_final_ids = HashSet::new();
        let mut baseline_interrupted_ids = HashSet::new();
        let mut baseline_name_by_id = HashMap::new();
        let mut baseline_status_by_id = HashMap::new();
        let mut baseline_refs_by_id = HashMap::new();
        let mut candidate_ids = Vec::new();
        let mut baseline_refs = Vec::new();
        for agent in &baseline_agents {
            if agent.thread_id == session.thread_id {
                continue;
            }
            baseline_name_by_id.insert(agent.thread_id, agent_name(agent));
            baseline_status_by_id.insert(agent.thread_id, agent.status.clone());
            let agent_ref = collab_agent_ref(agent);
            baseline_refs_by_id.insert(agent.thread_id, agent_ref.clone());
            baseline_refs.push(agent_ref);
            match &agent.status {
                status if is_final(status) => {
                    baseline_final_ids.insert(agent.thread_id);
                }
                AgentStatus::Interrupted => {
                    baseline_interrupted_ids.insert(agent.thread_id);
                }
                AgentStatus::PendingInit | AgentStatus::Running => {
                    candidate_ids.push(agent.thread_id);
                }
                AgentStatus::Completed(_)
                | AgentStatus::Errored(_)
                | AgentStatus::Shutdown
                | AgentStatus::NotFound => {}
            }
        }
        let baseline_has_agents = !baseline_refs.is_empty();

        session
            .emit_turn_item_started(
                &turn,
                &TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
                    id: call_id.clone(),
                    tool: CollabAgentTool::Wait,
                    status: CollabAgentToolCallStatus::InProgress,
                    sender_thread_id: session.thread_id,
                    receiver_thread_ids: baseline_refs
                        .iter()
                        .map(|agent_ref| agent_ref.thread_id)
                        .collect(),
                    receiver_agents: baseline_refs.clone(),
                    prompt: None,
                    model: None,
                    reasoning_effort: None,
                    agents_states: Default::default(),
                }),
            )
            .await;

        let local_agent_control = session
            .services
            .local_agent_runtime
            .control(session.session_id());
        let mut triggered: Vec<(ThreadId, AgentStatus)> = Vec::new();
        let mut futures: FuturesUnordered<RestingFuture> = FuturesUnordered::new();
        for agent_id in &candidate_ids {
            match local_agent_control.subscribe_status(*agent_id).await {
                Ok(mut updates) => match updates.next().await {
                    Some(Ok(snapshot)) => {
                        let status = snapshot.status().cloned().unwrap_or(AgentStatus::NotFound);
                        if is_resting(&status) {
                            triggered.push((*agent_id, status));
                        } else {
                            futures.push(Box::pin(wait_for_resting_status(*agent_id, updates)));
                        }
                    }
                    Some(Err(_)) | None => {
                        let latest = local_agent_control.get_status(*agent_id).await;
                        if is_resting(&latest) {
                            triggered.push((*agent_id, latest));
                        }
                    }
                },
                Err(_) => {
                    let latest = local_agent_control.get_status(*agent_id).await;
                    if is_resting(&latest) {
                        triggered.push((*agent_id, latest));
                    }
                }
            }
        }
        let has_futures = !futures.is_empty();

        let wait_started = Instant::now();
        let deadline = wait_started + Duration::from_millis(timeout_ms as u64);
        let outcome = if matches!(pending_activity, Some(InputQueueActivity::Steer)) {
            WaitOutcome::Steered
        } else if !triggered.is_empty() {
            WaitOutcome::Finished
        } else if candidate_ids.is_empty() && baseline_has_agents {
            // Everything in the tree is already resting; do not burn the full
            // timeout waiting for a change nobody can make.
            WaitOutcome::Idle
        } else if has_futures {
            wait_with_status_futures(&mut activity_rx, &mut futures, deadline, &mut triggered).await
        } else if matches!(pending_activity, Some(InputQueueActivity::Mailbox))
            && candidate_ids.is_empty()
        {
            WaitOutcome::MailboxWake
        } else {
            // No subscribable agents (empty tree, listing failure, or every
            // subscription failed): fall back to turn activity, where mailbox
            // progress is the only wake signal available.
            wait_for_activity(&mut activity_rx, deadline).await
        };

        if outcome == WaitOutcome::Finished {
            // Collect any other agents that reached a resting status at the
            // same moment so one wait round reports them together.
            loop {
                match futures.next().now_or_never() {
                    Some(Some(Some(pair))) => triggered.push(pair),
                    Some(Some(None)) => continue,
                    _ => break,
                }
            }
        }

        let classified = match list_tree_agents(&session, &turn).await {
            Some(agents) if !agents.is_empty() || baseline_has_agents => classify_agents(
                &agents,
                session.thread_id,
                &baseline_final_ids,
                &baseline_interrupted_ids,
            ),
            _ => classify_from_triggered(
                &triggered,
                &candidate_ids,
                &baseline_name_by_id,
                &baseline_status_by_id,
                &baseline_refs_by_id,
            ),
        };

        // A completed wait may wake for a resting sub-agent, user input, its
        // timeout, or (only when no status subscriptions exist) mailbox mail.
        // Dropped waits do not have an observed outcome and are not included.
        turn.session_telemetry.record_duration(
            "codex.multi_agent.wait.duration_ms",
            wait_started.elapsed(),
            &[(
                "outcome",
                match outcome {
                    WaitOutcome::Finished => "finished",
                    WaitOutcome::Steered => "steered",
                    WaitOutcome::TimedOut => "timed_out",
                    WaitOutcome::Idle => "idle",
                    WaitOutcome::MailboxWake => "mailbox",
                },
            )],
        );

        let mut agents_states = HashMap::new();
        let mut receiver_agents = Vec::with_capacity(classified.finished_refs.len());
        for (thread_id, status, agent_ref) in &classified.finished_refs {
            agents_states.insert(*thread_id, status.clone());
            receiver_agents.push(agent_ref.clone());
        }
        let tool_call_status =
            if classified.finished_refs.iter().any(|(_, status, _)| {
                matches!(status, AgentStatus::Errored(_) | AgentStatus::NotFound)
            }) {
                CollabAgentToolCallStatus::Failed
            } else {
                CollabAgentToolCallStatus::Completed
            };

        let result =
            WaitAgentResult::from_classified(outcome, classified, requested_timeout_ms, timeout_ms);

        session
            .emit_turn_item_completed(
                &turn,
                TurnItem::CollabAgentToolCall(CollabAgentToolCallItem {
                    id: call_id,
                    tool: CollabAgentTool::Wait,
                    status: tool_call_status,
                    sender_thread_id: session.thread_id,
                    receiver_thread_ids: agents_states.keys().copied().collect(),
                    receiver_agents,
                    prompt: None,
                    model: None,
                    reasoning_effort: None,
                    agents_states,
                }),
            )
            .await;

        Ok(boxed_tool_output(result))
    }
}

impl CoreToolRuntime for Handler {
    fn matches_kind(&self, payload: &ToolPayload) -> bool {
        matches!(payload, ToolPayload::Function { .. })
    }
}

/// Snapshot the caller's agent tree. Listing failures degrade to `None`
/// (treated as an empty tree) so bookkeeping errors can never wedge a wait:
/// the activity fallback still wakes on mail, steer, or timeout.
async fn list_tree_agents(
    session: &crate::session::session::Session,
    turn: &crate::session::turn_context::TurnContext,
) -> Option<Vec<LiveAgent>> {
    session
        .services
        .agent_control
        .list(
            session.thread_id,
            turn.parent_thread_id,
            &turn.session_source,
            None,
        )
        .await
        .ok()
}

fn agent_name(agent: &LiveAgent) -> String {
    agent
        .metadata
        .agent_path
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_else(|| agent.thread_id.to_string())
}

fn collab_agent_ref(agent: &LiveAgent) -> CollabAgentRef {
    CollabAgentRef {
        thread_id: agent.thread_id,
        agent_nickname: agent.metadata.agent_nickname.clone(),
        agent_role: agent.metadata.agent_role.clone(),
    }
}

/// A status that ends this wait round: terminal, or Interrupted (a resting
/// state that needs a parent decision, e.g. a Guardian interruption).
fn is_resting(status: &AgentStatus) -> bool {
    is_final(status) || matches!(status, AgentStatus::Interrupted)
}

fn status_label(status: &AgentStatus) -> &'static str {
    match status {
        AgentStatus::PendingInit => "pending_init",
        AgentStatus::Running => "running",
        AgentStatus::Interrupted => "interrupted",
        AgentStatus::Completed(_) => "completed",
        AgentStatus::Errored(_) => "errored",
        AgentStatus::Shutdown => "shutdown",
        AgentStatus::NotFound => "not_found",
    }
}

async fn wait_for_resting_status(
    thread_id: ThreadId,
    mut updates: StatusSubscription,
) -> Option<(ThreadId, AgentStatus)> {
    while let Some(snapshot) = updates.next().await {
        let Ok(snapshot) = snapshot else {
            return None;
        };
        let status = snapshot.status().cloned().unwrap_or(AgentStatus::NotFound);
        if is_resting(&status) {
            return Some((thread_id, status));
        }
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitOutcome {
    Finished,
    Steered,
    TimedOut,
    Idle,
    MailboxWake,
}

type RestingFuture = Pin<Box<dyn Future<Output = Option<(ThreadId, AgentStatus)>> + Send>>;

async fn wait_with_status_futures(
    activity_rx: &mut tokio::sync::watch::Receiver<InputQueueActivity>,
    futures: &mut FuturesUnordered<RestingFuture>,
    deadline: Instant,
    triggered: &mut Vec<(ThreadId, AgentStatus)>,
) -> WaitOutcome {
    loop {
        tokio::select! {
            _ = sleep_until(deadline) => return WaitOutcome::TimedOut,
            activity = activity_rx.changed() => match activity {
                Ok(()) if matches!(
                    *activity_rx.borrow_and_update(),
                    InputQueueActivity::Steer
                ) => return WaitOutcome::Steered,
                // Mailbox progress alone does not end the wait while status
                // subscriptions are live; only a resting status does. The
                // delivered message is sampled in the next model round.
                Ok(()) => continue,
                Err(_) => return WaitOutcome::TimedOut,
            },
            result = futures.next() => match result {
                Some(Some(pair)) => {
                    triggered.push(pair);
                    return WaitOutcome::Finished;
                }
                Some(None) => {
                    if futures.is_empty() {
                        return WaitOutcome::TimedOut;
                    }
                }
                None => return WaitOutcome::TimedOut,
            },
        }
    }
}

async fn wait_for_activity(
    activity_rx: &mut tokio::sync::watch::Receiver<InputQueueActivity>,
    deadline: Instant,
) -> WaitOutcome {
    tokio::select! {
        _ = sleep_until(deadline) => WaitOutcome::TimedOut,
        activity = activity_rx.changed() => match activity {
            Ok(()) => match *activity_rx.borrow_and_update() {
                InputQueueActivity::Steer => WaitOutcome::Steered,
                InputQueueActivity::Mailbox => WaitOutcome::MailboxWake,
            },
            Err(_) => WaitOutcome::TimedOut,
        },
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitArgs {
    timeout_ms: Option<i64>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct FinishedAgent {
    pub(crate) agent_name: String,
    pub(crate) status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct RunningAgent {
    pub(crate) agent_name: String,
    pub(crate) status: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct WaitAgentResult {
    pub(crate) message: String,
    pub(crate) timed_out: bool,
    pub(crate) finished: Vec<FinishedAgent>,
    pub(crate) interrupted: Vec<RunningAgent>,
    pub(crate) still_running: Vec<RunningAgent>,
}

struct ClassifiedAgents {
    finished: Vec<FinishedAgent>,
    interrupted: Vec<RunningAgent>,
    still_running: Vec<RunningAgent>,
    finished_refs: Vec<(ThreadId, AgentStatus, CollabAgentRef)>,
}

impl WaitAgentResult {
    fn from_classified(
        outcome: WaitOutcome,
        classified: ClassifiedAgents,
        requested_timeout_ms: Option<i64>,
        timeout_ms: i64,
    ) -> Self {
        let format_entries = |entries: &[String]| entries.join(", ");
        let finished_labels: Vec<String> = classified
            .finished
            .iter()
            .map(|agent| format!("{} ({})", agent.agent_name, agent.status))
            .collect();
        let interrupted_labels: Vec<String> = classified
            .interrupted
            .iter()
            .map(|agent| format!("{} ({})", agent.agent_name, agent.status))
            .collect();
        let still_running_labels: Vec<String> = classified
            .still_running
            .iter()
            .map(|agent| format!("{} ({})", agent.agent_name, agent.status))
            .collect();

        let mut parts: Vec<String> = Vec::new();
        match outcome {
            WaitOutcome::Finished => {
                if !finished_labels.is_empty() {
                    parts.push(format!("Finished: {}", format_entries(&finished_labels)));
                }
                if !interrupted_labels.is_empty() {
                    parts.push(format!(
                        "Interrupted: {}",
                        format_entries(&interrupted_labels)
                    ));
                }
                if parts.is_empty() {
                    parts.push("Wait completed".to_string());
                }
            }
            WaitOutcome::Steered => {
                parts.push("Wait interrupted by new input".to_string());
                if !finished_labels.is_empty() {
                    parts.push(format!(
                        "Finished during wait: {}",
                        format_entries(&finished_labels)
                    ));
                }
                if !interrupted_labels.is_empty() {
                    parts.push(format!(
                        "Interrupted during wait: {}",
                        format_entries(&interrupted_labels)
                    ));
                }
            }
            WaitOutcome::TimedOut => {
                parts.push(format!("Wait timed out after {timeout_ms}ms"));
                if !finished_labels.is_empty() {
                    parts.push(format!(
                        "Finished during wait: {}",
                        format_entries(&finished_labels)
                    ));
                }
                if !interrupted_labels.is_empty() {
                    parts.push(format!(
                        "Interrupted during wait: {}",
                        format_entries(&interrupted_labels)
                    ));
                }
            }
            WaitOutcome::Idle => {
                parts.push("No sub-agents are currently running".to_string());
                if !interrupted_labels.is_empty() {
                    parts.push(format!(
                        "Interrupted: {}",
                        format_entries(&interrupted_labels)
                    ));
                }
            }
            WaitOutcome::MailboxWake => {
                parts.push("Wait completed".to_string());
                if !finished_labels.is_empty() {
                    parts.push(format!("Finished: {}", format_entries(&finished_labels)));
                }
                if !interrupted_labels.is_empty() {
                    parts.push(format!(
                        "Interrupted: {}",
                        format_entries(&interrupted_labels)
                    ));
                }
            }
        }
        if !still_running_labels.is_empty() {
            parts.push(format!(
                "Still running: {}",
                format_entries(&still_running_labels)
            ));
            parts.push(
                "Call wait_agent again to keep waiting for the still-running sub-agents"
                    .to_string(),
            );
        } else if !interrupted_labels.is_empty() {
            parts.push(
                "Give the interrupted sub-agents a follow-up task or call wait_agent again"
                    .to_string(),
            );
        } else if !finished_labels.is_empty() {
            parts.push("No sub-agents are still running".to_string());
        }
        let mut message = format!("{}.", parts.join(". "));
        if let Some(requested) = requested_timeout_ms
            && requested < timeout_ms
        {
            message.push_str(&format!(
                "\n\nRequested timeout of {requested}ms was clamped to the minimum of {timeout_ms}ms."
            ));
        }
        Self {
            message,
            timed_out: outcome == WaitOutcome::TimedOut,
            finished: classified.finished,
            interrupted: classified.interrupted,
            still_running: classified.still_running,
        }
    }
}

fn classify_agents(
    agents: &[LiveAgent],
    caller_thread_id: ThreadId,
    baseline_final_ids: &HashSet<ThreadId>,
    baseline_interrupted_ids: &HashSet<ThreadId>,
) -> ClassifiedAgents {
    let mut classified = ClassifiedAgents {
        finished: Vec::new(),
        interrupted: Vec::new(),
        still_running: Vec::new(),
        finished_refs: Vec::new(),
    };
    for agent in agents {
        if agent.thread_id == caller_thread_id {
            continue;
        }
        if is_final(&agent.status) {
            if baseline_final_ids.contains(&agent.thread_id) {
                continue;
            }
            classified.finished_refs.push((
                agent.thread_id,
                agent.status.clone(),
                collab_agent_ref(agent),
            ));
            classified.finished.push(FinishedAgent {
                agent_name: agent_name(agent),
                status: status_label(&agent.status).to_string(),
                error: match &agent.status {
                    AgentStatus::Errored(error) => Some(truncate_text(
                        error,
                        TruncationPolicy::Tokens(WAIT_ERROR_MAX_TOKENS),
                    )),
                    _ => None,
                },
            });
        } else if matches!(agent.status, AgentStatus::Interrupted) {
            if baseline_interrupted_ids.contains(&agent.thread_id) {
                continue;
            }
            classified.interrupted.push(RunningAgent {
                agent_name: agent_name(agent),
                status: status_label(&agent.status).to_string(),
            });
        } else {
            classified.still_running.push(RunningAgent {
                agent_name: agent_name(agent),
                status: status_label(&agent.status).to_string(),
            });
        }
    }
    classified
}

/// Fallback classification from subscription triggers when the closing
/// snapshot cannot be listed.
fn classify_from_triggered(
    triggered: &[(ThreadId, AgentStatus)],
    candidate_ids: &[ThreadId],
    baseline_name_by_id: &HashMap<ThreadId, String>,
    baseline_status_by_id: &HashMap<ThreadId, AgentStatus>,
    baseline_refs_by_id: &HashMap<ThreadId, CollabAgentRef>,
) -> ClassifiedAgents {
    let mut classified = ClassifiedAgents {
        finished: Vec::new(),
        interrupted: Vec::new(),
        still_running: Vec::new(),
        finished_refs: Vec::new(),
    };
    let triggered_ids: HashSet<ThreadId> = triggered.iter().map(|(id, _)| *id).collect();
    for (thread_id, status) in triggered {
        let Some(name) = baseline_name_by_id.get(thread_id) else {
            continue;
        };
        if is_final(status) {
            classified.finished_refs.push((
                *thread_id,
                status.clone(),
                baseline_refs_by_id
                    .get(thread_id)
                    .cloned()
                    .unwrap_or(CollabAgentRef {
                        thread_id: *thread_id,
                        agent_nickname: None,
                        agent_role: None,
                    }),
            ));
            classified.finished.push(FinishedAgent {
                agent_name: name.clone(),
                status: status_label(status).to_string(),
                error: match status {
                    AgentStatus::Errored(error) => Some(truncate_text(
                        error,
                        TruncationPolicy::Tokens(WAIT_ERROR_MAX_TOKENS),
                    )),
                    _ => None,
                },
            });
        } else if matches!(status, AgentStatus::Interrupted) {
            classified.interrupted.push(RunningAgent {
                agent_name: name.clone(),
                status: status_label(status).to_string(),
            });
        }
    }
    for thread_id in candidate_ids {
        if triggered_ids.contains(thread_id) {
            continue;
        }
        let (Some(name), Some(status)) = (
            baseline_name_by_id.get(thread_id),
            baseline_status_by_id.get(thread_id),
        ) else {
            continue;
        };
        classified.still_running.push(RunningAgent {
            agent_name: name.clone(),
            status: status_label(status).to_string(),
        });
    }
    classified
}

impl ToolOutput for WaitAgentResult {
    fn log_output(&self) -> String {
        tool_output_json_text(self, "wait_agent")
    }

    fn success_for_logging(&self) -> bool {
        true
    }

    fn to_response_item(&self, call_id: &str, payload: &ToolPayload) -> ResponseInputItem {
        tool_output_response_item(call_id, payload, self, /*success*/ None, "wait_agent")
    }

    fn code_mode_result(&self, _payload: &ToolPayload) -> JsonValue {
        tool_output_code_mode_result(self, "wait_agent")
    }
}
