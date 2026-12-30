use codex_tools::JsonSchema;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolSpec;
use serde_json::json;
use std::collections::BTreeMap;

pub const REPORT_ARTIFACTS_TOOL_NAME: &str = "report_artifacts";

pub fn create_report_artifacts_tool() -> ToolSpec {
    let artifact_properties = BTreeMap::from([
        (
            "name".to_string(),
            JsonSchema::string(Some(
                "File name with extension, e.g. report.md.".to_string(),
            )),
        ),
        (
            "path".to_string(),
            JsonSchema::string(Some(
                "Full absolute path of the file, e.g. E:\\work\\report.md or /work/report.md."
                    .to_string(),
            )),
        ),
        (
            "status".to_string(),
            JsonSchema::string_enum(
                vec![json!("created"), json!("modified")],
                Some("created for new files, modified for updated files.".to_string()),
            ),
        ),
    ]);

    let properties = BTreeMap::from([(
        "artifacts".to_string(),
        JsonSchema::array(
            JsonSchema::object(
                artifact_properties,
                Some(vec![
                    "name".to_string(),
                    "path".to_string(),
                    "status".to_string(),
                ]),
                Some(false.into()),
            ),
            Some("Files produced or modified in this turn.".to_string()),
        ),
    )]);

    ToolSpec::Function(ResponsesApiTool {
        name: REPORT_ARTIFACTS_TOOL_NAME.to_string(),
        description: r#"Report the files produced or modified in this turn.
MANDATORY: whenever this turn created or modified any file (apply_patch, file writes, or shell redirection), you MUST call this tool exactly once at the end of the turn, before your final message. Missing this call means the user sees no product card, so never describe produced files in prose instead of calling it, and never treat it as optional or as a nice-to-have.
Skip this tool only when the turn produced no files at all.
Each artifact needs name (file name), path (full absolute path), status (created|modified)."#
            .to_string(),
        strict: false,
        defer_loading: None,
        parameters: JsonSchema::object(
            properties,
            Some(vec!["artifacts".to_string()]),
            Some(false.into()),
        ),
        output_schema: None,
    })
}
