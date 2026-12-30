use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use futures::{stream, StreamExt};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Parser, Tag};
use reqwest::Url;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::cron::executor::run_output_dir;
use crate::cron::types::{MonitorStatus, RunLogEntry, RunStatus};
use crate::gateway::upstream::UpstreamConn;

const MAX_ARTIFACTS: usize = 20;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RunWithArtifacts {
    #[serde(flatten)]
    pub(super) run: RunLogEntry,
    pub(super) artifacts: Vec<Artifact>,
}

#[derive(Serialize)]
pub(super) struct Artifact {
    pub(super) id: String,
    name: String,
    #[serde(skip)]
    pub(super) path: PathBuf,
}

pub(super) async fn load_artifacts(
    upstream: &str,
    runs: Vec<RunLogEntry>,
    job_cwd: Option<String>,
) -> Vec<RunWithArtifacts> {
    let sessions: HashSet<_> = runs
        .iter()
        .filter(|run| can_have_artifacts(run))
        .filter_map(|run| run.session_id.clone())
        .collect();
    let histories = stream::iter(sessions.into_iter().map(|session| async move {
        read_history(upstream, &session)
            .await
            .map(|thread| (session, thread))
    }))
    .buffer_unordered(8);
    tokio::pin!(histories);
    let mut loaded = HashMap::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while let Ok(Some(result)) = tokio::time::timeout_at(deadline, histories.next()).await {
        loaded.extend(result);
    }

    // Canonicalizing and statting files can block the gateway's async workers.
    tokio::task::spawn_blocking(move || {
        runs.into_iter()
            .map(|run| {
                let thread = run.session_id.as_ref().and_then(|id| loaded.get(id));
                let artifacts = collect_artifacts(&run, thread, job_cwd.as_deref());
                RunWithArtifacts { run, artifacts }
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

pub(super) async fn read_history(upstream: &str, session: &str) -> Option<Value> {
    tokio::time::timeout(Duration::from_secs(4), async {
        let mut conn = UpstreamConn::connect(upstream, "xiaoq-web-cron-artifacts", false)
            .await
            .ok()?;
        let result = conn
            .request(
                "thread/read",
                json!({"threadId": session, "includeTurns": true}),
            )
            .await;
        conn.close().await;
        result.ok()?.get("thread").cloned()
    })
    .await
    .ok()
    .flatten()
}

fn matching_turn<'a>(run: &RunLogEntry, thread: &'a Value) -> Option<&'a Value> {
    let turns = thread.get("turns")?.as_array()?;
    if let Some(id) = run.turn_id.as_deref() {
        return turns
            .iter()
            .find(|turn| turn.get("id").and_then(Value::as_str) == Some(id));
    }
    // Legacy logs have only the run's time range. Ambiguous histories use the
    // reply saved with the run instead of assigning another turn's files.
    let start = run.run_at_ms.div_euclid(1000);
    let end = run
        .run_at_ms
        .saturating_add(run.duration_ms?)
        .div_euclid(1000);
    let mut matches = turns.iter().filter(|turn| {
        turn.get("startedAt")
            .and_then(Value::as_i64)
            .is_some_and(|started| (start..=end).contains(&started))
    });
    let turn = matches.next()?;
    matches.next().is_none().then_some(turn)
}

fn collect_artifacts(
    run: &RunLogEntry,
    thread: Option<&Value>,
    job_cwd: Option<&str>,
) -> Vec<Artifact> {
    if !can_have_artifacts(run) {
        return Vec::new();
    }
    let cwd = run
        .cwd
        .as_deref()
        .or_else(|| thread.and_then(|thread| thread.get("cwd").and_then(Value::as_str)))
        .or(job_cwd)
        .map(Path::new);
    let mut paths = Vec::new();
    if let (Some(cwd), Some(run_id)) = (cwd, run.run_id.as_deref()) {
        if uuid::Uuid::parse_str(run_id).is_ok() {
            paths.extend(run_directory_files(
                cwd,
                &run_output_dir(cwd, &run.job_name, run_id),
                MAX_ARTIFACTS,
            ));
        }
    }
    if let Some(items) = thread
        .and_then(|thread| matching_turn(run, thread))
        .and_then(|turn| turn.get("items").and_then(Value::as_array))
    {
        for item in items {
            match item.get("type").and_then(Value::as_str) {
                Some("fileChange") => paths.extend(file_change_paths(item, cwd)),
                Some("agentMessage") => {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        paths.extend(markdown_paths(text, cwd));
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(text) = run.output_text.as_deref() {
        paths.extend(markdown_paths(text, cwd));
    }
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter_map(|path| {
            let path = std::fs::canonicalize(path).ok()?;
            if !is_local_absolute(&path) || !path.is_file() || !seen.insert(path.clone()) {
                return None;
            }
            let name = path.file_name()?.to_string_lossy().into_owned();
            let id = hex::encode(Sha256::digest(path.as_os_str().as_encoded_bytes()));
            Some(Artifact { id, name, path })
        })
        .take(MAX_ARTIFACTS)
        .collect()
}

fn file_change_paths<'a>(
    item: &'a Value,
    cwd: Option<&'a Path>,
) -> impl Iterator<Item = PathBuf> + 'a {
    item.get("changes")
        .and_then(Value::as_array)
        .filter(|_| {
            item.get("type").and_then(Value::as_str) == Some("fileChange")
                && item.get("status").and_then(Value::as_str) == Some("completed")
        })
        .into_iter()
        .flatten()
        .filter_map(move |change| {
            if change.pointer("/kind/type").and_then(Value::as_str) == Some("delete") {
                return None;
            }
            let moved = change
                .pointer("/kind/movePath")
                .or_else(|| change.pointer("/kind/move_path"))
                .and_then(Value::as_str);
            let path = moved.or_else(|| change.get("path").and_then(Value::as_str))?;
            resolve_local_path(path, cwd)
        })
}

/// 模型声明的产物工具名（`core/src/tools/handlers/report_artifacts_spec.rs`）。
const REPORT_ARTIFACTS_TOOL: &str = "report_artifacts";

/// 从一轮 turn 里取「模型自己声明的产物」，供渠道回复带文件用。
///
/// 两个来源，都按本轮 turn 的 items 扫：
/// - `functionCallOutput{name == "report_artifacts"}`：output 为
///   `{"artifacts":[{"name","path","status"}]}`（见 `report_artifacts` handler）。
///   这是模型主动申报，覆盖 shell 重定向 / 脚本写文件 / apply_patch 全部路径。
/// - `fileChange{status == "completed"}`：`apply_patch` 的结构化变更兜底
///   （模型偶发漏调 `report_artifacts` 时仍能带出文件）。
///
/// **安全边界**：`report_artifacts.path` 是模型填的任意字符串，直接交给平台发送
/// 等于让模型把本机文件外推（例如诱导它报 `~/.ssh/id_rsa`）。所以这里一律过
/// [`checked_workspace_path`]：必须落在 `cwd` 内、路径分量不得为点文件、不得是
/// 软链/Windows reparse point、canonicalize 后仍不逃逸。越界路径**静默丢弃**
/// （不进附件列表，也不报错、不影响正文投递）。
///
/// 与 [`delivery_files`] 的区别：那个是定时任务专用，额外扫 `cwd/cron/任务_x/<run_id>/`
/// 这一跑的输出目录；渠道没有该目录，只认 item 里的申报，故单独一个入口。
pub(crate) fn turn_artifacts(cwd: &Path, turn: &Value) -> Vec<PathBuf> {
    let Ok(root) = cwd.canonicalize() else {
        return Vec::new();
    };
    if !is_local_absolute(&root) {
        return Vec::new();
    }
    let Some(items) = turn.get("items").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    items
        .iter()
        .flat_map(|item| declared_artifact_paths(item, cwd))
        .chain(
            items
                .iter()
                .flat_map(|item| file_change_paths(item, Some(cwd))),
        )
        .filter_map(|path| checked_workspace_path(cwd, &root, &path))
        .filter(|path| path.is_file() && seen.insert(path.clone()))
        .collect()
}

/// 解析 `report_artifacts` 的 `functionCallOutput`，取出模型申报的路径。
///
/// `output` 在协议里是 `FunctionCallOutputBody`：文本走 `Text(String)`（序列化为
/// 裸字符串），内容项走数组。这里对两种形状都做尽力解析，其余类型一律跳过。
pub(super) fn declared_artifact_paths(item: &Value, cwd: &Path) -> Vec<PathBuf> {
    let is_report = item.get("type").and_then(Value::as_str) == Some("functionCallOutput")
        && item
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.trim().eq_ignore_ascii_case(REPORT_ARTIFACTS_TOOL));
    if !is_report {
        return Vec::new();
    }
    let Some(artifacts) = item
        .get("output")
        .and_then(report_output_text)
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|body| body.get("artifacts").and_then(Value::as_array).cloned())
    else {
        return Vec::new();
    };
    artifacts
        .iter()
        .filter_map(|artifact| {
            let raw = artifact.get("path").and_then(Value::as_str)?.trim();
            if raw.is_empty() || raw.contains('\0') {
                return None;
            }
            resolve_local_path(raw, Some(cwd))
        })
        .collect()
}

/// `FunctionCallOutputBody` 尽力转文本：`Text(String)` 或内容项数组里的 text 条目。
fn report_output_text(output: &Value) -> Option<String> {
    if let Some(text) = output.as_str() {
        return Some(text.to_string());
    }
    let items = output.as_array()?;
    let joined: Vec<&str> = items
        .iter()
        .filter_map(|item| {
            (item.get("type").and_then(Value::as_str) == Some("input_text")
                || item.get("type").and_then(Value::as_str) == Some("text"))
            .then(|| item.get("text").and_then(Value::as_str))
            .flatten()
        })
        .collect();
    (!joined.is_empty()).then(|| joined.join(""))
}

/// Only outputs attributable to this run are eligible for outbound attachments.
/// A link in an assistant reply can point to an existing, unrelated file.
pub(crate) fn delivery_files(
    cwd: &Path,
    job_name: &str,
    run_id: &str,
    turn: &Value,
) -> Vec<PathBuf> {
    let Ok(root) = cwd.canonicalize() else {
        return Vec::new();
    };
    if !is_local_absolute(&root) || uuid::Uuid::parse_str(run_id).is_err() {
        return Vec::new();
    }
    let directory = run_output_dir(cwd, job_name, run_id);
    let mut seen = HashSet::new();
    run_directory_files(cwd, &directory, usize::MAX)
        .into_iter()
        .chain(
            turn.get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .flat_map(|item| file_change_paths(item, Some(cwd))),
        )
        .filter_map(|path| checked_workspace_path(cwd, &root, &path))
        .filter(|path| path.is_file() && seen.insert(path.clone()))
        .collect()
}

pub(super) fn checked_workspace_path(cwd: &Path, root: &Path, path: &Path) -> Option<PathBuf> {
    let relative = path
        .strip_prefix(cwd)
        .or_else(|_| path.strip_prefix(root))
        .ok()?;
    let mut physical_path = root.to_owned();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        if name.to_string_lossy().starts_with('.') {
            return None;
        }
        physical_path.push(name);
        let metadata = std::fs::symlink_metadata(&physical_path).ok()?;
        if metadata.file_type().is_symlink() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return None;
            }
        }
    }
    let canonical = physical_path.canonicalize().ok()?;
    canonical.starts_with(root).then_some(canonical)
}

