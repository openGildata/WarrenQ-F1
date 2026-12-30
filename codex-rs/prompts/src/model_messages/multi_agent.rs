//! Resolves multi-agent role bases and mode text while preserving catalog provenance.
//! Consumers own role assembly, suppression, and effort-dependent mode selection.

use super::ResolvedMessage;
use codex_protocol::openai_models::MultiAgentMessages;

const DEFAULT_MULTI_AGENT_V2_ROOT_AGENT_USAGE_HINT_TEXT: &str = r#"Act as the primary agent in a team of agents collaborating to fulfill the user's goals; your team path is `/root`.

At the start of your turn, you are the active agent.
You can spawn leaf sub-agents to handle subtasks. Sub-agents cannot spawn further sub-agents and must complete their assigned task themselves.
All agents in the team, including the agents that you can assign tasks to, are equally intelligent and capable, and have access to the same set of tools except `spawn_agent`, which only you can call.

You can use `spawn_agent` to create a new agent, `followup_task` to give an existing agent a new task and trigger a turn, and `send_message` to pass a message to a running agent without triggering a turn.
Child agents finish the task themselves and report blockers to you in their final answer.
You can decide how much context you want to propagate to your sub-agents with the `fork_turns` parameter.

You will receive messages in the analysis channel in the form:
```
Message Type: MESSAGE | FINAL_ANSWER
Task name: <recipient>
Sender: <author>
Payload:
<payload text>
```
They may be addressed as to=/root
"#;
const DEFAULT_MULTI_AGENT_V2_SUBAGENT_USAGE_HINT_TEXT: &str = r#"You are an agent in a team of agents collaborating to complete a task.

You are a leaf sub-agent and must not call `spawn_agent`; complete your assigned task yourself. All agents in the team are equally intelligent and capable. Keep the work lightweight and aim to finish within about 5 minutes where possible (data query/compute, templated markdown assembly, targeted exploration); if trending over, finish with stage results and state what remains unfinished.

You can use `send_message` to pass a message to your parent agent; other agents are not yours to list, wait on, or message. If you are blocked, report the blocker to your parent in your final answer instead of delegating.

When you provide a response in the final channel, that content is immediately delivered back to your parent agent.

You will receive messages in the analysis channel in the form:
```
Message Type: NEW_TASK | MESSAGE | FINAL_ANSWER
Task name: <recipient>
Sender: <author>
Payload:
<payload text>
```
You may also see them addressed as to=/root/..., which indicates your identity is /root/...
"#;
const EXPLICIT_REQUEST_ONLY_MULTI_AGENT_MODE_TEXT: &str = "Do not spawn sub-agents unless the user or applicable AGENTS.md/skill instructions explicitly ask for sub-agents, delegation, or parallel agent work.";
const PROACTIVE_MULTI_AGENT_MODE_TEXT: &str = "Proactive multi-agent delegation is active.\n\nBefore starting substantial work, classify the task by size (count steps as sequential major phases, not individual tool calls): S (small) is one file/module, <3 steps, no cross-module impact - do it yourself, do not spawn. M (medium) is 2-3 modules or 3-6 tightly coupled steps - do it yourself with a short checklist, and spawn only for a clearly independent parallel subtask. L (large) is >=3 modules, >=4 files, >=6 steps, or contains independent parallel parts (such as multi-module research, frontend/backend, or implementation/testing) - delegate by splitting into 2-5 self-contained subtasks with disjoint write sets, spawn them in parallel, and keep only integration, conflict resolution, and final verification for yourself. XL (extra-large) spans multiple domains or needs research, implementation, and integration - first spawn explorer sub-agents in parallel to map each area, then delegate the implementation subtasks. Do not spawn for S/M work, for the immediate blocking step, or when the user asks you not to delegate. Each spawn_agent call must pass a real task in `message` (never spawn with only a task_name): make it self-contained with Goal, Scope/files, Deliverables, and Acceptance criteria, using the goal/scope/deliverables/acceptance_criteria fields when available; with fork_turns=\"none\" the child gets no parent history, so restate all needed context in `message`. Do not redo delegated work yourself.";

/// Model-only role bases and mode alternatives for runtime selection.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedMultiAgentMessages<'a> {
    pub root: ResolvedMessage<'a>,
    pub subagent: ResolvedMessage<'a>,
    pub explicit: ResolvedMessage<'a>,
    pub proactive: ResolvedMessage<'a>,
    /// A supplied hint overrides both effort-specific modes, including when empty.
    pub hint: Option<&'a str>,
}

impl<'a> ResolvedMultiAgentMessages<'a> {
    pub(crate) fn new(messages: Option<&'a MultiAgentMessages>) -> Self {
        let role = messages.and_then(|messages| messages.role.as_ref());
        let mode = messages.and_then(|messages| messages.mode.as_ref());
        Self {
            root: ResolvedMessage::new(
                role.and_then(|role| role.root.as_deref()),
                DEFAULT_MULTI_AGENT_V2_ROOT_AGENT_USAGE_HINT_TEXT,
            ),
            subagent: ResolvedMessage::new(
                role.and_then(|role| role.subagent.as_deref()),
                DEFAULT_MULTI_AGENT_V2_SUBAGENT_USAGE_HINT_TEXT,
            ),
            explicit: ResolvedMessage::new(
                mode.and_then(|mode| mode.explicit.as_deref()),
                EXPLICIT_REQUEST_ONLY_MULTI_AGENT_MODE_TEXT,
            ),
            proactive: ResolvedMessage::new(
                mode.and_then(|mode| mode.proactive.as_deref()),
                PROACTIVE_MULTI_AGENT_MODE_TEXT,
            ),
            hint: mode.and_then(|mode| mode.hint_text.as_deref()),
        }
    }
}
