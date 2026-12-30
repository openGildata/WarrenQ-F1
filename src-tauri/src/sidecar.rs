//! sidecar 进程托管：起 `codex-app-server` + `codex-web-server`、转发日志、退出时全杀。
//!
//! 逻辑与 `web/launcher/src/main.rs` 等价（那边是零依赖 std 实现，这里沿用同一套做法）：
//! - 二进制定位顺序：exe 同目录（安装包 / `tauri build`） → 仓库各 target 目录（dev）
//! - 上游等 TCP 可连 → 再起 web-server → 等 `/healthz`
//! - 关闭窗口时 `kill_all()`，不留孤儿进程
//!
//! 规范：禁 `unwrap`/`expect`（与 codex-rs workspace 同标准），错误一律转 `String` 上抛。

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use crate::config::ShellConfig;

/// 两个子进程句柄。`kill_all` 幂等（已退出则 `kill` 失败被忽略）。
pub struct Sidecars {
    app: Child,
    web: Child,
}

impl Sidecars {
    /// 起上游 + web-server。上游 TCP 未就绪只 warn（与 launcher 一致），不阻塞窗口。
    pub fn spawn(
        cfg: &ShellConfig,
        app_exe: &Path,
        web_exe: &Path,
        dist_dir: &Path,
        data_dir: &Path,
        on_web_starting: impl FnOnce(),
    ) -> Result<Self, String> {
        // 落盘文件放 app_data_dir（安装到 Program Files 时目录只读，不能写 cwd）。
        let workspaces_file = data_dir.join("web-workspaces.json");
        let cron_file = data_dir.join("web-cron.json");
        // 渠道绑定表必须显式传：不传时 `ServerConfig` 用 `web-channels.json` 相对路径，
        // 落点跟着进程 cwd 漂（仓库根 / 安装目录 / 快捷方式工作目录各不相同），
        // 结果是「渠道卡已连接、明细却属于另一个 chat」这类匹配不上的陈旧绑定。
        // workspaces/cron 早已固定到 app_data_dir，这里补齐同口径。
        let channels_file = data_dir.join("web-channels.json");
        log::info!("[1/2] starting upstream app-server: {}", app_exe.display());
        // app-server 进程内的 JY 原生工具按自己的 env 解析上游基址（`GILDATA_BASE_URL` 缺省回退生产
        // `pure.warrenq.com`），而 token 是 web-server 内存里 test 登录态签发的 → 基址不同源必然
        // `401 无效的token`。所以这里必须与 web-server 传同一组 gildata 基址（曾经的 bug：只给了 web）。
        // Remote-control (ChatGPT device loop) is not needed for API-key runs; disable it to avoid 1s retry log spam.
        // `CODEX_WEB_SERVER_URL` 同理：JY 经它桥接 `GET /internal/gildata/token`，
        // 缺省回退 `127.0.0.1:{PORT|21956}`，端口被改就会找不到 web-server（同样表现为取不到 token）。
        let web_server_url = format!("http://127.0.0.1:{}", cfg.port);
        // 安装目录 log/：桌面包默认运行日志目录（`web-build-tauri` 产物）。
        // best-effort 建目录（只读安装位置会失败，子进程侧同样 best-effort）。
        let install_log = install_log_dir();
        let _ = std::fs::create_dir_all(&install_log);
        let install_log_str = install_log.to_string_lossy().to_string();
        let bundled_pwsh = resolve_bundled_pwsh();
        let mut app_env: Vec<(&str, &str)> = vec![
            ("CODEX_INTERNAL_APP_SERVER_REMOTE_CONTROL_DISABLED", "1"),
            ("GILDATA_BASE_URL", cfg.gildata_base.as_str()),
            ("GILDATA_FRONT_BASE_URL", cfg.gildata_front.as_str()),
            ("GILDATA_LOGIN_ENV", cfg.gildata_login_env.as_str()),
            // 两套网关：模型 responses 与 JY 工具都在 app-server 内，缺 AI 基址就会打错网关。
            ("GILDATA_AI_BASE_URL", cfg.gildata_ai.as_str()),
            (
                "GILDATA_COMP_AGENT_BASE_URL",
                cfg.gildata_comp_agent.as_str(),
            ),
            ("GILDATA_AI_AUTH_STYLE", cfg.gildata_ai_auth_style.as_str()),
            ("CODEX_WEB_SERVER_URL", web_server_url.as_str()),
            ("CODEX_LOG_DIR", install_log_str.as_str()),
        ];
        // 内置便携 pwsh 7：显式告诉 app-server 侧去哪找真 pwsh（校验在
        // `shell_detect::is_valid_bundled_powershell_path`，不合格不会被采用）。
        // 只给 app-server（web-server 不跑模型命令），系统已装的真 pwsh 仍由发现链优先。
        if let Some(pwsh_path) = bundled_pwsh.as_deref() {
            log::info!("bundled pwsh: {pwsh_path}");
            app_env.push(("CODEX_POWERSHELL_PATH", pwsh_path));
        }
        // 内置便携 Python：仅当 PATH 上没有真实系统 Python 且用户未显式设 JY_PYTHON 时，
        // 才把内置解释器设为 JY_PYTHON 并前置 PATH（exec 里的 `python` 同步命中）；
        // 有系统 Python 时只把内置目录追加到 PATH 尾部，让附带的 uv/uvx 可达，
        // 系统解释器与 venv 始终优先。只给 app-server（web-server 不跑模型命令）。
        let bundled_python_dir = resolve_bundled_python_dir();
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
            log::info!("bundled python (no system python): JY_PYTHON={jy_python}");
            app_env.push(("JY_PYTHON", jy_python));
        }
        if let Some(path_value) = python_path_value.as_deref() {
            if has_system_python || jy_python_preset {
                log::info!(
                    "bundled python dir appended to PATH (uv reachable, system python preferred)"
                );
            } else {
                log::info!("bundled python dir prepended to PATH");
            }
            app_env.push(("PATH", path_value));
        }
        // 屏蔽宿主机的 ChatGPT tokens（`%USERPROFILE%\.codex\auth.json`）：渠道/定时等无 `modelProvider`
        // 的 headless `thread/start` 会落到内建 OpenAI provider，进而触发第一方 workspace routing
        // 探测（`GET {chatgpt_base_url}/wham/accounts/check`）；该探测硬 15s 无降级，内网不可达时
        // 整轮 turn 直接失败，报 `workspace routing discovery timed out`。强制 api 登录方式后
        // ChatGPT 类凭据被 `load_auth` 整体忽略（`login/src/auth/manager.rs` 的
        // `auth_mode_is_allowed`），从不进入该链路。
        let app = spawn_child_with_env(
            app_exe,
            &[
                "--listen".to_string(),
                cfg.upstream_ws.clone(),
                "-c".to_string(),
                "forced_login_method=api".to_string(),
            ],
            "app-server",
            &app_env,
        )?;

