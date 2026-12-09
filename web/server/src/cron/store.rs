//! 定时任务存储：JSON 文件实现（与 `store/workspace.rs` 同构）。
//!
//! - 任务表 `{cron_file}`：`Vec<CronJob>`，写操作同步落盘。
//! - 运行日志 `{cron_file}.runs.json`（如 `web-cron.json.runs.json`）：
//!   `Vec<RunLogEntry>`，可见运行与自动未命中各保留最新 1000 条，单任务读取上限 200 条。
//!
//! 后续换 sqlite 时只改这两个 `load/save`，handlers/scheduler 签名不用动。

use std::path::{Path, PathBuf};
use tokio::sync::RwLock;

use super::types::{CronJob, MonitorStatus, RunLogEntry, RunTrigger};

/// 运行日志总上限 / 单任务查询上限。
pub const MAX_RUN_LOG_ENTRIES: usize = 1000;
pub const MAX_RUN_LOG_PER_JOB: usize = 200;
pub const DUPLICATE_JOB_NAME: &str = "任务名称已存在，请换一个名称";

pub struct CronStore {
    file: PathBuf,
    inner: RwLock<Vec<CronJob>>,
}

impl CronStore {
    pub fn new(file: PathBuf) -> Self {
        let initial = load_jobs(&file);
        tracing::info!("loaded {} cron jobs from {}", initial.len(), file.display());
        Self {
            file,
            inner: RwLock::new(initial),
        }
    }

    pub async fn list(&self) -> Vec<CronJob> {
        self.inner.read().await.clone()
    }

    pub async fn get(&self, id: &str) -> Option<CronJob> {
        self.inner.read().await.iter().find(|j| j.id == id).cloned()
    }

    /// 插入（调用方已填好 `id/createdAtMs/updatedAtMs/state`），同 ID 或同名拒绝。
    pub async fn insert(&self, job: CronJob) -> Result<CronJob, String> {
        let mut jobs = self.inner.write().await;
        if jobs.iter().any(|j| j.id == job.id) {
            return Err(format!("cron job {} already exists", job.id));
        }
        if has_job_name(&jobs, &job.name, None) {
            return Err(DUPLICATE_JOB_NAME.to_string());
        }
        jobs.push(job.clone());
        if let Err(err) = save_jobs(&self.file, &jobs) {
            jobs.pop();
            return Err(err);
        }
        Ok(job)
    }

    pub async fn replace(&self, mut job: CronJob) -> bool {
        let id = job.id.clone();
        match self
            .modify(&id, |current| {
                // 启动及回收运行态使用旧快照，任务名称以并发编辑后的值为准。
                job.name = current.name.clone();
                *current = job;
                true
            })
            .await
        {
            Ok(updated) => updated.is_some(),
            Err(err) => {
                tracing::warn!("failed to save cron job {id}: {err}");
                false
            }
        }
    }

    /// 持锁更新任务的部分字段，避免运行状态与用户编辑互相覆盖。
    pub async fn modify(
        &self,
        id: &str,
        update: impl FnOnce(&mut CronJob) -> bool,
    ) -> Result<Option<CronJob>, String> {
        let mut jobs = self.inner.write().await;
        let Some(pos) = jobs.iter().position(|j| j.id == id) else {
            return Ok(None);
        };
        let mut job = jobs[pos].clone();
        if update(&mut job) {
            // 历史重名任务仍可执行和修改其他字段，只有改名时才校验。
            if job.name.trim() != jobs[pos].name.trim() && has_job_name(&jobs, &job.name, Some(id))
            {
                return Err(DUPLICATE_JOB_NAME.to_string());
            }
            let old = std::mem::replace(&mut jobs[pos], job.clone());
            if let Err(err) = save_jobs(&self.file, &jobs) {
                jobs[pos] = old;
                return Err(err);
            }
        }
        Ok(Some(job))
    }

    pub async fn remove(&self, id: &str) -> bool {
        let mut jobs = self.inner.write().await;
        let Some(pos) = jobs.iter().position(|j| j.id == id) else {
            return false;
        };
        let removed = jobs.remove(pos);
        if let Err(err) = save_jobs(&self.file, &jobs) {
            jobs.insert(pos, removed);
            tracing::warn!("failed to remove cron job {id}: {err}");
            return false;
        }
        true
    }
}

fn has_job_name(jobs: &[CronJob], name: &str, excluded_id: Option<&str>) -> bool {
    let name = name.trim();
    jobs.iter()
        .any(|job| Some(job.id.as_str()) != excluded_id && job.name.trim() == name)
}

