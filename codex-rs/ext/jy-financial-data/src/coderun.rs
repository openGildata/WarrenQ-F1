//! JY-Compute 脚本执行：`lang=python|bash` 起子进程，在 `tmpdir/jy_code_*` 里隔离跑。
//!
//! 口径（与线上 jy_compute 对齐，模型已熟悉这套变量名，勿改）：
//! - 数据经文件传入：统一 spill store 的表格文件 `{header,rows,meta}` 直通
//!   （`$JY_SRC` 指向它），或回退临时 `hot.json` + `hot.tsv`（`\t` 分隔，单元格内换行/制表符替空格）；
//! - python 前置 shim 注入 `HOT / ROWS / _JY_META / jy_col() / jy_num() / jy_dicts() / jy_print()`；
//! - bash 导出 `$JY_SRC / $JY_TSV / $JY_HOT / $JY_WORK / $JY_PY` 并在脚本头 `export` + `cd`
//!   （Windows Git Bash 不透传父进程 env，必须写进脚本）；
//! - 超时 5-180s（默认 60，到点 kill）；代码 ≤6000 字、stdout ≤20000 **字节**截断；危险模式直接拒绝；
//! - 找不到 python 不静默降级：回 `PYTHON_NOT_FOUND` + 改用结构化提示以外的建议（`lang="bash"`）。

use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

/// 回给模型的 stdout 预算，**按字节**（超出截断并提示）。
///
/// 与 [`crate::output::JY_OUTPUT_TOKEN_LIMIT`] 配套：20,000 字节正文 + header 行仍在
/// core 的 24,000 字节天花板以内；按字节算才对得上 core 的 `byte_budget()` 口径
/// （按字符算的中文 6,000 字其实是 18,000 字节，会被截成两半）。
pub const MAX_OUTPUT_BYTES: usize = 20_000;
/// 脚本正文上限（字符；代码不进模型上下文，只是输入大小闸）。
pub const MAX_CODE_CHARS: usize = 6000;
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;
pub const MIN_TIMEOUT_SECS: u64 = 5;
pub const MAX_TIMEOUT_SECS: u64 = 180;

/// 单次脚本执行的输入。
pub struct CodeInput<'a> {
    pub lang: &'a str,
    pub code: &'a str,
    pub header: &'a [String],
    pub rows: &'a [Vec<String>],
    /// 传给脚本的元信息（cacheId / tool / query / rowCount / columns）。
    pub meta: serde_json::Value,
    pub timeout_secs: u64,
    /// Store payload file to read directly (`{header,rows,meta}` JSON).
    /// `None` falls back to writing `hot.json`/`hot.tsv` into the work dir.
    pub source_json: Option<&'a Path>,
    /// Companion TSV sidecar for `source_json`; derived from the JSON path
    /// stem when omitted.
    pub source_tsv: Option<&'a Path>,
}

/// 单次脚本执行的结果。
pub struct CodeOutcome {
    pub ok: bool,
    pub stdout: String,
    /// Unclipped stdout; `stdout` is the clipped model-facing prefix.
    pub full_stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub truncated: bool,
    /// 失败原因（`PYTHON_NOT_FOUND` / `timeout after 60s` / `refused: ...` / `python exit 1: ...`）。
    pub error: Option<String>,
}

