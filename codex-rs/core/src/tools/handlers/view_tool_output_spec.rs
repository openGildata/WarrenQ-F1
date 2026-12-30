use crate::tools::output_spill::VIEW_TOOL_OUTPUT_TOOL_NAME;
use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use serde_json::json;
use std::collections::BTreeMap;

pub fn create_view_tool_output_tool() -> ToolSpec {
    let properties = BTreeMap::from([
        (
            "outputId".to_string(),
            JsonSchema::string(Some(
                "Id from the 已落盘 outputId=... trailer on a truncated tool result. \
                 Ids are scoped to the current conversation."
                    .to_string(),
            )),
        ),
        (
            "mode".to_string(),
            JsonSchema::string_enum(
                vec![json!("lines"), json!("tail")],
                Some(
                    "lines (default): read forward from startLine. tail: read the last lines \
                     (best for command/process endings)."
                        .to_string(),
                ),
            ),
        ),
        (
            "startLine".to_string(),
            JsonSchema::number(Some(
                "1-based first line to return in lines mode. Defaults to 1.".to_string(),
            )),
        ),
        (
            "maxLines".to_string(),
            JsonSchema::number(Some(
                "Maximum lines to return. Defaults to 200.".to_string(),
            )),
        ),
        (
            "limitBytes".to_string(),
            JsonSchema::number(Some(
                "Maximum bytes to return. Defaults to 16384 and is hard-capped there.".to_string(),
            )),
        ),
        (
            "pattern".to_string(),
            JsonSchema::string(Some(
                "Optional substring filter: return only matching lines (from startLine), \
                 each prefixed with its line number."
                    .to_string(),
            )),
        ),
    ]);

    ToolSpec::Function(ResponsesApiTool {
        name: VIEW_TOOL_OUTPUT_TOOL_NAME.to_string(),
        description: "Read a paged slice of a previously spilled oversized tool output. \
             When a tool result ends with a ⟦已落盘 outputId=...⟧ trailer, use this tool to \
             read the omitted middle instead of re-running the command or re-querying the \
             source. The response header reports the returned line range and how many lines \
             remain."
            .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["outputId".to_string()]),
            Some(false.into()),
        ),
        output_schema: None,
    })
}