/// 读取任务表：**逐条**解析，单条字段漂移只丢那一条并留日志，绝不整表清零。
///
/// 旧实现是 `serde_json::from_slice::<Vec<CronJob>>(&bytes).unwrap_or_default()`：
/// 文件里只要出现一个不认识的字段值（例如手写 `delivery.mode:"email"`），
/// 整表解析失败 → 静默读成空表 → 下一次 `insert/replace/remove` 把空表写回盘，
/// 全部定时任务永久丢失且全程零日志。改为逐条容错 + 出错先备份原文件。
fn load_jobs(file: &Path) -> Vec<CronJob> {
    let Ok(bytes) = std::fs::read(file) else {
        return Vec::new();
    };
    let value = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(v) => v,
        Err(err) => {
            let backup = backup_corrupt(file);
            tracing::error!(
                "cron jobs {} 不是合法 JSON，本次按空表加载（原文件保持原样，备份：{}）：{err}",
                file.display(),
                backup
            );
            return Vec::new();
        }
    };
    let Some(items) = value.as_array() else {
        let backup = backup_corrupt(file);
        tracing::error!(
            "cron jobs {} 顶层不是数组，本次按空表加载（原文件保持原样，备份：{}）",
            file.display(),
            backup
        );
        return Vec::new();
    };
    let mut out: Vec<CronJob> = Vec::with_capacity(items.len());
    let mut skipped = 0usize;
    for (idx, item) in items.iter().enumerate() {
        match serde_json::from_value::<CronJob>(item.clone()) {
            Ok(job) => out.push(job),
            Err(err) => {
                skipped += 1;
                let name = item
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("<unknown>");
                tracing::error!(
                    "cron job #{idx}（{name}）字段无法识别，已跳过（其余任务正常加载）：{err}"
                );
            }
        }
    }
    if skipped > 0 {
        let backup = backup_corrupt(file);
        tracing::error!(
            "cron jobs {} 有 {skipped}/{} 条无法识别，已备份原文到 {}（后续写盘会丢弃这些条目，请据此修复或重建）",
            file.display(),
            items.len(),
            backup
        );
    }
    out
}

/// 把可能损坏/含未知字段的 JSON 原文复制一份 `.recover-<ms>.json`，返回备份路径（失败返回 "-"）。
fn backup_corrupt(file: &Path) -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let backup = file.with_extension(format!("recover-{stamp}.json"));
    match std::fs::copy(file, &backup) {
        Ok(_) => backup.display().to_string(),
        Err(err) => {
            tracing::warn!("备份 {} 失败：{err}", file.display());
            "-".to_string()
        }
    }
}

fn save_jobs(file: &Path, jobs: &[CronJob]) -> Result<(), String> {
    save_json(file, jobs)
}

fn save_json<T: serde::Serialize + ?Sized>(file: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create cron data directory {}: {e}", parent.display()))?;
    }
    let bytes =
        serde_json::to_vec_pretty(value).map_err(|e| format!("serialize cron data: {e}"))?;
    let temporary = file.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    if let Err(err) =
        std::fs::write(&temporary, bytes).and_then(|()| std::fs::rename(&temporary, file))
    {
        let _ = std::fs::remove_file(&temporary);
        return Err(format!("save cron data {}: {err}", file.display()));
    }
    Ok(())
}

pub struct RunLogStore {
    file: PathBuf,
    inner: RwLock<Vec<RunLogEntry>>,
}

impl RunLogStore {
    pub fn new(cron_file: &Path) -> Self {
        let file = runs_file_for(cron_file);
        let initial = load_runs(&file);
        tracing::info!(
            "loaded {} cron run log entries from {}",
            initial.len(),
            file.display()
        );
        Self {
            file,
            inner: RwLock::new(initial),
        }
    }

    pub async fn append(&self, entry: RunLogEntry) {
        let mut entries = self.inner.write().await;
        entries.push(entry);
        trim_run_log(&mut entries, MAX_RUN_LOG_ENTRIES);
        if let Err(err) = save_json(&self.file, entries.as_slice()) {
            tracing::warn!("failed to save cron run log: {err}");
        }
    }

    pub async fn list_for_job(&self, job_id: &str, limit: usize) -> Vec<RunLogEntry> {
        self.select_for_job(job_id, limit, true).await
    }

    pub async fn list_visible_for_job(&self, job_id: &str, limit: usize) -> Vec<RunLogEntry> {
        self.select_for_job(job_id, limit, false).await
    }

    async fn select_for_job(
        &self,
        job_id: &str,
        limit: usize,
        include_silent: bool,
    ) -> Vec<RunLogEntry> {
        let cap = limit.clamp(1, MAX_RUN_LOG_PER_JOB);
        self.inner
            .read()
            .await
            .iter()
            .rev()
            .filter(|e| e.job_id == job_id && (include_silent || !silent_scheduled_miss(e)))
            .take(cap)
            .cloned()
            .collect()
    }

