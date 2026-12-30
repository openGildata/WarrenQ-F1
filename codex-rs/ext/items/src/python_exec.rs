use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;
use ts_rs::TS;

/// Display item emitted by the `python_exec` extension tool.
///
/// The tool is an extension-owned direct tool, so its visible lifecycle is
/// carried here rather than in an MCP or dynamic-tool item. Only a summary
/// is recorded; the executed code itself is deliberately not persisted in
/// the item (the tool-call arguments already live in rollout history).
#[derive(Debug, Clone, Deserialize, Serialize, TS, JsonSchema, PartialEq)]
#[serde(rename_all = "camelCase")]
#[ts(rename_all = "camelCase")]
pub struct PythonExecItem {
    pub id: String,
    /// Lifecycle state: `inProgress`, `completed`, or `failed`.
    pub status: String,
    /// Python interpreter that served the call, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub endpoint: Option<String>,
    /// Process exit code; `None` while running or when killed by timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub exit_code: Option<i32>,
    /// Short human-readable failure reason, when the call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    #[ts(type = "number | null")]
    pub duration_ms: Option<u64>,
}
