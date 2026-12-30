//! 定时轮次写入授权。每个请求只可响应一次，授权只覆盖该轮的目标路径。

use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::Instant;
use uuid::Uuid;

use super::schedule::now_ms;

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PENDING: usize = 32;
const MAX_WRITE_PATHS: usize = 20;

#[derive(Clone, Default)]
pub struct CronApprovalHub {
    inner: Arc<Mutex<ApprovalState>>,
}

#[derive(Default)]
struct ApprovalState {
    turns: HashMap<Uuid, CronTurn>,
    pending: HashMap<Uuid, PendingApproval>,
}

struct CronTurn {
    thread_id: String,
    turn_id: Option<String>,
    released: bool,
}

struct PendingApproval {
    view: CronApprovalRequest,
    deadline: Instant,
    answer: oneshot::Sender<ApprovalDecision>,
}

pub struct CronApprovalContext<'a> {
    pub job_id: &'a str,
    pub job_name: &'a str,
    pub run_id: &'a str,
    pub thread_id: &'a str,
    pub turn_id: &'a str,
    pub cwd: &'a Path,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CronApprovalRequest {
    request_id: String,
    run_id: String,
    job_id: String,
    job_name: String,
    thread_id: String,
    turn_id: String,
    paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    expires_at_ms: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalDecision {
    Allow,
    Deny,
}

/// 跟踪待开始及正在执行的定时轮次。离开执行链路时自动清理。
pub struct CronApprovalTurn {
    hub: CronApprovalHub,
    key: Uuid,
}

impl CronApprovalTurn {
    pub fn set_turn_id(&self, turn_id: &str) {
        if let Ok(mut state) = self.hub.inner.lock() {
            if let Some(turn) = state.turns.get_mut(&self.key) {
                turn.turn_id = Some(turn_id.to_owned());
                let thread_id = turn.thread_id.clone();
                state.turns.retain(|key, turn| {
                    *key == self.key || !turn.released || turn.thread_id != thread_id
                });
            }
        }
    }

    pub fn complete(self) {
        if let Ok(mut state) = self.hub.inner.lock() {
            state.turns.remove(&self.key);
        }
    }
}

impl Drop for CronApprovalTurn {
    fn drop(&mut self) {
        if let Ok(mut state) = self.hub.inner.lock() {
            if let Some(turn) = state.turns.get_mut(&self.key) {
                if turn.turn_id.is_some() {
                    // 执行器超时离开后，上游仍可能重放该轮未完成的请求给浏览器。
                    turn.released = true;
                } else {
                    state.turns.remove(&self.key);
                }
            }
        }
    }
}

struct PendingGuard {
    hub: CronApprovalHub,
    request_id: Uuid,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.hub.inner.lock() {
            state.pending.remove(&self.request_id);
        }
    }
}

impl CronApprovalHub {
    pub fn register_turn(&self, thread_id: &str) -> CronApprovalTurn {
        let key = Uuid::new_v4();
        if let Ok(mut state) = self.inner.lock() {
            state.turns.insert(
                key,
                CronTurn {
                    thread_id: thread_id.to_owned(),
                    turn_id: None,
                    released: false,
                },
            );
        }
        CronApprovalTurn {
            hub: self.clone(),
            key,
        }
    }

    pub fn complete_turn(&self, thread_id: &str, turn_id: &str) {
        if let Ok(mut state) = self.inner.lock() {
            state.turns.retain(|_, turn| {
                turn.thread_id != thread_id || turn.turn_id.as_deref() != Some(turn_id)
            });
        }
    }

    /// 浏览器可能已订阅同一个线程，定时轮次的反向请求只由定时网关处理。
    pub fn owns_request(&self, request: &Value) -> bool {
        let Some(params) = request.get("params") else {
            return false;
        };
        let Some(thread_id) = params
            .get("threadId")
            .or_else(|| params.get("conversationId"))
            .and_then(Value::as_str)
        else {
            return false;
        };
        let turn_id = params.get("turnId").and_then(Value::as_str);
        self.inner.lock().is_ok_and(|state| {
            state.turns.values().any(|turn| {
                turn.thread_id == thread_id
                    && (turn.turn_id.is_none()
                        || (!turn.released && turn_id.is_none())
                        || turn.turn_id.as_deref() == turn_id)
            })
        })
    }