fn run_directory_files(cwd: &Path, directory: &Path, file_limit: usize) -> Vec<PathBuf> {
    let Ok(root) = cwd.canonicalize() else {
        return Vec::new();
    };
    let Some(directory) = checked_workspace_path(cwd, &root, directory) else {
        return Vec::new();
    };
    let mut pending = vec![(directory, 0)];
    let mut files = Vec::new();
    let mut visited = 0;
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > 2_000 || files.len() == file_limit {
                return files;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if kind.is_file() {
                files.push(entry.path());
            } else if kind.is_dir() && depth < 5 {
                if let Some(child) = checked_workspace_path(cwd, &root, &entry.path()) {
                    pending.push((child, depth + 1));
                }
            }
        }
    }
    files.sort();
    files
}

fn can_have_artifacts(run: &RunLogEntry) -> bool {
    run.status != RunStatus::Skipped
        && !matches!(
            run.monitor_status,
            Some(MonitorStatus::Miss | MonitorStatus::Unknown)
        )
}

fn markdown_paths<'a>(text: &'a str, cwd: Option<&'a Path>) -> impl Iterator<Item = PathBuf> + 'a {
    Parser::new(text).filter_map(move |event| {
        let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = event else {
            return None;
        };
        let raw = dest_url.as_ref();
        if raw.starts_with("file:") {
            let path = Url::parse(raw).ok()?.to_file_path().ok()?;
            return is_local_absolute(&path).then_some(path);
        }
        let decoded = percent_decode_str(raw).decode_utf8().ok()?;
        if decoded.starts_with(['#', '?']) || decoded.starts_with("//") || decoded.contains("://") {
            return None;
        }
        resolve_local_path(&decoded, cwd)
    })
}