        let tcp_addr =
            ws_to_tcp_addr(&cfg.upstream_ws).unwrap_or_else(|| "127.0.0.1:18705".to_string());
        if !wait_tcp(&tcp_addr, "upstream app-server", 40) {
            log::warn!("upstream {tcp_addr} not reachable yet, continuing anyway");
        }

        on_web_starting();
        log::info!("[2/2] starting web-server: {}", web_exe.display());
        let io_log_val = if cfg.io_log_enabled { "1" } else { "0" };
        let web_result = spawn_child_with_env(
            web_exe,
            &[
                "--port".to_string(),
                cfg.port.to_string(),
                "--app-server-ws".to_string(),
                cfg.upstream_ws.clone(),
                "--static-dir".to_string(),
                dist_dir.to_string_lossy().to_string(),
                "--data-file".to_string(),
                workspaces_file.to_string_lossy().to_string(),
                "--cron-file".to_string(),
                cron_file.to_string_lossy().to_string(),
                "--channels-file".to_string(),
                channels_file.to_string_lossy().to_string(),
                "--gildata-base-url".to_string(),
                cfg.gildata_base.clone(),
            ],
            "web",
            // 与 web/launcher + prod-start.bat 一致：FRONT 走环境变量（server 只从 env 读它）。
            // 统一 IO 日志默认记录（CODEX_IO_LOG=1），显式 0 才关。
            // 运行日志目录透传：安装包默认落 `<安装目录>/log/`，见 `install_log_dir`。
            &[
                // web-server 发通用网关族（登录/技能/专家/terminalWQ/图片）；
                // 模型主请求与 JY 工具在 app-server 进程内，另 AI 基址下发给 web-server 仅供
                // 标题生成的一次直连调用（与 app-server 同一 AI 基址，否则打错网关必失败降级）。
                ("GILDATA_BASE_URL", cfg.gildata_base.as_str()),
                ("GILDATA_FRONT_BASE_URL", cfg.gildata_front.as_str()),
                ("GILDATA_AI_BASE_URL", cfg.gildata_ai.as_str()),
                ("GILDATA_AI_AUTH_STYLE", cfg.gildata_ai_auth_style.as_str()),
                // 终端登录第一步签发方（zd_login）：必须与 BASE 成对，否则跨对 401。
                ("GILDATA_LOGIN_ENV", cfg.gildata_login_env.as_str()),
                ("CODEX_IO_LOG", io_log_val),
                ("CODEX_LOG_DIR", install_log_str.as_str()),
            ],
        );
        let web = match web_result {
            Ok(child) => child,
            Err(e) => {
                // web-server 起不来就把已起的上游收掉，避免留孤儿。
                let mut app = app;
                let _ = app.kill();
                let _ = app.wait();
                return Err(e);
            }
        };

