use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::view_tool_output_spec::create_view_tool_output_tool;
use crate::tools::output_spill::tool_output_store;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_features::Feature;
use codex_tools::ToolName;
use codex_tools::ToolSpec;
use codex_utils_output_truncation::DEFAULT_VIEW_MAX_BYTES;
use codex_utils_output_truncation::DEFAULT_VIEW_MAX_LINES;
use codex_utils_output_truncation::MAX_VIEW_MAX_BYTES;
use codex_utils_output_truncation::ViewLookup;
use codex_utils_output_truncation::ViewMode;
use codex_utils_output_truncation::ViewPage;
use codex_utils_output_truncation::ViewRequest;
use codex_utils_output_truncation::is_valid_output_id;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ViewToolOutputArgs {
    output_id: String,
    mode: Option<String>,
    start_line: Option<usize>,
    max_lines: Option<usize>,
    limit_bytes: Option<usize>,
    pattern: Option<String>,
}

pub struct ViewToolOutputHandler;

fn parse_mode(raw: Option<&str>) -> Result<ViewMode, FunctionCallError> {
    match raw
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("") | Some("lines") => Ok(ViewMode::Lines),
        Some("tail") => Ok(ViewMode::Tail),
        Some(other) => Err(FunctionCallError::RespondToModel(format!(
            "view_tool_output mode must be \"lines\" or \"tail\", got \"{other}\""
        ))),
    }
}

fn format_page(page: &ViewPage) -> String {
    let meta = &page.meta;
    let mut out = format!(
        "outputId={} kind={} bytes={} lines={} showing lines {}-{} of {}",
        meta.output_id,
        meta.kind.as_str(),
        meta.bytes,
        page.total_lines,
        page.first_line.map_or(0, |line| line),
        page.last_line.map_or(0, |line| line),
        page.total_lines,
    );
    if page.lossy_utf8 {
        out.push_str(" (decoded lossy UTF-8)");
    }
    if meta.truncated {
        out.push_str(" (spill itself hit the per-output cap)");
    }
    out.push('\n');
    if page.lines.is_empty() {
        out.push_str("(no lines in this range)");
    } else {
        for (number, line) in &page.lines {
            out.push_str(&format!("{number}: {line}\n"));
        }
    }
    if page.line_truncated {
        out.push_str("(a returned line was cut at the byte cap)\n");
    }
    if page.remaining_lines > 0 {
        out.push_str(&format!(
            "{} more line(s) remain outside this page; call view_tool_output again to page further.",
            page.remaining_lines
        ));
    }
    out.trim_end().to_string()
}

impl ToolExecutor<ToolInvocation> for ViewToolOutputHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(crate::tools::output_spill::VIEW_TOOL_OUTPUT_TOOL_NAME)
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn spec(&self) -> ToolSpec {
        create_view_tool_output_tool()
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(async move {
            let ToolPayload::Function { arguments } = &invocation.payload else {
                return Err(FunctionCallError::RespondToModel(
                    "view_tool_output handler received unsupported payload".to_string(),
                ));
            };
            if !invocation
                .turn
                .config
                .features
                .enabled(Feature::ToolOutputSpill)
            {
                return Err(FunctionCallError::RespondToModel(
                    "view_tool_output is disabled (features.tool_output_spill=false)".to_string(),
                ));
            }
            let args: ViewToolOutputArgs = parse_arguments(arguments)?;
            let output_id = args.output_id.trim().to_string();
            if !is_valid_output_id(&output_id) {
                return Err(FunctionCallError::RespondToModel(format!(
                    "outputId \"{}\" is not a valid spilled output id",
                    args.output_id
                )));
            }
            let request = ViewRequest {
                mode: parse_mode(args.mode.as_deref())?,
                start_line: args.start_line.unwrap_or(1).max(1),
                max_lines: args.max_lines.unwrap_or(DEFAULT_VIEW_MAX_LINES),
                max_bytes: args
                    .limit_bytes
                    .unwrap_or(DEFAULT_VIEW_MAX_BYTES)
                    .min(MAX_VIEW_MAX_BYTES),
                pattern: args
                    .pattern
                    .as_deref()
                    .map(str::trim)
                    .filter(|pattern| !pattern.is_empty())
                    .map(ToString::to_string),
            };
            let store = tool_output_store(&invocation.step_context);
            let scope = invocation.session.thread_id().to_string();
            let closure_output_id = output_id.clone();
            let lookup = tokio::task::spawn_blocking(move || {
                store.read_page(&scope, &closure_output_id, &request)
            })
            .await
            .map_err(|err| {
                FunctionCallError::RespondToModel(format!("view_tool_output failed: {err}"))
            })?
            .map_err(|err| {
                FunctionCallError::RespondToModel(format!("view_tool_output failed: {err}"))
            })?;

            let text = match lookup {
                ViewLookup::Hit(page) => {
                    let rendered = format_page(&page);
                    return Ok(boxed_tool_output(FunctionToolOutput::from_text(
                        rendered,
                        Some(true),
                    )));
                }
                ViewLookup::Expired(meta) => format!(
                    "outputId={} has expired ({} minute TTL). Re-run the original tool with a narrower scope instead of paging.",
                    meta.output_id, meta.ttl_minutes
                ),
                ViewLookup::Miss => format!(
                    "outputId={output_id} is not available in this conversation (spilled output is conversation-scoped and may have been evicted or expired)."
                ),
            };
            Ok(boxed_tool_output(FunctionToolOutput::from_text(
                text,
                Some(false),
            )))
        })
    }
}

impl CoreToolRuntime for ViewToolOutputHandler {}
