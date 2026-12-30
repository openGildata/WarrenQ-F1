//! Spills oversized generic tool output to the local store before history
//! truncation drops the middle. The envelope keeps the full text (rollout
//! already persists it); this module only adds the `spilled_output` pointer
//! that history turns into a model-visible trailer.

use crate::session::session::Session;
use crate::session::step_context::StepContext;
use crate::tools::sandboxing::ToolCtx;
use crate::unified_exec::OmittedBytesSink;
use codex_features::Feature;
use codex_history::ResponseItemEnvelope;
use codex_history::SpilledOutputRef;
use codex_protocol::models::FunctionCallOutputBody;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ResponseItem;
use codex_tools::ToolName;
use codex_utils_output_truncation::SpillKind;
use codex_utils_output_truncation::SpillWriter;
use codex_utils_output_truncation::ToolOutputStore;
use codex_utils_output_truncation::TruncationPolicy;
use codex_utils_output_truncation::with_serialization_allowance;

pub(crate) const VIEW_TOOL_OUTPUT_TOOL_NAME: &str = "view_tool_output";

pub(crate) fn tool_output_store(step_context: &StepContext) -> ToolOutputStore {
    ToolOutputStore::new(
        step_context
            .turn
            .config
            .codex_home
            .as_path()
            .join("tool-outputs"),
    )
}

fn effective_policy(
    step_context: &StepContext,
    response: &ResponseItemEnvelope,
) -> TruncationPolicy {
    if let Some(limit) = response
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.history_truncation_token_limit)
    {
        return TruncationPolicy::Tokens(limit);
    }
    with_serialization_allowance(step_context.settings.model_info.truncation_policy.into())
}

fn envelope_text(response: &ResponseItemEnvelope) -> Option<String> {
    let output = match &response.item {
        ResponseItem::FunctionCallOutput { output, .. }
        | ResponseItem::CustomToolCallOutput { output, .. } => output,
        _ => return None,
    };
    match &output.body {
        FunctionCallOutputBody::Text(text) => Some(text.clone()),
        FunctionCallOutputBody::ContentItems(items) => {
            let texts: Vec<&str> = items
                .iter()
                .filter_map(|item| match item {
                    FunctionCallOutputContentItem::InputText { text } => Some(text.as_str()),
                    FunctionCallOutputContentItem::InputImage { .. }
                    | FunctionCallOutputContentItem::InputAudio { .. }
                    | FunctionCallOutputContentItem::EncryptedContent { .. } => None,
                })
                .collect();
            if texts.is_empty() {
                None
            } else {
                Some(texts.join("\n"))
            }
        }
    }
}

fn envelope_call_id(response: &ResponseItemEnvelope) -> Option<String> {
    match &response.item {
        ResponseItem::FunctionCallOutput { call_id, .. } => call_id.clone(),
        ResponseItem::CustomToolCallOutput { call_id, .. } => Some(call_id.clone()),
        _ => None,
    }
}

/// Stores the full text behind a truncated preview and attaches the pointer
/// to the envelope metadata. Failures degrade to the pre-spill behavior.
pub(crate) async fn maybe_spill_tool_output(
    session: &Session,
    step_context: &StepContext,
    tool_name: &ToolName,
    preferred_text: Option<String>,
    response: &mut ResponseItemEnvelope,
) {
    if tool_name.name == VIEW_TOOL_OUTPUT_TOOL_NAME {
        return;
    }
    // The producer already spilled the true omitted segment (exec transcript);
    // spilling the truncated envelope text again would only shadow it.
    if response
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.spilled_output.as_ref())
        .is_some()
    {
        return;
    }
    if !step_context
        .turn
        .config
        .features
        .enabled(Feature::ToolOutputSpill)
    {
        return;
    }
    let policy = effective_policy(step_context, response);
    let budget = policy.byte_budget();
    let candidate = preferred_text
        .filter(|text| text.len() > budget)
        .or_else(|| envelope_text(response));
    let Some(text) = candidate.filter(|text| text.len() > budget) else {
        return;
    };

    let store = tool_output_store(step_context);
    let scope = session.thread_id().to_string();
    let tool = tool_name.name.clone();
    let call_id = envelope_call_id(response);
    let outcome = tokio::task::spawn_blocking(move || {
        store.put_text(&scope, Some(tool), call_id, &text, None)
    })
    .await;
    match outcome {
        Ok(Ok(meta)) => {
            tracing::info!(
                tool_output_id = meta.output_id.as_str(),
                bytes = meta.bytes,
                lines = meta.lines,
                truncated = meta.truncated,
                "spilled oversized tool output"
            );
            response.metadata.get_or_insert_default().spilled_output = Some(SpilledOutputRef {
                output_id: meta.output_id.clone(),
                kind: meta.kind.as_str().to_string(),
                tool: meta.tool.clone(),
                call_id: meta.call_id.clone(),
                bytes: meta.bytes,
                lines: meta.lines,
            });
        }
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "failed to spill tool output; continuing with truncation");
        }
        Err(err) => {
            tracing::warn!(error = %err, "spill task failed; continuing with truncation");
        }
    }
}