        Ok(Self { app, web })
    }

    /// 关闭窗口时调用：先 kill 再 wait 回收，避免僵尸与端口占用。
    pub fn kill_all(&mut self) {
        for (child, label) in [(&mut self.app, "app-server"), (&mut self.web, "web-server")] {
            if let Err(e) = child.kill() {
                log::warn!("kill {label} failed: {e} (may have exited)");
            }
            if let Err(e) = child.wait() {
                log::warn!("wait {label} failed: {e}");
            }
        }
    }
}

impl Drop for Sidecars {
    fn drop(&mut self) {
        // 兜底：任何路径下的销毁都会带走子进程（`kill_all` 已跑过则这里 kill 失败被忽略）。
        self.kill_all();
    }
}

/// GUI 父进程起控制台程序会闪黑窗，统一加 `CREATE_NO_WINDOW` 隐藏执行。
/// 控制台父进程下加它也无影响（只是不新开窗口），所以残留清理/端口探测全走它。
fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn spawn_child_with_env(
    program: &Path,
    args: &[String],
    prefix: &'static str,
    extra_env: &[(&str, &str)],
) -> Result<Child, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    strip_compat_layer(&mut cmd);
    // 子进程不带控制台窗口，避免桌面应用旁边弹黑窗。
    hide_console(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("spawn {} failed: {e}", program.display()))?;
    pipe_logs(prefix, child.stdout.take());
    pipe_logs(prefix, child.stderr.take());
    Ok(child)
}

/// 剥掉 Windows 兼容性层（`__COMPAT_LAYER`）：Windows 的 PCA/App Health 会给
/// `WarrenQ.exe` 挂 `DetectorsAppHealth`，安装器 Finish 页拉起时还会带 `RunAsInvoker`，
/// 层会顺着进程树继承。`msedge.exe` 在兼容层下会以 `--edge-skip-compat-layer-relaunch`
/// 自我重启，丢掉 `--screenshot` 后 stub `exit 0`、不落盘 → 桌面包里分享截图必失败
/// （`handlers/share.rs` 报「Edge 后台截图失败，请重试」，重试无效）。
/// 在源头给两个 sidecar 剥掉，`app-server`/`web-server` 及其所有子进程都不再继承。
fn strip_compat_layer(cmd: &mut Command) {
    if std::env::var_os("__COMPAT_LAYER").is_some() {
        cmd.env_remove("__COMPAT_LAYER");
    }
}

/// 把子进程输出按 `[prefix] line` 打到外壳日志。
///
/// 必须走 `log::info!`（tauri-plugin-log 接管 → 落盘 `<安装目录>/log/`），
/// **不能 `println!`**：`WarrenQ.exe` 是 `windows_subsystem = "windows"`（无控制台），
/// stdout 无处可去，子进程的每一条输出（含 web-server 的 warn/error）全部被系统丢弃。
///
/// 编码容错：`BufReader::lines()` 遇非法 UTF-8 整行报错，旧实现直接 `break`
/// 丢掉后面全部输出；这里改 `read_until(b'\n') + from_utf8_lossy`，
/// 坏字节替换为 U+FFFD 后照常输出，永不因编码丢日志。
/// 中文不再乱码的前提：子进程本身 UTF-8 输出 + 日志文件头有 BOM（见 `ensure_file_with_bom`）。
fn pipe_logs<R: Read + Send + 'static>(prefix: &'static str, stream: Option<R>) {
    let Some(stream) = stream else { return };
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&buf);
                    let line = text.trim_end_matches(['\r', '\n']);
                    log::info!("[{prefix}] {line}");
                }
                Err(_) => break,
            }
        }
    });
}