    pub async fn request(&self, context: &CronApprovalContext<'_>, params: &Value) -> Value {
        self.request_with_timeout(context, params, APPROVAL_TIMEOUT)
            .await
    }

    async fn request_with_timeout(
        &self,
        context: &CronApprovalContext<'_>,
        params: &Value,
        timeout: Duration,
    ) -> Value {
        if params.get("threadId").and_then(Value::as_str) != Some(context.thread_id)
            || params.get("turnId").and_then(Value::as_str) != Some(context.turn_id)
        {
            return deny_permissions();
        }
        let Ok(workspace) = context.cwd.canonicalize() else {
            return deny_permissions();
        };
        let Some(paths) = requested_write_paths(params, context.cwd) else {
            return deny_permissions();
        };
        let request_id = Uuid::new_v4();
        let deadline = Instant::now() + timeout;
        let (answer, decision) = oneshot::channel();
        {
            let Ok(mut state) = self.inner.lock() else {
                return deny_permissions();
            };
            state
                .pending
                .retain(|_, entry| entry.deadline > Instant::now());
            if state.pending.len() >= MAX_PENDING {
                return deny_permissions();
            }
            state.pending.insert(
                request_id,
                PendingApproval {
                    view: CronApprovalRequest {
                        request_id: request_id.to_string(),
                        run_id: context.run_id.to_owned(),
                        job_id: context.job_id.to_owned(),
                        job_name: context.job_name.to_owned(),
                        thread_id: context.thread_id.to_owned(),
                        turn_id: context.turn_id.to_owned(),
                        paths: paths.clone(),
                        reason: params
                            .get("reason")
                            .and_then(Value::as_str)
                            .map(|text| text.chars().take(400).collect()),
                        expires_at_ms: now_ms().saturating_add(timeout.as_millis() as i64),
                    },
                    deadline,
                    answer,
                },
            );
        }
        let _guard = PendingGuard {
            hub: self.clone(),
            request_id,
        };
        if !matches!(
            tokio::time::timeout_at(deadline, decision).await,
            Ok(Ok(ApprovalDecision::Allow))
        ) || context.cwd.canonicalize().ok().as_ref() != Some(&workspace)
            || requested_write_paths(params, context.cwd).as_ref() != Some(&paths)
        {
            return deny_permissions();
        }
        json!({"permissions": {"fileSystem": {"write": paths}}, "scope": "turn"})
    }

    pub fn pending(&self) -> Vec<CronApprovalRequest> {
        let Ok(mut state) = self.inner.lock() else {
            return Vec::new();
        };
        let now = Instant::now();
        state.pending.retain(|_, entry| entry.deadline > now);
        let mut views: Vec<_> = state
            .pending
            .values()
            .map(|entry| entry.view.clone())
            .collect();
        views.sort_by_key(|request| request.expires_at_ms);
        views
    }

    pub fn decide(&self, run_id: &str, request_id: Uuid, decision: ApprovalDecision) -> bool {
        let Ok(mut state) = self.inner.lock() else {
            return false;
        };
        let Some(entry) = state.pending.get(&request_id) else {
            return false;
        };
        if entry.view.run_id != run_id {
            return false;
        }
        let Some(entry) = state.pending.remove(&request_id) else {
            return false;
        };
        entry.deadline > Instant::now() && entry.answer.send(decision).is_ok()
    }
}

pub fn deny_permissions() -> Value {
    json!({"permissions": {}, "scope": "turn"})
}

/// 只准备 Windows 沙箱需要的可写根。任务真正写文件时才创建本轮子目录。
pub(super) fn prepare_cron_output_root(cwd: &Path, run_directory: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};

    let unsafe_path = || {
        Error::new(
            ErrorKind::PermissionDenied,
            "定时任务产物路径不在安全的工作空间内",
        )
    };
    if !is_local_absolute_path(cwd) {
        return Err(unsafe_path());
    }
    let metadata = fs::symlink_metadata(cwd)?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(unsafe_path());
    }
    let root = cwd.canonicalize()?;
    let mut components = run_directory
        .strip_prefix(cwd)
        .map_err(|_| unsafe_path())?
        .components();
    if !is_local_absolute_path(&root)
        || !matches!(components.next(), Some(Component::Normal(name)) if name == "cron")
        || !matches!(components.next(), Some(Component::Normal(_)))
        || !matches!(components.next(), Some(Component::Normal(_)))
        || components.next().is_some()
        || !vetted_write_path(cwd, &root, run_directory)
    {
        return Err(unsafe_path());
    }
    match fs::symlink_metadata(run_directory) {
        Ok(metadata) if !metadata.is_dir() || is_link(&metadata) => return Err(unsafe_path()),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let cron_root = root.join("cron");
    match fs::create_dir(&cron_root) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(&cron_root)?;
    if !metadata.is_dir()
        || is_link(&metadata)
        || cwd.canonicalize()? != root
        || !vetted_write_path(cwd, &root, run_directory)
    {
        return Err(unsafe_path());
    }
    Ok(())
}