impl CodeOutcome {
    fn err(_lang: &str, started: Instant, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            stdout: String::new(),
            full_stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
            duration_ms: elapsed_ms(started),
            truncated: false,
            error: Some(message.into()),
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn normalize_lang(lang: &str) -> String {
    let lower = lang.trim().to_ascii_lowercase();
    if lower.is_empty() {
        "python".to_string()
    } else {
        lower
    }
}

/// 跑一段脚本。失败一律回 `CodeOutcome { ok: false, error: Some(..) }`，不 panic、不上抛。
pub async fn run_code(input: CodeInput<'_>) -> CodeOutcome {
    let started = Instant::now();
    let lang = normalize_lang(input.lang);
    let timeout_secs = input.timeout_secs.clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);

    if input.code.trim().is_empty() {
        return CodeOutcome::err(
            &lang,
            started,
            "code is required when action=run (lang=python|bash)",
        );
    }
    if input.code.chars().count() > MAX_CODE_CHARS {
        return CodeOutcome::err(
            &lang,
            started,
            format!("code too long (>{MAX_CODE_CHARS} chars)，请在脚本里先聚合、只 print 关键结果"),
        );
    }
    if let Some(pattern) = danger_pattern(input.code) {
        return CodeOutcome::err(
            &lang,
            started,
            format!("refused: 危险模式（命中 \"{pattern}\"），JY-Compute 不执行破坏性脚本"),
        );
    }

    let dir = match create_work_dir() {
        Ok(dir) => dir,
        Err(err) => {
            return CodeOutcome::err(&lang, started, format!("work dir failed: {err}"));
        }
    };
    let outcome = match lang.as_str() {
        "bash" => run_bash(&dir, &input, timeout_secs, started).await,
        "python" => run_python(&dir, &input, timeout_secs, started).await,
        other => CodeOutcome::err(
            &lang,
            started,
            format!("unsupported lang \"{other}\" (use python|bash)"),
        ),
    };
    let _ = std::fs::remove_dir_all(&dir);
    outcome
}

fn create_work_dir() -> std::io::Result<PathBuf> {
    let dir =
        std::env::temp_dir().join(format!("jy_code_{}_{}", std::process::id(), rand_token(6)));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn rand_token(len: usize) -> String {
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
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
        value = value
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let idx = usize::try_from((value >> 33) % 36).unwrap_or(0);
        if let Some(ch) = CHARS.get(idx) {
            out.push(char::from(*ch));
        }
    }
    out
}

fn write_hot(dir: &Path, input: &CodeInput<'_>) -> std::io::Result<()> {
    let hot = serde_json::json!({
        "header": input.header,
        "rows": input.rows,
        "meta": input.meta,
    });
    std::fs::write(dir.join("hot.json"), hot.to_string())?;
    std::fs::write(dir.join("hot.tsv"), tsv(input.header, input.rows))?;
    Ok(())
}

pub(crate) fn tsv(header: &[String], rows: &[Vec<String>]) -> String {
    let mut out = String::new();
    out.push_str(
        &header
            .iter()
            .map(|cell| clean_cell(cell))
            .collect::<Vec<_>>()
            .join("\t"),
    );
    out.push('\n');
    for row in rows {
        out.push_str(
            &row.iter()
                .map(|cell| clean_cell(cell))
                .collect::<Vec<_>>()
                .join("\t"),
        );
        out.push('\n');
    }
    out
}

/// TSV 单元格内不能有制表符/换行（awk `-F"\t"` 会被切坏）。
fn clean_cell(cell: &str) -> String {
    cell.chars()
        .map(|c| {
            if c == '\t' || c == '\n' || c == '\r' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn source_json_path(dir: &Path, input: &CodeInput<'_>) -> PathBuf {
    input
        .source_json
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.join("hot.json"))
}

fn source_tsv_path(dir: &Path, input: &CodeInput<'_>) -> PathBuf {
    if let Some(path) = input.source_tsv {
        return path.to_path_buf();
    }
    if let Some(json) = input.source_json {
        return json.with_extension("tsv");
    }
    dir.join("hot.tsv")
}

async fn run_python(
    dir: &Path,
    input: &CodeInput<'_>,
    timeout_secs: u64,
    started: Instant,
) -> CodeOutcome {
    let lang = "python";
    let Some(python) = probe_python().await else {
        return CodeOutcome::err(lang, started, PYTHON_NOT_FOUND);
    };
    if input.source_json.is_none()
        && let Err(err) = write_hot(dir, input)
    {
        return CodeOutcome::err(lang, started, format!("write hot data failed: {err}"));
    }
    let source_json = source_json_path(dir, input);
    let source_tsv = source_tsv_path(dir, input);
    let script = dir.join("user_code.py");
    let mut body = String::with_capacity(PY_SHIM.len() + input.code.len() + 64);
    body.push_str(PY_SHIM);
    body.push_str(input.code);
    if let Err(err) = std::fs::write(&script, body) {
        return CodeOutcome::err(lang, started, format!("write script failed: {err}"));
    }

    let mut cmd = base_command(&python);
    cmd.arg("user_code.py")
        .current_dir(dir)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("JY_DIR", dir.as_os_str())
        .env("JY_WORK", dir.as_os_str())
        .env("JY_SRC", source_json.as_os_str())
        .env("JY_TSV", source_tsv.as_os_str());
    run_child(cmd, lang, timeout_secs, started).await
}

async fn run_bash(
    dir: &Path,
    input: &CodeInput<'_>,
    timeout_secs: u64,
    started: Instant,
) -> CodeOutcome {
    let lang = "bash";
    let Some((bash, kind)) = probe_bash().await else {
        return CodeOutcome::err(lang, started, BASH_NOT_FOUND);
    };
    if input.source_json.is_none()
        && let Err(err) = write_hot(dir, input)
    {
        return CodeOutcome::err(lang, started, format!("write hot data failed: {err}"));
    }
    let hot_json = bash_path(&source_json_path(dir, input), kind);
    let hot_tsv = bash_path(&source_tsv_path(dir, input), kind);
    let work = bash_path(dir, kind);
    let python = probe_python().await.unwrap_or_else(|| "python".to_string());

    let script = dir.join("user_code.sh");
    let mut body = String::new();
    // 不能用 spawn 的 env 穿透（Windows Git Bash / WSL stub 会丢），所以写进脚本头。
    body.push_str("#!/usr/bin/env bash\n");
    body.push_str(&format!("export JY_SRC={}\n", sh_quote(&hot_json)));
    body.push_str(&format!("export JY_TSV={}\n", sh_quote(&hot_tsv)));
    body.push_str(&format!(
        "export JY_HOT={}\n",
        sh_quote(&input.header.join("\t"))
    ));
    body.push_str(&format!("export JY_WORK={}\n", sh_quote(&work)));
    body.push_str(&format!("export JY_DIR={}\n", sh_quote(&work)));
    body.push_str(&format!("export JY_PY={}\n", sh_quote(&python)));
    body.push_str("export PYTHONIOENCODING=utf-8\n");
    body.push_str("export PYTHONUTF8=1\n");
    body.push_str("cd \"$JY_WORK\" || exit 1\n");
    body.push_str(input.code);
    if let Err(err) = std::fs::write(&script, body) {
        return CodeOutcome::err(lang, started, format!("write script failed: {err}"));
    }

    let mut cmd = base_command(&bash);
    cmd.arg("user_code.sh")
        .current_dir(dir)
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("JY_DIR", dir.as_os_str())
        .env("JY_WORK", dir.as_os_str())
        .env("JY_SRC", hot_json.as_str())
        .env("JY_TSV", hot_tsv.as_str())
        .env("JY_HOT", input.header.join("\t"))
        .env("JY_PY", python.as_str());
    run_child(cmd, lang, timeout_secs, started).await
}

/// 起子进程并等结果：超时 kill（`kill_on_drop`），输出按预算截断。
async fn run_child(
    mut cmd: tokio::process::Command,
    lang: &str,
    timeout_secs: u64,
    started: Instant,
) -> CodeOutcome {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return CodeOutcome::err(lang, started, format!("{lang} spawn failed: {err}"));
        }
    };
    let timeout = Duration::from_secs(timeout_secs);
    let output = match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => {
            return CodeOutcome::err(lang, started, format!("{lang} wait failed: {err}"));
        }
        Err(_) => {
            // child 在 timeout 分支被 drop → kill_on_drop 收尾。
            return CodeOutcome::err(
                lang,
                started,
                format!("timeout after {timeout_secs}s（脚本被终止；请缩小数据范围或先聚合）"),
            );
        }
    };
    let raw_stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let raw_stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let (stdout, truncated) = clip_bytes(&raw_stdout, MAX_OUTPUT_BYTES);
    let (stderr, _) = clip_bytes(&raw_stderr, MAX_OUTPUT_BYTES / 4);
    let exit_code = output.status.code();
    let ok = output.status.success();
    let error = if ok {
        None
    } else {
        let first_line = stderr.lines().next().unwrap_or("").trim().to_string();
        Some(match exit_code {
            Some(code) => format!("{lang} exit {code}: {first_line}"),
            None => format!("{lang} terminated by signal: {first_line}"),
        })
    };
    CodeOutcome {
        ok,
        stdout,
        full_stdout: raw_stdout,
        stderr,
        exit_code,
        duration_ms: elapsed_ms(started),
        truncated,
        error,
    }
}

