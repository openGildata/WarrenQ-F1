use serde::Deserialize;
use serde::Serialize;

use crate::function_tool::FunctionCallError;
use crate::tools::context::FunctionToolOutput;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolPayload;
use crate::tools::context::boxed_tool_output;
use crate::tools::handlers::parse_arguments;
use crate::tools::handlers::report_artifacts_spec::REPORT_ARTIFACTS_TOOL_NAME;
use crate::tools::handlers::report_artifacts_spec::create_report_artifacts_tool;
use crate::tools::registry::CoreToolRuntime;
use crate::tools::registry::ToolExecutor;
use codex_tools::ToolName;
use codex_tools::ToolSpec;

pub struct ReportArtifactsHandler;

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ReportArtifactsArgs {
    #[serde(default)]
    artifacts: Vec<ReportedArtifact>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ReportedArtifact {
    #[serde(default)]
    name: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    status: String,
}

impl ToolExecutor<ToolInvocation> for ReportArtifactsHandler {
    fn tool_name(&self) -> ToolName {
        ToolName::plain(REPORT_ARTIFACTS_TOOL_NAME)
    }

    fn spec(&self) -> ToolSpec {
        create_report_artifacts_tool()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        false
    }

    fn handle<'a>(&'a self, invocation: ToolInvocation) -> codex_tools::ToolExecutorFuture<'a>
    where
        ToolInvocation: 'a,
    {
        Box::pin(self.handle_call(invocation))
    }
}

impl ReportArtifactsHandler {
    async fn handle_call(
        &self,
        invocation: ToolInvocation,
    ) -> Result<Box<dyn crate::tools::context::ToolOutput>, FunctionCallError> {
        let arguments = match invocation.payload {
            ToolPayload::Function { arguments } => arguments,
            _ => {
                return Err(FunctionCallError::RespondToModel(
                    "report_artifacts handler received unsupported payload".to_string(),
                ));
            }
        };

        let args: ReportArtifactsArgs = parse_arguments(&arguments)?;
        let mut cleaned: Vec<ReportedArtifact> = Vec::new();
        for mut a in args.artifacts {
            a.name = a.name.trim().to_string();
            a.path = a.path.trim().to_string();
            a.status = a.status.trim().to_ascii_lowercase();
            if a.path.is_empty() {
                continue;
            }
            if a.name.is_empty() {
                if let Some(base) = a.path.replace('\\', "/").split('/').next_back() {
                    a.name = base.to_string();
                }
            }
            if a.status != "created" && a.status != "modified" {
                return Err(FunctionCallError::RespondToModel(
                    "artifact status must be created or modified".to_string(),
                ));
            }
            if a.name.is_empty() {
                continue;
            }
            cleaned.push(a);
            if cleaned.len() >= 100 {
                break;
            }
        }

        let body = serde_json::to_string(&serde_json::json!({ "artifacts": cleaned }))
            .unwrap_or_else(|_| "{\"artifacts\":[]}".to_string());
        Ok(boxed_tool_output(FunctionToolOutput::from_text(
            body,
            Some(true),
        )))
    }
}

impl CoreToolRuntime for ReportArtifactsHandler {}
