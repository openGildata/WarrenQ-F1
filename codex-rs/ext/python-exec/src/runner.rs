//! Python 脚本直执：解释器发现 + argv 直启子进程（不经 shell）。
//!
//! 口径与 `JY-Compute` 的 `coderun.rs` 对齐，但不依赖 JY 缓存：代码直接
//! 传正文、落临时文件后以 argv 方式拉起，cwd 为工作区，并注入 UTF-8 与
//! PATH/PYTHONPATH。失败一律回结构化错误，由工具层翻成模型可读文案。

use std::ffi::OsString;
use std::fmt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use tokio::process::Command;

/// 回给模型的 stdout 预算（字节），超出截断并提示。
pub const MAX_STDOUT_BYTES: usize = 16_000;
/// 回给模型的 stderr 预算（字节）。
pub const MAX_STDERR_BYTES: usize = 8_000;
/// 脚本正文上限（字符；防误传整仓文件内容一类失控输入）。
pub const MAX_CODE_CHARS: usize = 100_000;
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const MIN_TIMEOUT_SECS: u64 = 5;
pub const MAX_TIMEOUT_SECS: u64 = 180;

/// 一次执行的成功结果（脚本非 0 退出也算成功执行，由 `exit_code` 表达）。
#[derive(Debug, Clone)]
pub struct RunOutcome {
    /// 解释器展示名（解析到的可执行文件路径，拿不到时为候选名本身）。
    pub python_label: String,
    /// 解释器版本首行（如 `Python 3.12.10`）。
    pub version: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
}

/// 执行层错误（翻成模型可读文案在工具层）。
#[derive(Debug, Clone)]
pub enum RunError {
    /// 所有候选解释器都不可用。
    PythonNotFound,
    /// 代码被拒（空/过长/命中危险模式），括号里是原因。
    Refused(String),
    /// 起进程或写临时脚本失败。
    Spawn(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PythonNotFound => f.write_str("PYTHON_NOT_FOUND"),
            Self::Refused(reason) => write!(f, "refused: {reason}"),
            Self::Spawn(detail) => write!(f, "spawn failed: {detail}"),
        }
    }
}

impl std::error::Error for RunError {}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// 在工作区 cwd 下直执一段 Python 代码。
pub async fn run_python(code: &str, timeout_secs: u64, cwd: &Path) -> Result<RunOutcome, RunError> {
    let started = Instant::now();
    let timeout_secs = timeout_secs.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    if code.trim().is_empty() {
        return Err(RunError::Refused(
            "code is required（python_exec 需要非空的代码正文）".to_string(),
        ));
    }
    if code.chars().count() > MAX_CODE_CHARS {
        return Err(RunError::Refused(format!(
            "code too long (>{MAX_CODE_CHARS} chars)，请拆分脚本或先写文件再分段运行"
        )));
    }
    if let Some(pattern) = danger_pattern(code) {
        return Err(RunError::Refused(format!(
            "危险模式（命中 \"{pattern}\"），python_exec 不执行破坏性脚本"
        )));
    }
    let Some(python) = resolve_python().await else {
        return Err(RunError::PythonNotFound);
    };

    let dir =
        create_work_dir().map_err(|err| RunError::Spawn(format!("work dir failed: {err}")))?;
    let outcome = run_in_dir(&python, &dir, code, timeout_secs, cwd, started).await;
    let _ = std::fs::remove_dir_all(&dir);
    outcome
}