/// 起子进程的基础命令（Windows 下走 `codex-utils-process` 免弹控制台）。
fn base_command(program: &str) -> tokio::process::Command {
    let mut std_cmd = codex_utils_process::background_command(program);
    std_cmd.stdin(Stdio::null());
    tokio::process::Command::from(std_cmd)
}

const PYTHON_NOT_FOUND: &str = "PYTHON_NOT_FOUND: 本机 PATH 与内置目录里都找不到 python/python3；请改用 lang=\"bash\"（$JY_TSV/$JY_SRC 同样带全量数据），或告知用户安装 Python 后重试。";
const BASH_NOT_FOUND: &str = "BASH_NOT_FOUND: 本机找不到可用的 bash（未发现 Git Bash）；请改用 lang=\"python\"，或告知用户安装 Git Bash 后重试。";

/// 按**字节**裁（对得上 core 的 `TruncationPolicy::byte_budget`），不切断 UTF-8 字符。
fn clip_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut out = String::with_capacity(max_bytes + 32);
    let mut used = 0usize;
    for ch in text.chars() {
        let len = ch.len_utf8();
        if used + len > max_bytes {
            break;
        }
        used += len;
        out.push(ch);
    }
    out.push_str("\n…[truncated]");
    (out, true)
}

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// 危险模式粗筛（不是安全沙箱，只挡模型误写的破坏性脚本）。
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
// 运行时探测
// ---------------------------------------------------------------------------

