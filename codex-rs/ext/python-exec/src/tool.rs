//! `python_exec` 工具：模型直传代码、工具直启解释器执行。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use codex_extension_api::ExtensionTurnItem;
use codex_extension_api::FunctionCallError;
use codex_extension_api::ToolCall;
use codex_extension_api::ToolExecutor;
use codex_extension_api::ToolName;
use codex_extension_api::ToolOutput;
use codex_extension_api::ToolSpec;
use codex_extension_items::ExtensionItem;
use codex_extension_items::python_exec::PythonExecItem;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::FunctionCallOutputPayload;
use codex_protocol::models::ResponseInputItem;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolExposure;
use serde::Deserialize;

use crate::runner;
use crate::runner::RunError;

pub(crate) const TOOL_NAME: &str = "python_exec";

const TOOL_DESCRIPTION: &str = "Run Python code directly and return its stdout/stderr. No shell is involved: pass the code as a string, it executes in the workspace directory with the interpreter and environment already injected (UTF-8 IO, interpreter dir on PATH, workspace on PYTHONPATH), so `import` of workspace-local modules works. Use print() for results; stdout is capped at 16000 bytes and stderr at 8000 bytes. A non-zero exit is returned as a normal result (with stderr) for you to fix and retry. Prefer this over exec_command+shell for Python work; use exec_command only for non-Python commands, long-running/interactive processes, or writing script files.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PythonExecArgs {
    code: String,
    #[serde(default)]
    timeout_sec: Option<f64>,
}

pub(crate) struct PythonExecTool;

impl<'call> ToolExecutor<ToolCall<'call>> for PythonExecTool {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        let properties = BTreeMap::from([
            (
                "code".to_string(),
                JsonSchema::string(Some(
                    "Python source code to execute (non-empty). print() output is the result."
                        .to_string(),
                )),
            ),
            (
                "timeout_sec".to_string(),
                JsonSchema::number(Some(format!(
                    "Timeout in seconds, clamped to {}..{}. Default {}.",
                    runner::MIN_TIMEOUT_SECS,
                    runner::MAX_TIMEOUT_SECS,
                    runner::DEFAULT_TIMEOUT_SECS
                ))),
            ),
        ]);
        ToolSpec::Function(ResponsesApiTool {
            name: TOOL_NAME.to_string(),
            description: TOOL_DESCRIPTION.to_string(),
            strict: false,
            defer_loading: None,
            parameters: JsonSchema::object(
                properties,
                Some(vec!["code".to_string()]),
                Some(false.into()),
            ),
            output_schema: None,
        })
    }

    fn exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    fn handle<'a>(&'a self, call: ToolCall<'call>) -> codex_extension_api::ToolExecutorFuture<'a>
    where
        ToolCall<'call>: 'a,
    {
        Box::pin(self.handle_call(call))
    }
}

impl PythonExecTool {
    async fn handle_call<'call>(
        &self,
        call: ToolCall<'call>,
    ) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        let arguments = call.function_arguments()?;
        let args: PythonExecArgs = serde_json::from_str(arguments).map_err(|err| {
            FunctionCallError::RespondToModel(format!(
                "python_exec rejected: invalid arguments ({err}). Retry with {{\"code\": \"...\", \"timeout_sec\": 60}}."
            ))
        })?;
        if args.code.trim().is_empty() {
            return Err(FunctionCallError::RespondToModel(
                "python_exec rejected: `code` must be a non-empty Python source string."
                    .to_string(),
            ));
        }
        let timeout_secs = args
            .timeout_sec
            .filter(|value| value.is_finite())
            .map(|value| value.max(0.0) as u64)
            .unwrap_or(runner::DEFAULT_TIMEOUT_SECS);

        let cwd = resolve_cwd(&call);
        let started_at = Instant::now();
        self.emit_item(&call, "inProgress", None, None, None, None)
            .await;

        let outcome = runner::run_python(&args.code, timeout_secs, &cwd).await;
        let duration_ms = u64::try_from(started_at.elapsed().as_millis()).ok();
        match outcome {
            Ok(outcome) => {
                let failed = outcome.timed_out || outcome.exit_code != Some(0);
                let error = failed.then(|| short_reason(&outcome, timeout_secs));
                self.emit_item(
                    &call,
                    if failed { "failed" } else { "completed" },
                    Some(outcome.python_label.clone()),
                    outcome.exit_code,
                    error,
                    duration_ms,
                )
                .await;
                let text = render_outcome_text(&outcome, &cwd, timeout_secs);
                Ok(Box::new(PythonExecOutput {
                    text,
                    success: !failed,
                }))
            }
            Err(err) => {
                let reason = match &err {
                    RunError::PythonNotFound => {
                        "未找到可用的 Python 解释器（依次尝试 $JY_PYTHON / python / python3 / 安装包内置 tools/python/python.exe 均不可用）。请在 PATH 中安装 Python、设置 JY_PYTHON，或改用 exec_command 走 shell。".to_string()
                    }
                    RunError::Refused(detail) => {
                        format!("python_exec rejected: {detail}。请改写脚本后重试。")
                    }
                    RunError::Spawn(detail) => {
                        format!("python_exec failed to start: {detail}")
                    }
                };
                self.emit_item(
                    &call,
                    "failed",
                    None,
                    None,
                    Some(reason.clone()),
                    duration_ms,
                )
                .await;
                Err(FunctionCallError::RespondToModel(reason))
            }
        }
    }

    async fn emit_item(
        &self,
        call: &ToolCall<'_>,
        status: &str,
        endpoint: Option<String>,
        exit_code: Option<i32>,
        error: Option<String>,
        duration_ms: Option<u64>,
    ) {
        let item = ExtensionTurnItem {
            item: ExtensionItem::PythonExec(PythonExecItem {
                id: call.call_id.clone(),
                status: status.to_string(),
                endpoint,
                exit_code,
                error,
                duration_ms,
            }),
            legacy_events: Vec::new(),
        };
        if status == "inProgress" {
            call.turn_item_emitter.emit_started(item).await
        } else {
            call.turn_item_emitter.emit_completed(item).await
        };
    }
}