/// Lazily-created spill writer fed with the exec transcript's omitted middle
/// segment. The writer file is only created on the first omitted byte, so
/// processes that stay under the buffer cap never touch disk.
pub(crate) struct ExecSpillSink {
    store: ToolOutputStore,
    scope: String,
    tool: Option<String>,
    call_id: Option<String>,
    writer: Option<SpillWriter>,
    failed: bool,
}

impl ExecSpillSink {
    fn new(
        store: ToolOutputStore,
        scope: String,
        tool: Option<String>,
        call_id: Option<String>,
    ) -> Self {
        Self {
            store,
            scope,
            tool,
            call_id,
            writer: None,
            failed: false,
        }
    }
}

impl OmittedBytesSink for ExecSpillSink {
    fn write_omitted(&mut self, bytes: &[u8]) {
        if self.failed || bytes.is_empty() {
            return;
        }
        if self.writer.is_none() {
            match self.store.writer(
                &self.scope,
                SpillKind::Text,
                self.tool.clone(),
                self.call_id.clone(),
                None,
            ) {
                Ok(writer) => self.writer = Some(writer),
                Err(err) => {
                    self.failed = true;
                    tracing::warn!(error = %err, "failed to open exec spill writer; omitting further bytes");
                    return;
                }
            }
        }
        if let Some(writer) = self.writer.as_mut()
            && let Err(err) = writer.write_chunk(bytes)
        {
            self.failed = true;
            self.writer = None;
            tracing::warn!(error = %err, "exec spill write failed; dropping spill writer");
        }
    }

    fn finish(&mut self) -> Option<SpilledOutputRef> {
        let writer = self.writer.take()?;
        match writer.finalize() {
            Ok(meta) => {
                tracing::info!(
                    tool_output_id = meta.output_id.as_str(),
                    bytes = meta.bytes,
                    lines = meta.lines,
                    truncated = meta.truncated,
                    "spilled exec omitted middle segment"
                );
                Some(SpilledOutputRef {
                    output_id: meta.output_id.clone(),
                    kind: "exec".to_string(),
                    tool: meta.tool.clone(),
                    call_id: meta.call_id.clone(),
                    bytes: meta.bytes,
                    lines: meta.lines,
                })
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to finalize exec spill");
                None
            }
        }
    }
}

/// Builds the transcript sink for one unified-exec process, when enabled.
pub(crate) fn exec_spill_sink(tool_ctx: &ToolCtx) -> Option<Box<dyn OmittedBytesSink>> {
    if !tool_ctx
        .step_context
        .turn
        .config
        .features
        .enabled(Feature::ToolOutputSpill)
    {
        return None;
    }
    Some(Box::new(ExecSpillSink::new(
        tool_output_store(&tool_ctx.step_context),
        tool_ctx.session.thread_id().to_string(),
        Some(tool_ctx.tool_name.name.clone()),
        Some(tool_ctx.call_id.clone()),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_utils_output_truncation::SpillBytesLookup;
    use std::path::PathBuf;

    fn test_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "codex-exec-spill-test-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    #[test]
    fn exec_sink_spills_middle_and_finalizes_once() -> std::io::Result<()> {
        let root = test_root("middle");
        let store = ToolOutputStore::new(&root);
        let mut sink = ExecSpillSink::new(
            store.clone(),
            "thread-a".to_string(),
            Some("exec_command".to_string()),
            Some("call-1".to_string()),
        );

        // Nothing omitted yet: finishing must not create a spill file.
        assert!(sink.finish().is_none());

        sink.write_omitted(b"middle-1\n");
        sink.write_omitted(b"middle-2\n");
        let spilled = sink.finish().expect("writer should finalize");
        assert_eq!(spilled.kind, "exec");
        assert_eq!(spilled.tool.as_deref(), Some("exec_command"));
        assert_eq!(spilled.bytes, 18);
        assert_eq!(spilled.lines, 2);
        assert!(sink.finish().is_none(), "finalize runs at most once");

        match store.lookup_bytes("thread-a", &spilled.output_id)? {
            SpillBytesLookup::Hit(found) => {
                assert_eq!(found.bytes, b"middle-1\nmiddle-2\n");
            }
            other => panic!("expected Hit, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