/// python：`JY_PYTHON` 显式指定 > `python` > `python3`（逐个 `--version` 验活）
/// > 安装包同目录内置便携 Python（`tools/python/python.exe`，干净机兜底）。
async fn probe_python() -> Option<String> {
    if let Ok(value) = std::env::var("JY_PYTHON") {
        let trimmed = value.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    for candidate in ["python", "python3"] {
        if command_works(candidate, &["--version"]).await {
            return Some(candidate.to_string());
        }
    }
    if let Some(path) = bundled_python_candidate() {
        let candidate = path.to_string_lossy().to_string();
        if command_works(&candidate, &["--version"]).await {
            return Some(candidate);
        }
    }
    None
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

async fn command_works(program: &str, args: &[&str]) -> bool {
    let mut cmd = base_command(program);
    cmd.args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(child) = cmd.spawn() else {
        return false;
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await,
        Ok(Ok(output)) if output.status.success()
    )
}

/// bash 的形态（决定路径怎么给）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BashKind {
    /// Linux/macOS 原生 bash：路径原样。
    Posix,
    /// Git Bash（MSYS/MINGW）：`C:/...` 可用。
    Msys,
    /// WSL 的 bash：需要 `/mnt/c/...`。
    Wsl,
}

/// bash：`JY_BASH` 显式指定 > Windows 固定 Git Bash 路径 > PATH 里的 `bash`。
/// 必须用 `bash -c "echo jy-ok"` 验活——WindowsApps 的 WSL stub 会卡住，不能只看 `--version`。
async fn probe_bash() -> Option<(String, BashKind)> {
    if let Ok(value) = std::env::var("JY_BASH") {
        let trimmed = value.trim().to_string();
        if !trimmed.is_empty() {
            let kind = bash_kind(&trimmed).await;
            return Some((trimmed, kind));
        }
    }
    let mut candidates: Vec<String> = Vec::new();
    #[cfg(windows)]
    {
        candidates.push(r"C:\Program Files\Git\bin\bash.exe".to_string());
        candidates.push(r"C:\Program Files\Git\usr\bin\bash.exe".to_string());
        candidates.push(r"C:\Program Files (x86)\Git\bin\bash.exe".to_string());
    }
    candidates.push("bash".to_string());
    for candidate in candidates {
        if !bash_works(&candidate).await {
            continue;
        }
        let kind = bash_kind(&candidate).await;
        return Some((candidate, kind));
    }
    None
}

async fn bash_works(program: &str) -> bool {
    let mut cmd = base_command(program);
    cmd.args(["-c", "echo jy-ok"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(child) = cmd.spawn() else {
        return false;
    };
    match tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await {
        Ok(Ok(output)) => {
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("jy-ok")
        }
        _ => false,
    }
}

async fn bash_kind(program: &str) -> BashKind {
    let mut cmd = base_command(program);
    cmd.args(["-c", "uname -s"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(child) = cmd.spawn() else {
        return BashKind::Posix;
    };
    let Ok(Ok(output)) =
        tokio::time::timeout(Duration::from_secs(10), child.wait_with_output()).await
    else {
        return BashKind::Posix;
    };
    let uname = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    if uname.contains("mingw") || uname.contains("msys") || uname.contains("cygwin") {
        BashKind::Msys
    } else if cfg!(windows) {
        BashKind::Wsl
    } else {
        BashKind::Posix
    }
}

/// 把本机路径换成 bash 认的写法。
fn bash_path(path: &Path, kind: BashKind) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    match kind {
        BashKind::Posix | BashKind::Msys => raw,
        BashKind::Wsl => wsl_path(&raw),
    }
}

/// `C:/a/b` → `/mnt/c/a/b`；其它原样。
fn wsl_path(posix_like: &str) -> String {
    let bytes = posix_like.as_bytes();
    if bytes.len() > 2 && bytes[1] == b':' && posix_like.as_bytes()[0].is_ascii_alphabetic() {
        let drive = posix_like
            .chars()
            .next()
            .unwrap_or('c')
            .to_ascii_lowercase();
        format!("/mnt/{drive}{}", &posix_like[2..])
    } else {
        posix_like.to_string()
    }
}

/// python 前置 shim：注入 HOT/ROWS/_JY_META 与 jy_col/jy_num/jy_dicts/jy_print。
const PY_SHIM: &str = r#"import json, math, statistics, csv, re, os, datetime

_JY_DIR = os.environ.get('JY_DIR') or os.path.dirname(os.path.abspath(__file__))
_JY_SRC = os.environ.get('JY_SRC')
with open(_JY_SRC or os.path.join(_JY_DIR, 'hot.json'), 'r', encoding='utf-8') as _f:
    _d = json.load(_f)
HOT = _d.get('header', [])
ROWS = _d.get('rows', [])
_JY_META = _d.get('meta', {})


def jy_col(name):
    # 先精确，再包含（双向），都 miss 返回 -1
    if name in HOT:
        return HOT.index(name)
    n = str(name).strip().lower()
    if n:
        for i, h in enumerate(HOT):
            hl = str(h).strip().lower()
            if n in hl or hl in n:
                return i
    return -1


def jy_num(v, unit=''):
    # 单元格转 float：去千分位；亿/万亿/万换算；(12.3) 视为负；空、-、--、N/A 返回 None
    if v is None:
        return None
    s = str(v).strip().replace(',', '').replace(' ', '')
    if s in ('', '-', '--', 'N/A', 'n/a', 'None', 'null'):
        return None
    neg = False
    if s.startswith('(') and s.endswith(')'):
        neg = True
        s = s[1:-1]
    scale = 1.0
    if '\u4e07\u4ebf' in s:
        scale = 1e12
    elif '\u4ebf' in s:
        scale = 1e8
    elif '\u4e07' in s:
        scale = 1e4
    elif '\u4ebf' in str(unit):
        scale = 1e8
    elif '\u4e07' in str(unit):
        scale = 1e4
    m = re.search(r'-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?', s)
    if not m:
        return None
    try:
        n = float(m.group(0)) * scale
    except Exception:
        return None
    return -n if neg else n


def jy_dicts(rows=None):
    src = ROWS if rows is None else rows
    return [dict(zip(HOT, r)) for r in src]


def jy_print(obj):
    print(json.dumps(obj, ensure_ascii=False, default=str))


# ---- user code below ----
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn danger_patterns_are_refused() {
        assert_eq!(
            danger_pattern("rm -rf / --no-preserve-root"),
            Some("rm -rf /")
        );
        assert_eq!(danger_pattern("DEL /S C:\\Windows"), Some("del /s"));
        assert!(danger_pattern("print(jy_col('净利润'))").is_none());
        assert!(danger_pattern("import pandas as pd").is_none());
    }

    #[test]
    fn bundled_python_candidate_lives_under_exe_tools_python() {
        let candidate = bundled_python_candidate_from_exe_dir(Path::new(r"C:\app"));
        assert_eq!(
            candidate,
            Path::new(r"C:\app\tools\python\python.exe").to_path_buf()
        );
        // 临时目录里放的真文件会被识别、缺失时不误判（探针只选真实存在者）。
        // 本 crate 无 tempfile 依赖，手建带进程号后缀的临时目录并清理。
        let base = std::env::temp_dir().join(format!("wq-jy-py-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("mkdir base");
        let missing = bundled_python_candidate_from_exe_dir(&base);
        assert!(!missing.is_file());
        std::fs::create_dir_all(missing.parent().expect("parent")).expect("mkdir");
        std::fs::write(&missing, b"MZ").expect("write fake python.exe");
        assert!(missing.is_file());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn clip_bytes_truncates_and_flags() {
        let (out, truncated) = clip_bytes("abcdef", 3);
        assert!(out.starts_with("abc"));
        assert!(truncated);
        let (out, truncated) = clip_bytes("abc", 3);
        assert_eq!(out, "abc");
        assert!(!truncated);
        // 中文按字节裁且不切断 UTF-8（1 汉字 3 字节 → 6 字节只放得下 2 个）。
        let (out, truncated) = clip_bytes("公公开开开", 6);
        assert!(out.starts_with("公公"));
        assert!(truncated);
        assert!(out.len() <= 6 + "\n…[truncated]".len());
        assert!(out.is_char_boundary(6));
    }

    #[test]
    fn tsv_replaces_tabs_and_newlines() {
        let header = vec!["a".to_string(), "b".to_string()];
        let rows = vec![vec!["x\ty".to_string(), "line1\nline2".to_string()]];
        let text = tsv(&header, &rows);
        assert_eq!(text, "a\tb\nx y\tline1 line2\n");
    }

    #[test]
    fn sh_quote_escapes_single_quotes() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn wsl_path_maps_drive_letter() {
        assert_eq!(wsl_path("C:/Users/x"), "/mnt/c/Users/x");
        assert_eq!(wsl_path("/home/x"), "/home/x");
    }

    #[test]
    fn long_and_empty_code_are_rejected_before_spawning() {
        let outcome = futures_lite_block_on(run_code(CodeInput {
            lang: "python",
            code: "",
            header: &[],
            rows: &[],
            meta: serde_json::json!({}),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            source_json: None,
            source_tsv: None,
        }));
        assert!(!outcome.ok);
        assert!(
            outcome
                .error
                .unwrap_or_default()
                .contains("code is required"),
            "unexpected error text"
        );

        let long_code = "x".repeat(MAX_CODE_CHARS + 1);
        let outcome = futures_lite_block_on(run_code(CodeInput {
            lang: "python",
            code: &long_code,
            header: &[],
            rows: &[],
            meta: serde_json::json!({}),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            source_json: None,
            source_tsv: None,
        }));
        assert!(!outcome.ok);
        assert!(outcome.error.unwrap_or_default().contains("code too long"));
    }

    /// 测试内同步等待（避免为此多加 dev-dependency）。
    fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|err| panic!("runtime: {err}"))
            .block_on(future)
    }

    fn sample_input<'a>(header: &'a [String], rows: &'a [Vec<String>]) -> CodeInput<'a> {
        CodeInput {
            lang: "python",
            code: "",
            header,
            rows,
            meta: serde_json::json!({"cacheId": "jy-test-0001"}),
            timeout_secs: 30,
            source_json: None,
            source_tsv: None,
        }
    }

    /// 真跑一段 python：验证 hot.json / shim / jy_col / jy_num / ROWS 都对得上。
    /// 本机没有 python 时跳过（返回 `PYTHON_NOT_FOUND` 不是失败）。
    #[test]
    fn python_script_sees_cached_rows_and_helpers() {
        let header = vec!["证券简称".to_string(), "净利润".to_string()];
        let rows = vec![
            vec!["贵州茅台".to_string(), "862.28亿".to_string()],
            vec!["五粮液".to_string(), "318.53亿".to_string()],
        ];
        let mut input = sample_input(&header, &rows);
        input.code = "i = jy_col('净利润')\n\
                      print(i)\n\
                      print(ROWS[0][0])\n\
                      print(sum(jy_num(r[i]) for r in ROWS))\n";
        let outcome = futures_lite_block_on(run_code(input));
        if let Some(error) = outcome.error.as_deref() {
            if error.contains("PYTHON_NOT_FOUND") {
                return;
            }
            panic!("unexpected error: {error}");
        }
        assert!(outcome.ok, "stderr={}", outcome.stderr);
        let lines: Vec<&str> = outcome.stdout.lines().collect();
        assert_eq!(lines.first().copied(), Some("1"));
        assert_eq!(lines.get(1).copied(), Some("贵州茅台"));
        // 862.28亿 + 318.53亿 = 1180.81亿
        assert!(
            outcome.stdout.contains("118081000000"),
            "stdout={}",
            outcome.stdout
        );
    }

    #[test]
    fn python_script_reads_store_source_file_directly() {
        let header = vec!["证券简称".to_string()];
        let rows = vec![vec!["贵州茅台".to_string()]];
        let dir = std::env::temp_dir().join(format!(
            "jy-code-direct-{}-{}",
            std::process::id(),
            rand_token(6)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        if let Err(err) = std::fs::create_dir_all(&dir) {
            panic!("create source dir: {err}");
        }
        let source_json = dir.join("jy-direct.json");
        let source_tsv = dir.join("jy-direct.tsv");
        let payload = serde_json::json!({
            "header": header,
            "rows": rows,
            "meta": {"cacheId": "jy-direct"},
        });
        if let Err(err) = std::fs::write(&source_json, payload.to_string())
            .and_then(|()| std::fs::write(&source_tsv, "证券简称\n贵州茅台\n"))
        {
            panic!("write source files: {err}");
        }

        let mut input = sample_input(&header, &rows);
        input.source_json = Some(&source_json);
        input.source_tsv = Some(&source_tsv);
        input.code = "print(ROWS[0][0])\nprint(_JY_META.get('cacheId'))\n";
        let outcome = futures_lite_block_on(run_code(input));
        let _ = std::fs::remove_dir_all(&dir);
        if let Some(error) = outcome.error.as_deref() {
            if error.contains("PYTHON_NOT_FOUND") {
                return;
            }
            panic!("unexpected error: {error}");
        }
        assert!(outcome.ok, "stderr={}", outcome.stderr);
        assert!(
            outcome.stdout.contains("贵州茅台"),
            "stdout={}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains("jy-direct"),
            "stdout={}",
            outcome.stdout
        );
    }

    #[test]
    fn python_timeout_is_killed_and_reported() {
        let header = vec!["a".to_string()];
        let rows = vec![vec!["1".to_string()]];
        let mut input = sample_input(&header, &rows);
        input.code = "import time\ntime.sleep(30)\nprint('never')\n";
        input.timeout_secs = MIN_TIMEOUT_SECS;
        let outcome = futures_lite_block_on(run_code(input));
        let Some(error) = outcome.error.as_deref() else {
            panic!("expected timeout, got stdout={}", outcome.stdout);
        };
        if error.contains("PYTHON_NOT_FOUND") {
            return;
        }
        assert!(error.contains("timeout"), "error={error}");
        assert!(!outcome.ok);
    }
}