fn resolve_local_path(raw: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    #[cfg(windows)]
    let raw = if raw.as_bytes().get(2) == Some(&b':') {
        raw.strip_prefix('/').unwrap_or(raw)
    } else {
        raw
    };
    if raw.is_empty() || raw.contains('\0') {
        return None;
    }
    let path = Path::new(raw);
    if is_local_absolute(path) {
        return Some(path.to_owned());
    }
    if path.has_root() || raw.contains(':') {
        return None;
    }
    let resolved = cwd?.join(path);
    is_local_absolute(&resolved).then_some(resolved)
}

pub(super) fn is_local_absolute(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        path.is_absolute()
            && matches!(
                path.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            )
    }
    #[cfg(not(windows))]
    path.is_absolute()
}

#[cfg(windows)]
pub(super) fn reveal_artifact(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
    };
    use windows_sys::Win32::UI::Shell::{SHOpenFolderAndSelectItems, SHParseDisplayName};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let verbatim_prefix: Vec<u16> = r"\\?\".encode_utf16().collect();
    let display_name = wide.strip_prefix(&verbatim_prefix[..]).unwrap_or(&wide);
    // The blocking worker owns the COM apartment and the PIDL for this call.
    unsafe {
        let hr = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
        if hr < 0 {
            return Err(format!("初始化资源管理器接口失败 ({hr:#x})"));
        }
        let mut pidl = null_mut();
        let mut hr =
            SHParseDisplayName(display_name.as_ptr(), null_mut(), &mut pidl, 0, null_mut());
        if hr >= 0 {
            // With zero child PIDLs, the shell opens the item's parent and selects it.
            hr = SHOpenFolderAndSelectItems(pidl, 0, null(), 0);
        }
        CoTaskMemFree(pidl.cast());
        CoUninitialize();
        if hr < 0 {
            return Err(format!("资源管理器定位文件失败 ({hr:#x})"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(cwd: &Path) -> RunLogEntry {
        serde_json::from_value(json!({
            "jobId": "job",
            "jobName": "Example",
            "runAtMs": 100_250,
            "durationMs": 1_500,
            "status": "ok",
            "cwd": cwd,
        }))
        .unwrap_or_else(|error| panic!("invalid test run: {error}"))
    }

    #[test]
    fn files_created_by_commands_belong_to_their_run_directory(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let mut run = run(workspace.path());
        run.job_name = "晨报/盘后".to_owned();
        let current = uuid::Uuid::new_v4().to_string();
        let previous = uuid::Uuid::new_v4().to_string();
        run.run_id = Some(current.clone());
        let directory = run_output_dir(workspace.path(), &run.job_name, &current);
        let old_directory = run_output_dir(workspace.path(), &run.job_name, &previous);
        std::fs::create_dir_all(directory.join("图表"))?;
        std::fs::create_dir_all(&old_directory)?;
        std::fs::write(directory.join("图表").join("盘后结果.csv"), "result")?;
        std::fs::write(old_directory.join("上一次.csv"), "old")?;

        assert!(directory.starts_with(workspace.path().join("cron")));
        let artifacts = collect_artifacts(&run, None, None);
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name, "盘后结果.csv");
        Ok(())
    }

    /// 渠道回复带文件的核心约束：模型在 `report_artifacts` 里填的路径可以指向任意
    /// 位置，只有落在 `cwd` 内、非点文件、非软链的才允许出站。
    #[test]
    fn turn_artifacts_only_trust_workspace_declarations() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let cwd = workspace.path();
        std::fs::write(cwd.join("报告.csv"), "ok")?;
        std::fs::write(cwd.join(".env"), "secret")?;
        std::fs::write(outside.path().join("id_rsa"), "leaked")?;

        let declared = json!({"artifacts": [
            {"name": "报告.csv", "path": cwd.join("报告.csv"), "status": "created"},
            {"name": ".env", "path": cwd.join(".env"), "status": "created"},
            {"name": "id_rsa", "path": outside.path().join("id_rsa"), "status": "created"},
            {"name": "missing.csv", "path": cwd.join("missing.csv"), "status": "created"},
            {"name": "dotdot", "path": cwd.join("..").join("escape.md"), "status": "created"}
        ]});
        let turn = json!({"items": [{
            "type": "functionCallOutput",
            "name": "report_artifacts",
            "output": declared.to_string(),
        }]});

        let files = turn_artifacts(cwd, &turn);
        let names: Vec<String> = files
            .iter()
            .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert_eq!(names, ["报告.csv"], "只允许工作区内非点文件的真实文件");
        Ok(())
    }

    /// 模型漏调 `report_artifacts` 时，`apply_patch` 的 `fileChange` 仍能带出文件；
    /// 两种来源去重，删除类变更不出站。
    #[test]
    fn turn_artifacts_merge_declarations_and_file_changes() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = tempfile::tempdir()?;
        let cwd = workspace.path();
        std::fs::write(cwd.join("a.md"), "a")?;
        std::fs::write(cwd.join("b.md"), "b")?;
        std::fs::write(cwd.join("gone.md"), "g")?;

        let turn = json!({"items": [
            {
                "type": "functionCallOutput",
                "name": "report_artifacts",
                "output": json!({"artifacts": [
                    {"name": "a.md", "path": cwd.join("a.md"), "status": "created"}
                ]}).to_string(),
            },
            {"type": "fileChange", "status": "completed", "changes": [
                {"path": cwd.join("a.md"), "kind": {"type": "add"}},
                {"path": cwd.join("b.md"), "kind": {"type": "update", "movePath": null}},
                {"path": cwd.join("gone.md"), "kind": {"type": "delete"}}
            ]},
            {"type": "functionCallOutput", "name": "exec_command", "output": "ignored"},
        ]});

        let mut names: Vec<String> = turn_artifacts(cwd, &turn)
            .iter()
            .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["a.md", "b.md"],
            "a.md 去重、删除项不出站、非 report 工具忽略"
        );
        Ok(())
    }

    /// `output` 走 `FunctionCallOutputBody::ContentItems` 时也要能解析。
    #[test]
    fn turn_artifacts_parse_content_items_output() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let cwd = workspace.path();
        std::fs::write(cwd.join("图表.html"), "ok")?;
        let body = json!({"artifacts": [
            {"name": "图表.html", "path": cwd.join("图表.html"), "status": "created"}
        ]});
        let turn = json!({"items": [{
            "type": "functionCallOutput",
            "name": "report_artifacts",
            "output": [{"type": "input_text", "text": body.to_string()}],
        }]});
        assert_eq!(turn_artifacts(cwd, &turn).len(), 1);
        Ok(())
    }

    #[test]
    fn delivery_files_only_include_this_runs_outputs() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let cwd = workspace.path();
        let run_id = uuid::Uuid::new_v4().to_string();
        let previous_run_id = uuid::Uuid::new_v4().to_string();
        let directory = run_output_dir(cwd, "Report", &run_id);
        let previous = run_output_dir(cwd, "Report", &previous_run_id);
        std::fs::create_dir_all(&directory)?;
        std::fs::create_dir_all(&previous)?;
        std::fs::write(directory.join("报告.csv"), "new")?;
        std::fs::write(previous.join("上一次.csv"), "old")?;
        std::fs::write(cwd.join("edited.xlsx"), "explicit")?;
        std::fs::write(cwd.join("unchanged.md"), "preexisting")?;
        std::fs::write(outside.path().join("unrelated.md"), "outside")?;
        let turn = json!({"items": [
            {"type": "agentMessage", "text": "[existing](unchanged.md)"},
            {"type": "fileChange", "status": "completed", "changes": [
                {"path": directory.join("报告.csv"), "kind": {"type": "add"}},
                {"path": "edited.xlsx", "kind": {"type": "update", "movePath": null}},
                {"path": outside.path().join("unrelated.md"), "kind": {"type": "add"}}
            ]}
        ]});
        let files = delivery_files(cwd, "Report", &run_id, &turn);
        let names = files
            .iter()
            .filter_map(|file| file.file_name())
            .collect::<Vec<_>>();
        assert_eq!(names, ["报告.csv", "edited.xlsx"]);
        Ok(())
    }

    #[test]
    fn exact_turn_owns_its_artifacts_even_when_turn_times_overlap(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        for file in ["other.md", "报告 1,结果.md", "deleted.md"] {
            std::fs::write(dir.path().join(file), "")?;
        }
        let mut run = run(dir.path());
        run.turn_id = Some("expected".to_owned());
        let thread = json!({"turns": [
            {"id": "other", "startedAt": 100, "items": [
                {"type": "agentMessage", "text": "[other](other.md)"}
            ]},
            {"id": "expected", "startedAt": 100, "items": [
                {"type": "fileChange", "status": "completed", "changes": [
                    {"kind": {"type": "add"}, "path": "报告 1,结果.md"},
                    {"kind": {"type": "delete"}, "path": "deleted.md"}
                ]},
                {"type": "agentMessage", "text": "[报告](<报告%201,结果.md>) [网页](https://example.com/) [无文件](missing.md)"}
            ]}
        ]});
        let artifacts = collect_artifacts(&run, Some(&thread), None);
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name, "报告 1,结果.md");
        assert_eq!(serde_json::to_value(&artifacts[0])?.get("path"), None);
        Ok(())
    }

    #[test]
    fn legacy_run_uses_its_reply_when_history_is_ambiguous(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("from-reply.md"), "")?;
        let mut run = run(dir.path());
        run.output_text = Some("[artifact](from-reply.md)".to_owned());
        let thread = json!({"turns": [
            {"id": "one", "startedAt": 100},
            {"id": "two", "startedAt": 101},
            {"id": "unrelated", "startedAt": 99}
        ]});
        assert!(matching_turn(&run, &thread).is_none());
        let artifacts = collect_artifacts(&run, Some(&thread), None);
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].name, "from-reply.md");
        let thread = json!({"turns": [{"id": "one", "startedAt": 100}]});
        assert!(matching_turn(&run, &thread).is_some());
        Ok(())
    }
}

#[cfg(not(windows))]
pub(super) fn reveal_artifact(path: &Path) -> Result<(), String> {
    use std::process::Command;

    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = Command::new("open");
        command.arg("-R").arg(path);
        command
    };
    #[cfg(not(target_os = "macos"))]
    let mut command = {
        let uri = Url::from_file_path(path).map_err(|()| "无效的本地文件路径".to_owned())?;
        let mut command = Command::new("gdbus");
        command.args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.FileManager1",
            "--object-path",
            "/org/freedesktop/FileManager1",
            "--method",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("[\"{uri}\"]"),
            "",
            "--timeout",
            "3",
        ]);
        command
    };
    let output = command.output().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}