    pub async fn get_run_by_id(&self, job_id: &str, run_id: &str) -> Option<RunLogEntry> {
        self.inner
            .read()
            .await
            .iter()
            .rev()
            .find(|entry| entry.job_id == job_id && entry.run_id.as_deref() == Some(run_id))
            .cloned()
    }

    pub async fn get_run(&self, job_id: &str, run_at_ms: i64) -> Option<RunLogEntry> {
        self.inner
            .read()
            .await
            .iter()
            .rev()
            .find(|entry| entry.job_id == job_id && entry.run_at_ms == run_at_ms)
            .cloned()
    }

    /// 旧任务尚未记录会话绑定时，从本任务最近一次有会话的运行恢复。
    pub async fn latest_session_for_job(&self, job_id: &str) -> Option<String> {
        let entries = self.inner.read().await;
        entries
            .iter()
            .rev()
            .filter(|entry| entry.job_id == job_id)
            .find_map(|entry| {
                entry
                    .session_id
                    .as_ref()
                    .filter(|id| !id.is_empty())
                    .cloned()
            })
    }

    /// 定时任务跑过的上游 threadId 去重集合（新→旧）。
    ///
    /// 供前端给侧栏对话打「定时」标记：`thread/list` 的 `threadSource` 目前不透出
    ///（rollout 侧 `ThreadItem` 无该字段，`local/helpers.rs` 硬编码 None），
    /// 但每轮运行的 `sessionId` 就是当时的 threadId，落盘在 `RunLogEntry.session_id`。
    pub async fn list_thread_ids(&self) -> Vec<String> {
        let entries = self.inner.read().await;
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for entry in entries.iter().rev() {
            let Some(thread_id) = entry.session_id.as_deref() else {
                continue;
            };
            if thread_id.is_empty() || !seen.insert(thread_id.to_string()) {
                continue;
            }
            out.push(thread_id.to_string());
        }
        out
    }
}

fn runs_file_for(cron_file: &Path) -> PathBuf {
    let mut s = cron_file.as_os_str().to_owned();
    s.push(".runs.json");
    PathBuf::from(s)
}

fn load_runs(file: &Path) -> Vec<RunLogEntry> {
    let Ok(bytes) = std::fs::read(file) else {
        return Vec::new();
    };
    match serde_json::from_slice::<Vec<RunLogEntry>>(&bytes) {
        Ok(list) => list,
        Err(err) => {
            // 运行日志可丢但不该静默：留日志 + 备份，避免排障时误判“从没跑过”。
            let backup = backup_corrupt(file);
            tracing::error!(
                "cron run log {} 解析失败，本次按空日志加载（原文备份：{}）：{err}",
                file.display(),
                backup
            );
            Vec::new()
        }
    }
}

fn silent_scheduled_miss(entry: &RunLogEntry) -> bool {
    entry.trigger == Some(RunTrigger::Scheduled)
        && entry.monitor_status == Some(MonitorStatus::Miss)
}