async fn run_in_dir(
    python: &ResolvedPython,
    dir: &Path,
    code: &str,
    timeout_secs: u64,
    cwd: &Path,
    started: Instant,
) -> Result<RunOutcome, RunError> {
    let script = dir.join("user_code.py");
    std::fs::write(&script, code)
        .map_err(|err| RunError::Spawn(format!("write script failed: {err}")))?;

    let mut cmd = base_command(&python.program);
    cmd.arg(&script)
        .current_dir(cwd)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1");
    // 注入 PATH（解释器目录最靠前）与 PYTHONPATH（工作区最靠前，保证能 import 本地模块）。
    if let Some(executable) = &python.executable
        && let Some(parent) = executable.parent()
    {
        apply_prepend(&mut cmd, "PATH", parent);
    }
    apply_prepend(&mut cmd, "PYTHONPATH", cwd);

    let child = cmd
        .spawn()
        .map_err(|err| RunError::Spawn(format!("spawn {} failed: {err}", python.program)))?;
    let output =
        match tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait_with_output())
            .await
        {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                return Err(RunError::Spawn(format!("wait failed: {err}")));
            }
            Err(_) => {
                // future 被 drop 后 kill_on_drop 已终止子进程；输出尚未读出，记为超时空结果。
                return Ok(RunOutcome {
                    python_label: python.label(),
                    version: python.version.clone(),
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                    timed_out: true,
                    duration_ms: elapsed_ms(started),
                });
            }
        };

    let (stdout, stdout_truncated) =
        truncate_bytes(&String::from_utf8_lossy(&output.stdout), MAX_STDOUT_BYTES);
    let (stderr, stderr_truncated) =
        truncate_bytes(&String::from_utf8_lossy(&output.stderr), MAX_STDERR_BYTES);
    Ok(RunOutcome {
        python_label: python.label(),
        version: python.version.clone(),
        exit_code: output.status.code(),
        stdout,
        stderr,
        stdout_truncated,
        stderr_truncated,
        timed_out: false,
        duration_ms: elapsed_ms(started),
    })
}

/// 把 `value` 前置到环境变量 `key` 的路径列表（`PATH`/`PYTHONPATH` 同形）。
fn apply_prepend(cmd: &mut Command, key: &str, value: &Path) {
    let separator = path_list_separator();
    let mut merged = OsString::from(value.as_os_str());
    if let Some(existing) = std::env::var_os(key)
        && !existing.is_empty()
    {
        merged.push(separator.to_string());
        merged.push(existing);
    }
    cmd.env(key, merged);
}

fn path_list_separator() -> char {
    if cfg!(windows) { ';' } else { ':' }
}

fn base_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn truncate_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut cut = max_bytes;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    (
        format!(
            "{}\n…（已截断，完整输出请在脚本里聚合后只 print 关键结果）",
            &text[..cut]
        ),
        true,
    )
}

fn create_work_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("pyexec_{}_{}", std::process::id(), rand_token(6)));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn rand_token(len: usize) -> String {
    use std::time::SystemTime;
    use std::time::UNIX_EPOCH;

    static SEQ: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);
    const CHARS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos ^ SEQ.fetch_add(0x2545_f491_4f6c_dd1d, Ordering::Relaxed);
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        out.push(CHARS[(value >> 33) as usize % 36] as char);
        value = value.wrapping_mul(6364136223846793005);
    }
    out
}

/// 危险模式粗筛（与 JY-Compute 同表；不是安全沙箱，只挡模型误写的破坏性脚本）。
fn danger_pattern(code: &str) -> Option<&'static str> {
    const PATTERNS: &[&str] = &[
        "rm -rf /",
        "rm -rf ~",
        "rm -rf *",
        ":(){",
        "del /s",
        "del /f",
        "rmdir /s",
        "format c:",
        "mkfs",
        "diskpart",
        "remove-item -recurse",
        "> /dev/sd",
        "shutdown -",
    ];
    let lower = code.to_ascii_lowercase();
    PATTERNS.iter().find(|p| lower.contains(**p)).copied()
}

// ---------------------------------------------------------------------------
// 解释器发现（与 JY-Compute 同口径）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ResolvedPython {
    program: String,
    executable: Option<PathBuf>,
    version: String,
}

impl ResolvedPython {
    fn label(&self) -> String {
        match &self.executable {
            Some(path) => path.display().to_string(),
            None => self.program.clone(),
        }
    }
}

fn python_candidates() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(value) = std::env::var("JY_PYTHON") {
        let trimmed = value.trim().to_string();
        if !trimmed.is_empty() {
            candidates.push(trimmed);
        }
    }
    candidates.push("python".to_string());
    candidates.push("python3".to_string());
    candidates
}