pub(crate) fn requested_write_paths(params: &Value, cwd: &Path) -> Option<Vec<String>> {
    let permissions = params.get("permissions")?;
    if requested_value(permissions, "network").is_some() {
        return None;
    }
    let fs = permissions.get("fileSystem")?.as_object()?;
    let mut paths = Vec::new();
    if let Some(read) = fs.get("read").filter(|entry| !entry.is_null()) {
        if !read.as_array()?.is_empty() {
            return None;
        }
    }
    if let Some(write) = fs.get("write").filter(|entry| !entry.is_null()) {
        for path in write.as_array()? {
            paths.push(path.as_str()?);
        }
    }
    if let Some(entries) = fs.get("entries").filter(|entry| !entry.is_null()) {
        for entry in entries.as_array()? {
            if entry.get("access").and_then(Value::as_str) != Some("write")
                || entry.pointer("/path/type").and_then(Value::as_str) != Some("path")
            {
                return None;
            }
            paths.push(entry.pointer("/path/path")?.as_str()?);
        }
    }
    if paths.is_empty() || paths.len() > MAX_WRITE_PATHS {
        return None;
    }
    let root = cwd.canonicalize().ok()?;
    if !root.is_dir() || !is_local_absolute_path(&root) {
        return None;
    }
    paths.sort_unstable();
    paths.dedup();
    paths
        .into_iter()
        .map(|path| vetted_write_path(cwd, &root, Path::new(path)).then(|| path.to_owned()))
        .collect()
}

fn requested_value<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).filter(|item| !item.is_null())
}

fn vetted_write_path(cwd: &Path, root: &Path, path: &Path) -> bool {
    if !is_local_absolute_path(path) {
        return false;
    }
    let Ok(relative) = path.strip_prefix(cwd).or_else(|_| path.strip_prefix(root)) else {
        return false;
    };
    let mut parts = relative.components().peekable();
    if parts.peek().is_none() {
        return false;
    }
    let mut current = root.to_path_buf();
    let mut missing = false;
    while let Some(part) = parts.next() {
        let Component::Normal(part) = part else {
            return false;
        };
        if !valid_file_component(part) {
            return false;
        }
        current.push(part);
        if missing {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if is_link(&metadata) || (parts.peek().is_some() && !metadata.is_dir()) {
                    return false;
                }
                if !current
                    .canonicalize()
                    .is_ok_and(|resolved| resolved.starts_with(root))
                {
                    return false;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing = true,
            Err(_) => return false,
        }
    }
    current != root
}

fn is_local_absolute_path(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))
    ) {
        return false;
    }
    true
}

