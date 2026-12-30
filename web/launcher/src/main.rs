//! Single-terminal launcher (scheme A): one console window, two child processes.
//!
//! Behavior:
//! - spawn `codex-app-server.exe --listen <upstream_ws>` (upstream :18705)
//! - wait for upstream TCP connectable, then spawn
//!   `codex-web-server.exe --port <port> --app-server-ws <ws> --static-dir dist ...`
//! - poll `/healthz`, then open the browser to `http://127.0.0.1:<port>/`
//! - pipe both children logs into this terminal with `[app-server]` / `[web]` prefix
//! - when either child exits, kill the other and exit (closing this window ends everything)
//!
//! Zero dependencies (std only) to keep the build fast and the exe portable.
//! Children inherit this console, so there is only one terminal window.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const DEFAULT_PORT: u16 = 21956;
const DEFAULT_UPSTREAM_WS: &str = "ws://127.0.0.1:18705";
/// 通用网关（登录/技能/专家/terminalWQ）：`GILDATA_BASE_URL`。
const DEFAULT_GILDATA_BASE: &str = "https://warrenqf1test.gildata.com:8082/cloudtest";
const DEFAULT_GILDATA_FRONT: &str = "https://warrenqf1test.gildata.com:8082";
/// AI 网关（模型 responses + JY comp-agent）：`GILDATA_AI_BASE_URL`，已含服务前缀。
const DEFAULT_GILDATA_AI: &str = "http://apigwtest.gildata.com:30088/aidata-assistant-srv";
const DEFAULT_GILDATA_COMP_AGENT: &str =
    "http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent";

struct LauncherConfig {
    port: u16,
    upstream_ws: String,
    base_dir: PathBuf,
    open_browser: bool,
    gildata_base: String,
    gildata_front: String,
    gildata_ai: String,
    gildata_comp_agent: String,
    gildata_ai_auth_style: String,
    gildata_login_env: String,
}

fn print_usage() {
    println!(
        "Usage: ai-data-agent.exe [--port 21956] [--upstream-ws ws://127.0.0.1:18705] [--dir <pkg-dir>] [--no-browser]"
    );
    println!(
        "Env: PORT/WEB_PORT, CODEX_APP_SERVER_WS, GILDATA_BASE_URL, GILDATA_FRONT_BASE_URL, GILDATA_AI_BASE_URL, GILDATA_COMP_AGENT_BASE_URL, GILDATA_AI_AUTH_STYLE, GILDATA_LOGIN_ENV"
    );
}

fn parse_port(raw: &str) -> Option<u16> {
    raw.trim().parse::<u16>().ok().filter(|p| *p != 0)
}

fn env_port() -> Option<u16> {
    for key in ["PORT", "WEB_PORT"] {
        if let Ok(v) = std::env::var(key) {
            if let Some(p) = parse_port(&v) {
                return Some(p);
            }
        }
    }
    None
}

fn parse_args() -> Result<LauncherConfig, i32> {
    let mut port: Option<u16> = env_port();
    let mut upstream_ws =
        std::env::var("CODEX_APP_SERVER_WS").unwrap_or_else(|_| DEFAULT_UPSTREAM_WS.to_string());
    let mut dir: Option<PathBuf> = None;
    let mut open_browser = true;

    let mut it = std::env::args().skip(1).peekable();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" => {
                let Some(v) = it.next() else {
                    eprintln!("ERROR: --port needs a value");
                    return Err(1);
                };
                let Some(p) = parse_port(&v) else {
                    eprintln!("ERROR: invalid --port '{v}'");
                    return Err(1);
                };
                port = Some(p);
            }
            "--upstream-ws" => {
                let Some(v) = it.next() else {
                    eprintln!("ERROR: --upstream-ws needs a value");
                    return Err(1);
                };
                upstream_ws = v;
            }
            "--dir" => {
                let Some(v) = it.next() else {
                    eprintln!("ERROR: --dir needs a value");
                    return Err(1);
                };
                dir = Some(PathBuf::from(v));
            }
            "--no-browser" => open_browser = false,
            "--help" | "-h" => {
                print_usage();
                return Err(0);
            }
            other => {
                eprintln!("ERROR: unknown arg '{other}'");
                print_usage();
                return Err(1);
            }
        }
    }

    let base_dir = match dir {
        Some(d) => d,
        None => match std::env::current_exe() {
            Ok(exe) => exe
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".")),
            Err(e) => {
                eprintln!("ERROR: cannot locate exe dir: {e}");
                return Err(1);
            }
        },
    };
    let base_dir = resolve_base_dir(&base_dir);

    let gildata_base =
        std::env::var("GILDATA_BASE_URL").unwrap_or_else(|_| DEFAULT_GILDATA_BASE.to_string());
    let gildata_front = std::env::var("GILDATA_FRONT_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_GILDATA_FRONT.to_string());
    let gildata_ai =
        std::env::var("GILDATA_AI_BASE_URL").unwrap_or_else(|_| DEFAULT_GILDATA_AI.to_string());
    let gildata_comp_agent = std::env::var("GILDATA_COMP_AGENT_BASE_URL")
        .unwrap_or_else(|_| DEFAULT_GILDATA_COMP_AGENT.to_string());
    let gildata_ai_auth_style =
        std::env::var("GILDATA_AI_AUTH_STYLE").unwrap_or_else(|_| "raw".to_string());
    // 终端登录第一步与 BASE 必须成对：显式配了生产 BASE 就跟 production，防测试签发打生产校验 401。
    let gildata_login_env = match std::env::var("GILDATA_LOGIN_ENV") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ if gildata_base.contains("pure.warrenq.com")
            || gildata_base.contains("api.gildata.com") =>
        {
            "production".to_string()
        }
        _ => "test".to_string(),
    };

    Ok(LauncherConfig {
        port: port.unwrap_or(DEFAULT_PORT),
        upstream_ws,
        base_dir,
        open_browser,
        gildata_base,
        gildata_front,
        gildata_ai,
        gildata_comp_agent,
        gildata_ai_auth_style,
        gildata_login_env,
    })
}