/// `ws://127.0.0.1:18705[/path]` -> `127.0.0.1:18705`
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
        let addrs: Vec<SocketAddr> = addr
            .to_socket_addrs()
            .map(|it| it.collect())
            .unwrap_or_default();
        for a in addrs {
            if TcpStream::connect_timeout(&a, Duration::from_millis(500)).is_ok() {
                log::info!("{label} reachable ({addr})");
                return true;
            }
        }
        if i == 0 {
            log::info!("waiting for {label} ({addr})...");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

/// 轮询 `GET /healthz`（`retries * 500ms`，默认调用方传 60 → 约 30s）。成功即认为可服务。
pub fn wait_healthz(port: u16, retries: u32) -> bool {
    for i in 0..retries {
        if healthz_ok(port) {
            log::info!("web/server /healthz ok");
            return true;
        }
        if i == 0 {
            log::info!("waiting for web/server /healthz...");
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    false
}

fn healthz_ok(port: u16) -> bool {
    let Ok(addr) = format!("127.0.0.1:{port}").to_socket_addrs() else {
        return false;
    };
    for a in addr {
        let Ok(mut stream) = TcpStream::connect_timeout(&a, Duration::from_millis(800)) else {
            continue;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
        let req = "GET /healthz HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
        if std::io::Write::write_all(&mut stream, req.as_bytes()).is_err() {
            continue;
        }
        let mut buf = String::new();
        let _ = stream.take(64).read_to_string(&mut buf);
        if buf.contains(" 200 ") || buf.to_ascii_lowercase().contains("ok") {
            return true;
        }
    }
    false
}

/// 启动前清理上一轮残留（等价 `prod-start.bat` 里的 taskkill）。
/// GUI 下必须隐藏执行，否则每个 `taskkill` 从无控制台父进程起都会闪一个黑窗。
pub fn kill_previous() {
    #[cfg(windows)]
    {
        for image in ["codex-web-server.exe", "codex-app-server.exe"] {
            let mut cmd = Command::new("taskkill");
            hide_console(&mut cmd);
            let _ = cmd
                .args(["/F", "/IM", image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(not(windows))]
    {
        for image in ["codex-web-server", "codex-app-server"] {
            let _ = Command::new("pkill")
                .args(["-f", image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

// ---------- 端口预检 + 动态分配 ----------
//
// 桌面壳自带两个本地服务（上游 app-server :18705 + web-server :21956，窗口加载后者）。
// 旧行为只有「按镜像名 taskkill 再起」：端口被**别的**进程占着时（别的软件、别人的
// dev 弹窗、上次异常退出但镜像名不同的残留），web-server `bind` 失败后立刻 `exit(1)`；
// 而 `wait_healthz` 只认「有人回 200 ok」，占用者（甚至上一版 web-server）照样应答
// → 窗口"启动成功"却渲染错误的实例，或完全无应答时 30s 后只给一句笼统超时。
//
// 现在的顺序：清残留 → 端口预检（可用就直接用原端口，被占则按候选阶梯动态挑一个
// 空闲端口）→ 用实际端口起两个服务 → 按实际端口 navigate。挑中的端口写进
// `<app_data>/web-server-port.txt`，下次启动优先复用：origin（含端口）变了会让
// localStorage 里的置顶/折叠/最近使用看着像"丢了"。

/// 候选阶梯长度：原端口被占时依次试 `原端口+1 .. 原端口+9`，再退到系统临时端口。
const PORT_CANDIDATE_STEPS: u16 = 9;

/// `127.0.0.1:port` 上能否 bind（能则视为空闲）。
pub fn port_available(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// 等端口释放（`kill_previous` 之后进程退出/句柄回收有几十毫秒延迟）。
pub fn wait_port_free(port: u16, timeout: Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if port_available(port) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 端口占用者摘要 `PID 1234 (node.exe)`（只用于日志/提示，查不到返回 `None`）。
pub fn port_occupant(port: u16) -> Option<String> {
    #[cfg(windows)]
    {
        let mut probe = Command::new("netstat");
        hide_console(&mut probe);
        let out = probe.args(["-ano", "-p", "tcp"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let needle = format!(":{port}");
        let mut fallback: Option<u32> = None;
        for line in text.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            // Proto LocalAddress ForeignAddress State PID
            if cols.len() < 5 || !cols[1].ends_with(&needle) {
                continue;
            }
            let Ok(pid) = cols[4].parse::<u32>() else {
                continue;
            };
            if cols[3].eq_ignore_ascii_case("LISTENING") {
                return Some(format!("PID {pid} ({})", process_name(pid)));
            }
            fallback.get_or_insert(pid);
        }
        fallback.map(|pid| format!("PID {pid} ({})", process_name(pid)))
    }
    #[cfg(not(windows))]
    {
        let out = Command::new("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let pid = text.lines().map(str::trim).find(|l| !l.is_empty())?;
        Some(format!("PID {pid}"))
    }
}

/// `tasklist` 取进程名（取不到回 `unknown`，绝不 panic）。
#[cfg(windows)]
fn process_name(pid: u32) -> String {
    let filter = format!("PID eq {pid}");
    let mut query = Command::new("tasklist");
    hide_console(&mut query);
    let Ok(out) = query.args(["/FI", &filter, "/FO", "CSV", "/NH"]).output() else {
        return "unknown".to_string();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .next()
        .and_then(|line| line.split(',').next())
        .map(|name| name.trim().trim_matches('"').to_string())
        .filter(|name| !name.is_empty() && !name.starts_with("INFO:"))
        .unwrap_or_else(|| "unknown".to_string())
}

/// 取第一个能 bind 的端口。
fn first_available(candidates: &[u16]) -> Option<u16> {
    candidates.iter().copied().find(|p| port_available(*p))
}

/// 系统临时端口（内核分配，作候选阶梯全被占时的兜底）；`avoid` 里的跳过。
fn ephemeral_port(avoid: &[u16]) -> Option<u16> {
    for _ in 0..32 {
        let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
            continue;
        };
        let Ok(addr) = listener.local_addr() else {
            continue;
        };
        let port = addr.port();
        drop(listener);
        if port != 0 && !avoid.contains(&port) && port_available(port) {
            return Some(port);
        }
    }
    None
}

fn push_unique(list: &mut Vec<u16>, port: u16) {
    if port != 0 && !list.contains(&port) {
        list.push(port);
    }
}

/// `ws://127.0.0.1:18705[/path]` -> 端口；非本机 host（远端 app-server）返回 `None`。
fn ws_loopback_port(ws: &str) -> Option<u16> {
    let rest = ws
        .strip_prefix("ws://")
        .or_else(|| ws.strip_prefix("wss://"))?;
    let (host, port) = rest.split('/').next()?.rsplit_once(':')?;
    let host = host.trim_matches(|c| c == '[' || c == ']');
    if !(host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    port.parse::<u16>().ok()
}

/// 替换 `ws://host:port[/path]` 的端口，保留 scheme / host / path。
fn ws_with_port(ws: &str, port: u16) -> String {
    let (scheme, rest) = if let Some(r) = ws.strip_prefix("ws://") {
        ("ws://", r)
    } else if let Some(r) = ws.strip_prefix("wss://") {
        ("wss://", r)
    } else {
        ("ws://", ws)
    };
    let (host_port, tail) = match rest.split_once('/') {
        Some((host, tail)) => (host, format!("/{tail}")),
        None => (rest, String::new()),
    };
    let host = host_port
        .rsplit_once(':')
        .map(|(host, _)| host)
        .unwrap_or(host_port);
    format!("{scheme}{host}:{port}{tail}")
}

fn port_record_path(data_dir: &Path) -> PathBuf {
    data_dir.join("web-server-port.txt")
}

/// 上次实际使用的 web-server 端口（用于下次启动优先复用，保住 origin）。
fn last_web_port(data_dir: &Path) -> Option<u16> {
    let raw = std::fs::read_to_string(port_record_path(data_dir)).ok()?;
    let port = raw.trim().parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

fn remember_web_port(data_dir: &Path, port: u16) {
    let _ = std::fs::create_dir_all(data_dir);
    let _ = std::fs::write(port_record_path(data_dir), port.to_string());
}

/// 启动前端口预检 + 动态分配（**必须在 spawn 之前**调用）。
///
/// 改写 `cfg.port` 与 `cfg.upstream_ws`：这两个值一路决定 web-server 的 `--port`、
/// 上游 app-server 的 `CODEX_WEB_SERVER_URL`（JY 桥接取 token 用）以及最终 navigate
/// 的 URL，任何一处与新端口不一致都会表现为「窗口能开但接口 401 / 白屏」。
pub fn assign_ports(cfg: &mut ShellConfig, data_dir: &Path) {
    let preferred = cfg.port;
    if !port_available(preferred) {
        wait_port_free(preferred, Duration::from_millis(1500));
    }
    let mut web_candidates: Vec<u16> = Vec::new();
    push_unique(&mut web_candidates, preferred);
    if let Some(last) = last_web_port(data_dir) {
        push_unique(&mut web_candidates, last);
    }
    for step in 1..=PORT_CANDIDATE_STEPS {
        if let Some(port) = preferred.checked_add(step) {
            push_unique(&mut web_candidates, port);
        }
    }
    let web_port = first_available(&web_candidates)
        .or_else(|| ephemeral_port(&[]))
        .unwrap_or(preferred);

    if web_port == preferred {
        log::info!("web port {web_port} available, using it");
    } else {
        let occupant = port_occupant(preferred).unwrap_or_else(|| "unknown process".to_string());
        log::warn!(
            "web port {preferred} is in use ({occupant}); switched to {web_port} and the window loads it"
        );
    }
    cfg.port = web_port;
    remember_web_port(data_dir, web_port);

    // 上游 app-server：只处理本机 host；远端地址不动。
    let Some(upstream_port) = ws_loopback_port(&cfg.upstream_ws) else {
        return;
    };
    if !port_available(upstream_port) {
        wait_port_free(upstream_port, Duration::from_millis(1500));
    }
    if port_available(upstream_port) {
        log::info!("upstream port {upstream_port} available, using it");
        return;
    }
    let avoid = [web_port];
    let mut upstream_candidates: Vec<u16> = Vec::new();
    for step in 0..=PORT_CANDIDATE_STEPS {
        if let Some(port) = upstream_port.checked_add(step) {
            push_unique(&mut upstream_candidates, port);
        }
    }
    let next = first_available(&upstream_candidates)
        .filter(|port| !avoid.contains(port))
        .or_else(|| ephemeral_port(&avoid));
    let occupant = port_occupant(upstream_port).unwrap_or_else(|| "unknown process".to_string());
    match next {
        Some(port) => {
            log::warn!("upstream port {upstream_port} is in use ({occupant}); switched to {port}");
            cfg.upstream_ws = ws_with_port(&cfg.upstream_ws, port);
        }
        None => log::error!(
            "upstream port {upstream_port} is in use ({occupant}) and no free port found; app-server may fail to start"
        ),
    }
}

#[cfg(test)]
mod port_tests {
    use super::{port_available, ws_loopback_port, ws_with_port};

    #[test]
    fn ws_port_roundtrip_keeps_scheme_host_path() {
        assert_eq!(
            ws_with_port("ws://127.0.0.1:18705", 18706),
            "ws://127.0.0.1:18706"
        );
        assert_eq!(
            ws_with_port("ws://127.0.0.1:18705/rpc", 40000),
            "ws://127.0.0.1:40000/rpc"
        );
        assert_eq!(
            ws_with_port("wss://localhost:18705/a/b", 5000),
            "wss://localhost:5000/a/b"
        );
    }

    #[test]
    fn ws_port_only_for_loopback_hosts() {
        assert_eq!(ws_loopback_port("ws://127.0.0.1:18705"), Some(18705));
        assert_eq!(ws_loopback_port("ws://localhost:18705/x"), Some(18705));
        assert_eq!(ws_loopback_port("ws://10.0.0.5:18705"), None);
        assert_eq!(ws_loopback_port("http://127.0.0.1:18705"), None);
    }

    #[test]
    fn bound_port_is_not_available() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0));
        let Ok(listener) = listener else {
            return;
        };
        let Ok(addr) = listener.local_addr() else {
            return;
        };
        assert!(
            !port_available(addr.port()),
            "listening port reported as free"
        );
    }
}

/// exe 所在目录（安装包内即 sidecar 与 `dist/` 的同级目录）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 定位安装包内置便携 pwsh 7（`tools/powershell/pwsh.exe`），供注入 app-server 的
/// `CODEX_POWERSHELL_PATH`。商店版 pwsh 是 0 字节执行别名，受限令牌沙箱起不来，
/// 回退链上缺真 pwsh 时只能落系统 5.1；内置便携版让沙箱直接命中 7 代。
/// 顺序：exe 同目录（安装包 resources 落点）→ 仓库 `src-tauri/tools/`（dev 已 staging 时）。
/// 已有人工设置的 `CODEX_POWERSHELL_PATH` 且文件存在时尊重它，不覆盖。
pub fn resolve_bundled_pwsh() -> Option<String> {
    if let Ok(existing) = std::env::var("CODEX_POWERSHELL_PATH") {
        if !existing.trim().is_empty() && Path::new(&existing).is_file() {
            return Some(existing);
        }
    }
    let mut candidates = vec![exe_dir().join("tools").join("powershell").join("pwsh.exe")];
    if let Some(root) = repo_root() {
        candidates.push(
            root.join("src-tauri")
                .join("tools")
                .join("powershell")
                .join("pwsh.exe"),
        );
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| p.to_string_lossy().to_string())
}

fn bundled_python_candidate_from_dir(dir: &Path) -> PathBuf {
    dir.join("tools").join("python").join("python.exe")
}

/// 定位安装包内置便携 Python（`tools/python/python.exe`，官方 embeddable + 预装办公依赖）。
/// 顺序与 `resolve_bundled_pwsh` 同口径：exe 同目录 → 仓库 `src-tauri/tools/`。
pub fn resolve_bundled_python_dir() -> Option<PathBuf> {
    let mut candidates = vec![bundled_python_candidate_from_dir(&exe_dir())];
    if let Some(root) = repo_root() {
        candidates.push(bundled_python_candidate_from_dir(&root.join("src-tauri")));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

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
/// 存在则系统优先（venv/conda/既有安装不动），不存在才由内置便携版兜底。
pub fn path_has_system_python(path_value: &str) -> bool {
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

/// 安装目录 `log/`：`web-build-tauri` 产物的默认运行日志目录。
///
/// 外壳控制台日志（tauri-plugin-log `Folder` target）与子进程文件日志
///（`CODEX_LOG_DIR` 透传给 sidecar，见 `Sidecars::spawn`）都落这里。
/// 只读目录（Program Files）下建不出来也只是 best-effort，调用方忽略错误。
pub fn install_log_dir() -> PathBuf {
    exe_dir().join("log")
}

/// 本地日期 `YYYY-MM-DD`：日志按天拆分的文件名后缀。
///
/// 用 `chrono::Local` 取本地时区，避免 UTC 跨天与用户体感差一天。
/// 取不到本地时间时回退到 `unknown-date`，保证文件名恒合法。
pub fn local_date_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 外壳日志文件名（不带扩展名）：`WarrenQ F1-YYYY-MM-DD`。
pub fn desktop_log_file_name(date: &str) -> String {
    let d = date.trim();
    if d.is_empty() {
        "WarrenQ F1".to_string()
    } else {
        format!("WarrenQ F1-{d}")
    }
}

/// 新文件预写 UTF-8 BOM：记事本/PowerShell 按 GBK 打开无 BOM 文件会乱码。
///
/// 已存在非空文件不碰；创建/写 BOM 失败一律忽略（best-effort）。
pub fn ensure_file_with_bom(path: &Path) {
    let need_bom = std::fs::metadata(path)
        .map(|m| m.len() == 0)
        .unwrap_or(true);
    if !need_bom {
        return;
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = f.write_all(b"\xef\xbb\xbf");
    }
}

/// 仓库根：从 exe 目录往上找，直到发现 `codex-rs` + `web` 两个目录（`tauri dev` 场景）。
fn repo_root() -> Option<PathBuf> {
    let mut cur = exe_dir();
    for _ in 0..6 {
        if cur.join("codex-rs").is_dir() && cur.join("web").is_dir() {
            return Some(cur);
        }
        if !cur.pop() {
            break;
        }
    }
    std::env::current_dir()
        .ok()
        .filter(|d| d.join("codex-rs").is_dir() && d.join("web").is_dir())
}

fn exe_name(stem: &str) -> String {
    if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    }
}

/// 定位 sidecar 二进制：安装包同目录 → 仓库各 target 目录（dev/未打包场景）。
pub fn resolve_binary(stem: &str) -> Result<PathBuf, String> {
    let name = exe_name(stem);
    let mut candidates = vec![exe_dir().join(&name)];
    if let Some(root) = repo_root() {
        candidates.push(root.join("dist").join("prod").join(&name));
        candidates.push(
            root.join("codex-rs")
                .join("target")
                .join("release")
                .join(&name),
        );
        candidates.push(
            root.join("codex-rs")
                .join("target")
                .join("debug")
                .join(&name),
        );
        candidates.push(
            root.join("web")
                .join("server")
                .join("target")
                .join("release")
                .join(&name),
        );
        candidates.push(
            root.join("web")
                .join("server")
                .join("target")
                .join("debug")
                .join(&name),
        );
    }
    for c in &candidates {
        if c.is_file() {
            return Ok(c.clone());
        }
    }
    let tried: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
    Err(format!(
        "{stem} not found. Run web-build-prod.bat first (or `cargo build --release`).\n  tried:\n    {}",
        tried.join("\n    ")
    ))
}

/// 定位前端 dist（`index.html` 所在目录）：resource/exe 同目录 → 仓库 `web/server/dist` → `dist/prod/dist`。
/// `resource_dir` = `app.path().resource_dir()`（Windows NSIS 下与 exe 同目录）。
/// 兼容 map 形态 `dist/`、list 形态 `_up_/web/server/dist`、flat 形态（资源根即 dist）。
/// 带 resource_dir 的完整定位（安装包场景传 `Some`；`tauri dev`/单测传 `None` 走旧逻辑）。
pub fn resolve_dist_dir_with_resource(resource_dir: Option<&Path>) -> PathBuf {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(r) = resource_dir {
        let plain = plain_path(r);
        candidates.push(plain.join("dist"));
        candidates.push(plain.join("_up_").join("web").join("server").join("dist"));
        // flat 形态：resources 根直接就是 dist 内容。
        candidates.push(plain.clone());
    }
    candidates.push(exe_dir().join("dist"));
    if let Some(root) = repo_root() {
        candidates.push(root.join("web").join("server").join("dist"));
        candidates.push(root.join("dist").join("prod").join("dist"));
    }
    for c in &candidates {
        if c.join("index.html").is_file() {
            return c.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("dist"))
}

/// Tauri `resource_dir()` 在 Windows 下返回 verbatim 路径（`\\?\C:\...`），
/// 直接传给子进程 `--static-dir` 会导致 axum `ServeDir` 找不到目录。
/// 这里剥掉前缀，还原为普通盘符路径。
fn plain_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        p.to_path_buf()
    }
}

#[cfg(test)]
mod daily_log_tests {
    use super::{
        bundled_python_candidate_from_dir, desktop_log_file_name, local_date_string,
        path_has_system_python,
    };

    #[test]
    fn desktop_name_is_dated() {
        let d = local_date_string();
        assert_eq!(d.len(), 10, "YYYY-MM-DD len");
        let name = desktop_log_file_name(&d);
        assert!(name.starts_with("WarrenQ F1-"), "name={name}");
        assert!(name.contains(&d), "name={name} date={d}");
        // lossy 解码永不丢行：坏字节替换为 U+FFFD 而不是 break。
        let broken = vec![0xe4, 0xb8, 0xad, 0xff, 0x0a];
        let text = String::from_utf8_lossy(&broken);
        assert!(text.contains("中"));
        assert!(text.contains("\u{fffd}"));
    }

    #[test]
    fn system_python_detection_skips_store_stubs() {
        // 商店别名段里的桩不算系统 Python（干净机应走内置兜底）。
        assert!(!path_has_system_python(
            r"C:\Users\x\AppData\Local\Microsoft\WindowsApps;C:\Windows\System32"
        ));
        assert!(!path_has_system_python(""));
        // 真目录里的非空 python.exe 算系统 Python（系统优先，不注入 JY_PYTHON）。
        let dir = std::env::temp_dir().join("wq-py-probe-test");
        let _ = std::fs::create_dir_all(&dir);
        let exe = dir.join("python.exe");
        let _ = std::fs::write(&exe, b"MZ-real-interpreter");
        assert!(path_has_system_python(&dir.to_string_lossy()));
        let _ = std::fs::remove_file(&exe);
        assert!(!path_has_system_python(&dir.to_string_lossy()));
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn bundled_python_candidate_is_under_tools_python() {
        let candidate = bundled_python_candidate_from_dir(std::path::Path::new(r"C:\app"));
        assert_eq!(
            candidate,
            std::path::Path::new(r"C:\app\tools\python\python.exe").to_path_buf()
        );
    }
}