/// python：`JY_PYTHON` 显式指定 > `python` > `python3`（逐个 `--version` 验活）
/// > 安装包同目录内置便携 Python（`tools/python/python.exe`，干净机兜底）。
async fn resolve_python() -> Option<ResolvedPython> {
    for candidate in python_candidates() {
        if let Some(version) = probe_version(&candidate).await {
            let executable = resolve_executable(&candidate).await;
            return Some(ResolvedPython {
                program: candidate,
                executable,
                version,
            });
        }
    }
    if let Some(path) = bundled_python_candidate() {
        let program = path.to_string_lossy().to_string();
        if let Some(version) = probe_version(&program).await {
            return Some(ResolvedPython {
                program,
                executable: Some(path),
                version,
            });
        }
    }
    None
}

async fn probe_version(program: &str) -> Option<String> {
    let output = run_capture(program, &["--version"]).await?;
    if !output.status.success() {
        return None;
    }
    let mut text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if text.is_empty() {
        text = String::from_utf8_lossy(&output.stderr).trim().to_string();
    }
    let first_line = text.lines().next().map(str::trim).unwrap_or("").to_string();
    (!first_line.is_empty()).then_some(first_line)
}

async fn resolve_executable(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    let output = run_capture(program, &["-c", "import sys; print(sys.executable)"]).await?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!text.is_empty()).then(|| PathBuf::from(text))
}

async fn run_capture(program: &str, args: &[&str]) -> Option<std::process::Output> {
    let mut cmd = base_command(program);
    cmd.args(args);
    let child = cmd.spawn().ok()?;
    match tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await {
        Ok(Ok(output)) => Some(output),
        _ => None,
    }
}

/// 内置便携 Python 的预期位置：当前可执行文件同目录下 `tools/python/python.exe`
/// （安装包 resources 落点与桌面壳/staging 镜像的目标一致）。
fn bundled_python_candidate_from_exe_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("tools").join("python").join("python.exe")
}

fn bundled_python_candidate() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let candidate = bundled_python_candidate_from_exe_dir(&exe_dir);
    candidate.is_file().then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn danger_patterns_are_refused() {
        assert_eq!(
            danger_pattern("rm -rf / --no-preserve-root"),
            Some("rm -rf /")
        );
        assert_eq!(danger_pattern("DEL /S C:\\Windows"), Some("del /s"));
        assert!(danger_pattern("import pandas as pd\nprint('ok')").is_none());
        assert!(danger_pattern("print('中文输出')").is_none());
    }

    #[test]
    fn truncate_respects_char_boundary() {
        let text = "中".repeat(100);
        let (out, truncated) = truncate_bytes(&text, 10);
        assert!(truncated);
        assert!(out.starts_with("中中中"));
        let (full, truncated) = truncate_bytes("short", 100);
        assert!(!truncated);
        assert_eq!(full, "short");
    }

    #[cfg(windows)]
    #[test]
    fn bundled_python_candidate_lives_under_exe_tools_python() {
        let candidate = bundled_python_candidate_from_exe_dir(Path::new(r"C:\app"));
        assert_eq!(
            candidate,
            Path::new(r"C:\app\tools\python\python.exe").to_path_buf()
        );
    }

    #[tokio::test]
    async fn runs_hello_python() {
        if resolve_python().await.is_none() {
            return;
        }
        let outcome = run_python("print('hello-pyexec')", 60, &std::env::temp_dir())
            .await
            .expect("run should succeed");
        assert_eq!(outcome.exit_code, Some(0));
        assert!(
            outcome.stdout.contains("hello-pyexec"),
            "{}",
            outcome.stdout
        );
        assert!(!outcome.version.is_empty());
    }

    #[tokio::test]
    async fn nonzero_exit_is_reported_not_failed() {
        if resolve_python().await.is_none() {
            return;
        }
        let outcome = run_python(
            "import sys; print('to-err', file=sys.stderr); sys.exit(3)",
            60,
            &std::env::temp_dir(),
        )
        .await
        .expect("run should succeed");
        assert_eq!(outcome.exit_code, Some(3));
        assert!(outcome.stderr.contains("to-err"), "{}", outcome.stderr);
    }

    #[tokio::test]
    async fn timeout_kills_long_script() {
        if resolve_python().await.is_none() {
            return;
        }
        let outcome = run_python("import time; time.sleep(30)", 5, &std::env::temp_dir())
            .await
            .expect("run should return timeout outcome");
        assert!(outcome.timed_out);
        assert_eq!(outcome.exit_code, None);
    }
}