/// Running from repo root (double-click in dev) puts exes under `dist/prod`;
/// running the packaged exe puts them next to it. Prefer the dir that holds exes.
fn resolve_base_dir(exe_dir: &Path) -> PathBuf {
    let direct = exe_dir.join("codex-app-server.exe");
    if direct.is_file() {
        return exe_dir.to_path_buf();
    }
    let pkg = exe_dir.join("dist").join("prod");
    if pkg.join("codex-app-server.exe").is_file() {
        return pkg;
    }
    // Fall back to exe dir; missing-file check below prints a friendly error.
    exe_dir.to_path_buf()
}

/// Best-effort cleanup of a previous prod run (mirrors prod-start.bat).
/// 控制台下加隐藏标记也无影响，防以后改 GUI 子系统时重蹈桌面壳的闪窗坑。
#[cfg(windows)]
fn kill_previous() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    for args in [
        vec!["/F", "/IM", "codex-web-server.exe"],
        vec!["/F", "/IM", "codex-app-server.exe"],
    ] {
        let _ = Command::new("taskkill")
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(windows))]
fn kill_previous() {
    for target in ["codex-web-server", "codex-app-server"] {
        let _ = Command::new("pkill")
            .arg("-f")
            .arg(target)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn pipe_logs(prefix: &'static str, stream: Option<impl std::io::Read + Send + 'static>) {
    let Some(stream) = stream else { return };
    std::thread::spawn(move || {
        let reader = BufReader::new(stream);
        for line in reader.lines() {
            match line {
                Ok(l) => {
                    println!("[{prefix}] {l}");
                }
                Err(_) => break,
            }
        }
    });
}

fn spawn_child(
    program: &Path,
    args: &[String],
    dir: &Path,
    prefix: &'static str,
    extra_env: &[(&str, &str)],
) -> Result<Child, String> {
    let mut cmd = Command::new(program);
    cmd.current_dir(dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {} failed: {e}", program.display()))?;
    pipe_logs(prefix, child.stdout.take());
    pipe_logs(prefix, child.stderr.take());
    Ok(child)
}

/// `ws://127.0.0.1:18705[/path]` -> `127.0.0.1:18705`
/// PATH 段是否落在 `Microsoft\WindowsApps` 商店别名目录（其下 python.exe 是 0 字节桩，不算系统 Python）。
fn is_windows_apps_segment(segment: &str) -> bool {
    let parts: Vec<String> = segment
        .trim_matches('"')
        .split(['\\', '/'])
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    parts
        .windows(2)
        .any(|pair| pair[0] == "microsoft" && pair[1] == "windowsapps")
}

/// PATH 上是否存在真实系统 Python（非别名段的非空 python.exe/python3.exe）。
fn path_has_system_python(path_value: &str) -> bool {
    for segment in path_value.split(';') {
        let segment = segment.trim().trim_matches('"');
        if segment.is_empty() || is_windows_apps_segment(segment) {
            continue;
        }
        for name in ["python.exe", "python3.exe"] {
            let candidate = Path::new(segment).join(name);
            if std::fs::metadata(&candidate)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
            {
                return true;
            }
        }
    }
    false
}

fn path_contains_dir(path_value: &str, dir: &str) -> bool {
    path_value.split(';').any(|segment| {
        segment
            .trim()
            .trim_matches('"')
            .eq_ignore_ascii_case(dir.trim())
    })
}

fn ws_to_tcp_addr(ws: &str) -> Option<String> {
    let s = ws
        .strip_prefix("ws://")
        .or_else(|| ws.strip_prefix("wss://"))?;
    let host = s.split('/').next().unwrap_or(s);
    if host.contains(':') {
        Some(host.to_string())
    } else {
        None
    }
}

fn wait_tcp(addr: &str, label: &str, retries: u32) -> bool {
    for i in 0..retries {
        let addrs: Vec<SocketAddr> = match addr.to_socket_addrs() {
            Ok(it) => it.collect(),
            Err(_) => Vec::new(),
        };
        let mut ok = false;
        for a in addrs {
            if TcpStream::connect_timeout(&a, Duration::from_millis(500)).is_ok() {
                ok = true;
                break;
            }
        }
        if ok {
            println!("{label} reachable ({addr})");
            return true;
        }
        if i == 0 {
            println!("waiting for {label} ({addr})...");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn healthz_ok(port: u16) -> bool {
    let addr = format!("127.0.0.1:{port}");
    let addrs: Vec<SocketAddr> = match addr.to_socket_addrs() {
        Ok(it) => it.collect(),
        Err(_) => return false,
    };
    let Some(first) = addrs.into_iter().next() else {
        return false;
    };
    let mut stream = match TcpStream::connect_timeout(&first, Duration::from_millis(800)) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let req = "GET /healthz HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    // Read the status line + a few header lines only; body is irrelevant.
    for _ in 0..16 {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {
                head.push_str(&line);
                if line.trim().is_empty() {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    head.contains(" 200")
}

fn wait_healthz(port: u16) -> bool {
    for i in 0..60 {
        if healthz_ok(port) {
            println!("web/server /healthz ok");
            return true;
        }
        if i == 0 {
            println!("waiting for web/server /healthz...");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn open_browser(url: &str) {
    #[cfg(windows)]
    {
        // `start "" <url>`: first quoted arg is the window title.
        let res = Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if let Err(e) = res {
            eprintln!("WARN: open browser failed: {e}");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Err(e) = Command::new("open")
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            eprintln!("WARN: open browser failed: {e}");
        }
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        if let Err(e) = Command::new("xdg-open")
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            eprintln!("WARN: open browser failed: {e}");
        }
    }
}

fn run() -> i32 {
    let cfg = match parse_args() {
        Ok(c) => c,
        Err(code) => return code,
    };
    let url = format!("http://127.0.0.1:{}/", cfg.port);
    println!("=== ai-data-agent (single window) ===");
    println!(
        "dir={} port={} upstream={}",
        cfg.base_dir.display(),
        cfg.port,
        cfg.upstream_ws
    );
    println!("front: {url}");

    let app_exe = cfg.base_dir.join("codex-app-server.exe");
    let web_exe = cfg.base_dir.join("codex-web-server.exe");
    let index = cfg.base_dir.join("dist").join("index.html");
    if cfg.base_dir.join("codex-app-server").is_file()
        || cfg.base_dir.join("codex-web-server").is_file()
    {
        // Unix dev run next to non-.exe binaries.
    }
    let missing_app = !app_exe.is_file() && !cfg.base_dir.join("codex-app-server").is_file();
    let missing_web = !web_exe.is_file() && !cfg.base_dir.join("codex-web-server").is_file();
    if missing_app || missing_web {
        eprintln!(
            "ERROR: exes not found in {}. Run web-build-prod.bat first.",
            cfg.base_dir.display()
        );
        eprintln!("  expected: codex-app-server.exe + codex-web-server.exe + dist/index.html");
        // Pause on Windows double-click so the user can read the error.
        #[cfg(windows)]
        {
            let _ = Command::new("cmd").args(["/C", "pause"]).status();
        }
        return 1;
    }
    if !index.is_file() {
        eprintln!(
            "WARN: {} missing, web UI will show placeholder.",
            index.display()
        );
    }

    kill_previous();
    std::thread::sleep(Duration::from_millis(500));

    // Pick real program names (with/without .exe for unix dev runs).
    let app_program = if app_exe.is_file() {
        app_exe
    } else {
        cfg.base_dir.join("codex-app-server")
    };
    let web_program = if web_exe.is_file() {
        web_exe
    } else {
        cfg.base_dir.join("codex-web-server")
    };

    println!("[1/2] starting upstream app-server...");
    // 与 `prod-start.bat` / `web-dev.bat` / `src-tauri/src/sidecar.rs` 完全同口径：
    // `-c forced_login_method=api` 让 `load_auth` 忽略宿主 `auth.json` 里的 ChatGPT tokens
    // （`login/src/auth/manager.rs` 的 `auth_mode_is_allowed`）。少了这条，一旦宿主残留
    // ChatGPT 凭据且默认 provider 被改成带 `requires_openai_auth` 的第一方 provider，
    // 就会进入 workspace routing 探测（15s 硬超时、失败不降级），整轮 turn 报
    // `workspace routing discovery timed out`。这是四个启动入口里最后一个缺口。
    let app_args = vec![
        "--listen".to_string(),
        cfg.upstream_ws.clone(),
        "-c".to_string(),
        "forced_login_method=api".to_string(),
    ];
    // app-server 进程内的 JY 原生工具按自己的 env 解析上游基址（缺省回退生产 `pure.warrenq.com`），
    // 必须与 web-server 传同一组 gildata 基址，否则 test 登录态 token 打生产网关必 401。
    // Remote-control (ChatGPT device loop) is not needed for API-key runs; disable it to avoid 1s retry log spam.
    // `CODEX_WEB_SERVER_URL` 同理：JY 经它桥接 `GET /internal/gildata/token`，
    // 缺省回退 `127.0.0.1:{PORT|21956}`，端口被改就会找不到 web-server（同样取不到 token）。
    let web_server_url = format!("http://127.0.0.1:{}", cfg.port);
    // 专家本地源目录：两段都必须拿到同一个绝对路径。
    // - web-server 用它安装/扫描专家包（`<slug>/{agent.json,AGENTS.md}`）；
    // - app-server(core) 用它把专家目录并入沙箱**只读**信任根（`with_trusted_experts_readable_roots`），
    //   专家 chip 的 `agentsMdPath` 落在工作区之外，受限读策略下不追加模型就读不到 AGENTS.md。
    // 显式传绝对路径而不是靠 cwd 探测：快捷方式/服务启动时 cwd 各不相同，相对路径会漂。
    let experts_dir = cfg.base_dir.join("web-experts");
    let experts_dir_str = experts_dir.to_string_lossy().to_string();
    // 两套网关必须同时下发给 app-server：模型 responses 与 JY 工具跑在该进程内，
    // 少给 GILDATA_AI_BASE_URL 就会回退 `{GILDATA_BASE_URL}/assistant/v2`（打错网关）。
    // 内置便携 pwsh 7（与桌面壳同口径）：包目录旁 tools/powershell/pwsh.exe 存在时
    // 经 CODEX_POWERSHELL_PATH 告诉 app-server，沙箱发现真实 pwsh 后优先于商店别名/5.1。
    let bundled_pwsh_str = {
        let candidate = cfg
            .base_dir
            .join("tools")
            .join("powershell")
            .join("pwsh.exe");
        candidate
            .is_file()
            .then(|| candidate.to_string_lossy().to_string())
    };
    let mut app_env: Vec<(&str, &str)> = vec![
        ("CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED", "1"),
        ("GILDATA_BASE_URL", cfg.gildata_base.as_str()),
        ("GILDATA_FRONT_BASE_URL", cfg.gildata_front.as_str()),
        ("GILDATA_LOGIN_ENV", cfg.gildata_login_env.as_str()),
        ("GILDATA_AI_BASE_URL", cfg.gildata_ai.as_str()),
        (
            "GILDATA_COMP_AGENT_BASE_URL",
            cfg.gildata_comp_agent.as_str(),
        ),
        ("GILDATA_AI_AUTH_STYLE", cfg.gildata_ai_auth_style.as_str()),
        ("CODEX_WEB_SERVER_URL", web_server_url.as_str()),
        ("CODEX_EXPERTS_DIR", experts_dir_str.as_str()),
    ];
    if let Some(pwsh_path) = bundled_pwsh_str.as_deref() {
        println!("bundled pwsh: {pwsh_path}");
        app_env.push(("CODEX_POWERSHELL_PATH", pwsh_path));
    }
    // 内置便携 Python（与桌面壳同口径）：无系统 Python 且未设 JY_PYTHON 时设 JY_PYTHON
    // 并前置 PATH；有系统 Python 时只追加尾部让附带 uv/uvx 可达，系统解释器优先。
    let bundled_python_dir = {
        let candidate = cfg.base_dir.join("tools").join("python").join("python.exe");
        if candidate.is_file() {
            candidate.parent().map(Path::to_path_buf)
        } else {
            None
        }
    };
    let host_path = std::env::var("PATH").unwrap_or_default();
    let jy_python_preset = std::env::var("JY_PYTHON")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    let has_system_python = path_has_system_python(&host_path);
    let mut python_jy_value: Option<String> = None;
    let mut python_path_value: Option<String> = None;
    if let Some(dir) = bundled_python_dir {
        let dir_str = dir.to_string_lossy().to_string();
        if !jy_python_preset && !has_system_python {
            python_jy_value = Some(dir.join("python.exe").to_string_lossy().to_string());
            python_path_value = Some(if host_path.trim().is_empty() {
                dir_str.clone()
            } else {
                format!("{dir_str};{host_path}")
            });
        } else if !path_contains_dir(&host_path, &dir_str) {
            python_path_value = Some(if host_path.trim().is_empty() {
                dir_str.clone()
            } else {
                format!("{host_path};{dir_str}")
            });
        }
    }
    if let Some(jy_python) = python_jy_value.as_deref() {
        println!("bundled python (no system python): JY_PYTHON={jy_python}");
        app_env.push(("JY_PYTHON", jy_python));
    }
    if let Some(path_value) = python_path_value.as_deref() {
        if has_system_python || jy_python_preset {
            println!("bundled python dir appended to PATH (uv reachable, system python preferred)");
        } else {
            println!("bundled python dir prepended to PATH");
        }
        app_env.push(("PATH", path_value));
    }
    let mut app_child = match spawn_child(
        &app_program,
        &app_args,
        &cfg.base_dir,
        "app-server",
        &app_env,
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 1;
        }
    };

    let tcp_addr =
        ws_to_tcp_addr(&cfg.upstream_ws).unwrap_or_else(|| "127.0.0.1:18705".to_string());
    if !wait_tcp(&tcp_addr, "upstream app-server", 40) {
        eprintln!("WARN: upstream not reachable yet, continuing anyway...");
    }

    println!("[2/2] starting web-server (single service)...");
    let web_args = vec![
        "--port".to_string(),
        cfg.port.to_string(),
        "--app-server-ws".to_string(),
        cfg.upstream_ws.clone(),
        "--static-dir".to_string(),
        "dist".to_string(),
        "--data-file".to_string(),
        "web-workspaces.json".to_string(),
        "--cron-file".to_string(),
        "web-cron.json".to_string(),
        "--gildata-base-url".to_string(),
        cfg.gildata_base.clone(),
    ];
    let mut web_child = match spawn_child(
        &web_program,
        &web_args,
        &cfg.base_dir,
        "web",
        &[
            ("GILDATA_BASE_URL", cfg.gildata_base.as_str()),
            ("GILDATA_FRONT_BASE_URL", cfg.gildata_front.as_str()),
            // AI 基址下发给 web-server 仅供标题生成的一次直连调用（须与 app-server 同值）。
            ("GILDATA_AI_BASE_URL", cfg.gildata_ai.as_str()),
            ("GILDATA_AI_AUTH_STYLE", cfg.gildata_ai_auth_style.as_str()),
            // 终端登录第一步签发方（web-server zd_login）：必须与 BASE 成对。
            ("GILDATA_LOGIN_ENV", cfg.gildata_login_env.as_str()),
            // 与 app-server 同一个专家目录（安装/扫描处，也是 core 的只读信任根）。
            ("CODEX_EXPERTS_DIR", experts_dir_str.as_str()),
        ],
    ) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            let _ = app_child.kill();
            return 1;
        }
    };

    if !wait_healthz(cfg.port) {
        eprintln!("WARN: web/server not ready yet, check logs above. Continuing...");
    } else if cfg.open_browser {
        println!("opening browser: {url}");
        open_browser(&url);
    }
    println!("running. Close this window to stop everything.");

    // Supervise: if either child exits, stop the other and exit.
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let app_done = match app_child.try_wait() {
            Ok(Some(status)) => {
                eprintln!("app-server exited ({status}), shutting down...");
                true
            }
            Ok(None) => false,
            Err(e) => {
                eprintln!("app-server wait failed ({e}), shutting down...");
                true
            }
        };
        let web_done = match web_child.try_wait() {
            Ok(Some(status)) => {
                eprintln!("web-server exited ({status}), shutting down...");
                true
            }
            Ok(None) => false,
            Err(e) => {
                eprintln!("web-server wait failed ({e}), shutting down...");
                true
            }
        };
        if app_done || web_done {
            let _ = app_child.kill();
            let _ = web_child.kill();
            let _ = app_child.wait();
            let _ = web_child.wait();
            return 1;
        }
    }
}

fn main() {
    let code = run();
    std::process::exit(code);
}