fn resolve_cwd(call: &ToolCall<'_>) -> PathBuf {
    for environment in &call.environments {
        if let Ok(path) = environment.cwd.to_abs_path() {
            return path.into_path_buf();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn short_reason(outcome: &runner::RunOutcome, timeout_secs: u64) -> String {
    if outcome.timed_out {
        format!("timeout after {timeout_secs}s")
    } else {
        match outcome.exit_code {
            Some(code) => format!("exit {code}"),
            None => "killed".to_string(),
        }
    }
}

fn render_outcome_text(
    outcome: &runner::RunOutcome,
    cwd: &std::path::Path,
    timeout_secs: u64,
) -> String {
    let exit_label = if outcome.timed_out {
        "timeout".to_string()
    } else {
        match outcome.exit_code {
            Some(code) => code.to_string(),
            None => "signal".to_string(),
        }
    };
    let mut text = format!(
        "[python_exec] python={} | version={} | cwd={} | exit={} | {}ms",
        outcome.python_label,
        outcome.version,
        cwd.display(),
        exit_label,
        outcome.duration_ms
    );
    let stdout_body = if outcome.stdout.trim().is_empty() {
        "(空输出：脚本没有 print 任何内容)".to_string()
    } else {
        outcome.stdout.clone()
    };
    text.push_str(&format!("\n--- stdout ---\n{stdout_body}"));
    if outcome.stdout_truncated {
        text.push_str("\n（stdout 已截断：请在脚本里先聚合、只 print 关键结果）");
    }
    if !outcome.stderr.trim().is_empty() {
        text.push_str(&format!("\n--- stderr ---\n{}", outcome.stderr));
        if outcome.stderr_truncated {
            text.push_str("\n（stderr 已截断）");
        }
    }
    if outcome.timed_out {
        text.push_str(&format!(
            "\n（已超时 {timeout_secs}s 并终止进程；如需更久可调 timeout_sec，最大 {}）",
            runner::MAX_TIMEOUT_SECS
        ));
    }
    text
}

/// 纯文本输出：不走 JsonToolOutput（那会把文本再包一层 JSON 转义）。
struct PythonExecOutput {
    text: String,
    success: bool,
}

/// core 写历史时的截断天花板：6,000 tokens ≈ 24,000 字节，盖住 16k stdout + 8k stderr。
const OUTPUT_TOKEN_LIMIT: usize = 6_000;

impl ToolOutput for PythonExecOutput {
    fn log_output(&self) -> String {
        "[python_exec output]".to_string()
    }

    fn success_for_logging(&self) -> bool {
        self.success
    }

    fn fallback_token_limit_override(&self) -> Option<usize> {
        Some(OUTPUT_TOKEN_LIMIT)
    }

    fn to_response_item(
        &self,
        call_id: &str,
        _payload: &codex_extension_api::ToolPayload,
    ) -> ResponseInputItem {
        ResponseInputItem::FunctionCallOutput {
            call_id: call_id.to_string(),
            output: FunctionCallOutputPayload::from_content_items(vec![
                FunctionCallOutputContentItem::InputText {
                    text: self.text.clone(),
                },
            ]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_tools::ToolSpec as Spec;

    #[test]
    fn tool_name_and_spec() {
        let tool = PythonExecTool;
        assert_eq!(tool.tool_name(), ToolName::plain("python_exec"));
        match tool.spec() {
            Spec::Function(function) => {
                assert_eq!(function.name, "python_exec");
                assert!(function.description.contains("No shell is involved"));
            }
            other => panic!("expected function spec, got {other:?}"),
        }
        assert_eq!(tool.exposure(), ToolExposure::Direct);
    }
}