fn valid_file_component(component: &std::ffi::OsStr) -> bool {
    #[cfg(windows)]
    {
        let Some(name) = component.to_str() else {
            return false;
        };
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let device_number = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"));
        if name.contains(':')
            || name.ends_with(['.', ' '])
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || matches!(
                device_number,
                Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
        {
            return false;
        }
    }
    #[cfg(not(windows))]
    let _ = component;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(path: &Path) -> Value {
        json!({
            "threadId": "thread",
            "turnId": "turn",
            "permissions": {
                "network": null,
                "fileSystem": {"write": null, "entries": [
                    {"access": "write", "path": {"type": "path", "path": path}},
                ]}
            }
        })
    }

    fn context(path: &Path) -> CronApprovalContext<'_> {
        CronApprovalContext {
            job_id: "job",
            job_name: "每日简报",
            run_id: "run",
            thread_id: "thread",
            turn_id: "turn",
            cwd: path,
        }
    }

    #[test]
    fn exact_local_path_required() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let output = workspace.path().join("pending").join("report.md");
        let path = output.to_string_lossy().into_owned();
        let mut request = params(&output);
        assert_eq!(
            requested_write_paths(&request, workspace.path()),
            Some(vec![path])
        );
        assert!(requested_write_paths(&params(workspace.path()), workspace.path()).is_none());
        assert!(requested_write_paths(
            &params(&workspace.path().join("missing").join("..").join("other.md")),
            workspace.path()
        )
        .is_none());
        assert!(
            requested_write_paths(&params(Path::new("relative.md")), workspace.path()).is_none()
        );
        assert!(requested_write_paths(
            &params(workspace.path().parent().unwrap_or(Path::new("/"))),
            workspace.path()
        )
        .is_none());
        request["permissions"]["network"] = json!({"enabled": true});
        assert!(requested_write_paths(&request, workspace.path()).is_none());
        request["permissions"]["network"] = Value::Null;
        request["permissions"]["fileSystem"]["entries"][0]["access"] = json!("read");
        assert!(requested_write_paths(&request, workspace.path()).is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_targets() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        let alias = workspace.path().join("alias");
        std::os::unix::fs::symlink(elsewhere.path(), &alias)?;
        assert!(
            requested_write_paths(&params(&alias.join("report.md")), workspace.path()).is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn decision_is_scoped_to_one_request_and_turn() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = tempfile::tempdir()?;
        let output = workspace.path().join("report.md");
        let request = params(&output);
        let hub = CronApprovalHub::default();
        let run = context(workspace.path());
        let answer = async {
            let entries = hub.pending();
            let [entry] = entries.as_slice() else {
                return Err(std::io::Error::other("missing approval"));
            };
            let id = Uuid::parse_str(&entry.request_id).map_err(std::io::Error::other)?;
            assert!(!hub.decide("unrelated-run", id, ApprovalDecision::Allow));
            assert!(hub.decide("run", id, ApprovalDecision::Allow));
            assert!(!hub.decide("run", id, ApprovalDecision::Allow));
            Ok(())
        };
        let (result, answered) = tokio::join!(hub.request(&run, &request), answer);
        answered?;
        assert_eq!(
            result,
            json!({"permissions": {"fileSystem": {"write": [output]}}, "scope": "turn"})
        );
        assert!(hub.pending().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn unanswered_and_mismatched_requests_cannot_grant() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let hub = CronApprovalHub::default();
        let run = context(workspace.path());
        let mut request = params(&workspace.path().join("report.md"));
        assert_eq!(
            hub.request_with_timeout(&run, &request, Duration::from_millis(5))
                .await,
            deny_permissions()
        );
        assert!(hub.pending().is_empty());
        request["turnId"] = json!("wrong-turn");
        assert_eq!(hub.request(&run, &request).await, deny_permissions());
        Ok(())
    }

    #[test]
    fn prepares_only_cron_root_and_rejects_invalid_run_paths() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let root = workspace.path().join("cron");
        let task = root.join("任务_汇总");
        let run_directory = task.join("example-run");
        let outside_cron = workspace.path().join("other").join("task").join("run");
        assert!(prepare_cron_output_root(workspace.path(), &outside_cron).is_err());
        assert!(!root.exists());
        prepare_cron_output_root(workspace.path(), &run_directory)?;
        assert!(root.is_dir());
        assert!(
            !task.exists(),
            "an execution without artifacts leaves no run directories"
        );
        fs::create_dir(&task)?;
        fs::write(&run_directory, b"not a directory")?;
        assert!(prepare_cron_output_root(workspace.path(), &run_directory).is_err());
        assert_eq!(fs::read(&run_directory)?, b"not a directory");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn cron_output_root_rejects_redirected_directories() -> std::io::Result<()> {
        let workspace = tempfile::tempdir()?;
        let elsewhere = tempfile::tempdir()?;
        let root = workspace.path().join("cron");
        let task = root.join("task");
        std::os::unix::fs::symlink(elsewhere.path(), &root)?;
        assert!(prepare_cron_output_root(workspace.path(), &task.join("run")).is_err());
        fs::remove_file(&root)?;
        fs::create_dir(&root)?;
        std::os::unix::fs::symlink(elsewhere.path(), &task)?;
        assert!(prepare_cron_output_root(workspace.path(), &task.join("run")).is_err());
        assert!(fs::read_dir(elsewhere.path())?.next().is_none());
        Ok(())
    }
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Windows junctions and other reparse points can redirect later writes.
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}