fn trim_run_log(entries: &mut Vec<RunLogEntry>, limit: usize) {
    if entries.len() <= limit {
        return;
    }
    let mut visible = limit;
    let mut silent = limit;
    // 高频监控的静默记录不能挤掉此前的告警或测试结果。
    entries.reverse();
    entries.retain(|entry| {
        let remaining = if silent_scheduled_miss(entry) {
            &mut silent
        } else {
            &mut visible
        };
        let keep = *remaining > 0;
        *remaining = remaining.saturating_sub(1);
        keep
    });
    entries.reverse();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn test_job(id: &str, name: &str) -> serde_json::Result<CronJob> {
        serde_json::from_value(json!({
            "id": id,
            "name": name,
            "enabled": false,
            "createdAtMs": 1_000,
            "updatedAtMs": 1_000,
            "schedule": {"kind": "every", "everyMs": 60_000},
            "payload": {"kind": "agentTurn", "message": "test"}
        }))
    }

    /// 单条字段损坏不能连坐整表：坏的那条跳过 + 备份原文，其余任务照常加载。
    #[tokio::test]
    async fn corrupt_job_does_not_wipe_whole_table() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cron.json");
        let good = serde_json::to_value(test_job("ok", "好任务")?)?;
        std::fs::write(
            &path,
            serde_json::to_vec(&json!([
                good.clone(),
                // `enabled` 类型写错（历史手改）→ 该条反序列化失败
                {"id": "bad", "name": "坏任务", "enabled": "yes",
                 "schedule": {"kind": "every", "everyMs": 60_000},
                 "payload": {"kind": "agentTurn", "message": "x"}}
            ]))?,
        )?;
        let jobs = load_jobs(&path);
        assert_eq!(jobs.len(), 1, "坏条目被跳过，好任务必须留下");
        assert_eq!(jobs[0].id, "ok");
        // 备份原文不能丢：便于人工修复
        let backups: Vec<_> = std::fs::read_dir(temp.path())?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains("recover-"))
            .collect();
        assert!(!backups.is_empty(), "损坏文件必须留备份: {backups:?}");
        // 关键回归：后续写盘不会把「本来就读不到」当成真相清空——好任务仍在
        let store = CronStore::new(path);
        assert_eq!(store.list().await.len(), 1);
        Ok(())
    }

    /// `delivery.mode` 出现未知取值（手写 `"email"`）时整条任务仍可反序列化。
    #[test]
    fn unknown_delivery_mode_keeps_job() -> Result<(), Box<dyn std::error::Error>> {
        let job: CronJob = serde_json::from_value(json!({
            "id": "m",
            "name": "未知模式",
            "enabled": true,
            "createdAtMs": 1_000,
            "updatedAtMs": 1_000,
            "schedule": {"kind": "every", "everyMs": 60_000},
            "payload": {"kind": "agentTurn", "message": "test"},
            "delivery": {"mode": "email", "to": "a@b.com"}
        }))?;
        assert_eq!(
            job.delivery.as_ref().map(|d| d.mode),
            Some(super::super::types::DeliveryMode::Unknown)
        );
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_job_writes_reject_duplicate_names() -> Result<(), Box<dyn std::error::Error>>
    {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cron.json");
        let store = CronStore::new(path.clone());
        let (first, second) = tokio::join!(
            store.insert(test_job("a", "行情监控")?),
            store.insert(test_job("b", " 行情监控　")?),
        );
        assert!(first.is_ok() ^ second.is_ok());
        assert!(first
            .err()
            .into_iter()
            .chain(second.err())
            .all(|error| error == DUPLICATE_JOB_NAME));
        assert_eq!(CronStore::new(path).list().await.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn duplicate_job_names_only_block_new_names() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cron.json");
        save_jobs(
            &path,
            &[
                test_job("a", " 监控")?,
                test_job("b", "监控")?,
                test_job("c", "预警")?,
            ],
        )?;
        let store = CronStore::new(path.clone());
        let same_name = store
            .modify("a", |job| {
                job.name = "监控".to_string();
                job.enabled = true;
                true
            })
            .await?;
        assert!(same_name.is_some_and(|job| job.enabled));

        let conflict = store
            .modify("c", |job| {
                job.name = "监控".to_string();
                true
            })
            .await;
        assert_eq!(conflict.err().as_deref(), Some(DUPLICATE_JOB_NAME));
        assert!(CronStore::new(path)
            .get("c")
            .await
            .is_some_and(|job| job.name == "预警"));

        let unique = store
            .modify("a", |job| {
                job.name = "新监控".to_string();
                true
            })
            .await?;
        assert!(unique.is_some_and(|job| job.name == "新监控"));
        assert!(store.replace(test_job("a", "监控")?).await);
        assert!(store.get("a").await.is_some_and(|job| job.name == "新监控"));
        assert!(store.remove("b").await);
        store.insert(test_job("d", "监控")?).await?;
        Ok(())
    }

    fn test_run(job_id: &str, run_id: &str, trigger: &str) -> serde_json::Result<RunLogEntry> {
        serde_json::from_value(json!({
            "jobId": job_id,
            "jobName": job_id,
            "runAtMs": 1_000,
            "runId": run_id,
            "trigger": trigger,
            "monitorStatus": "miss",
            "status": "ok"
        }))
    }

    #[tokio::test]
    async fn silent_runs_are_retained_without_hiding_tests(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cron.json");
        let log = RunLogStore::new(&path);
        log.append(test_run("job", "test", "test")?).await;
        log.append(test_run("job", "scheduled", "scheduled")?).await;

        let log = RunLogStore::new(&path);
        let visible = log.list_visible_for_job("job", 3).await;
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].run_id.as_deref(), Some("test"));
        assert!(log.get_run_by_id("job", "scheduled").await.is_some());
        assert!(log.get_run_by_id("other", "test").await.is_none());
        assert_eq!(log.list_for_job("job", 3).await.len(), 2);
        Ok(())
    }

    #[test]
    fn scheduled_misses_do_not_evict_visible_runs() -> serde_json::Result<()> {
        let mut entries = vec![
            test_run("job", "test", "test")?,
            test_run("job", "old", "scheduled")?,
            test_run("job", "new", "scheduled")?,
        ];
        trim_run_log(&mut entries, 1);
        let ids: Vec<_> = entries
            .iter()
            .filter_map(|run| run.run_id.as_deref())
            .collect();
        assert_eq!(ids, ["test", "new"]);
        Ok(())
    }
}
