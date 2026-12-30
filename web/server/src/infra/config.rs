//! 启动配置：CLI 参数 + 环境变量回退。
//!
//! 后续要加鉴权/数据存储配置时往 [`ServerConfig`] 加字段即可，
//! 路由和前端不用动。字段全部有 env 回退，保证单命令可启动。

use std::io;
use std::path::{Path, PathBuf};

/// 默认端口 / 上游 / Vite 地址。
pub const DEFAULT_PORT: u16 = 21956;
pub const DEFAULT_UPSTREAM_WS: &str = "ws://127.0.0.1:18705";
pub const DEFAULT_VITE_URL: &str = "http://127.0.0.1:5173";

/// 一条前缀转发规则（类似 Vite `server.proxy` 的单条配置）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProxyRule {
    /// 路径首段，不含斜杠，如 `group1`。
    pub prefix: String,
    /// 目标基址，如 `https://test.webhome.in.gildata.com`。
    /// `None` = 保留路由但未配置目标（请求回 502）。
    pub target: Option<String>,
}

/// 不能被前缀转发占用的首段（会与现有路由/静态资源冲突）。
const RESERVED_PROXY_PREFIXES: [&str; 6] =
    ["api", "rpc", "healthz", "readyz", "__vite_hmr", "assets"];

/// 服务启动配置。
pub struct ServerConfig {
    /// 监听端口。
    pub port: u16,
    /// 托管的静态目录（prod 用，dev 下可不存在）。
    pub static_dir: PathBuf,
    /// 工作区小表 JSON 文件。
    pub data_file: PathBuf,
    /// 定时任务表 JSON 文件（运行日志落 `{cron_file}.runs.json`）。
    pub cron_file: PathBuf,
    /// 渠道绑定表 JSON 文件（`chatId -> Binding`）。
    pub channels_file: PathBuf,
    /// 专家本地源目录（`<slug>/{agent.json,AGENTS.md}`，`CODEX_EXPERTS_DIR`）。
    pub experts_dir: PathBuf,
    /// 专家近期表 JSON 文件（`CODEX_WEB_EXPERTS_FILE`，默认 `web-experts-recent.json`）。
    pub experts_recent_file: PathBuf,
    /// 专家注册表 JSON 文件（`CODEX_WEB_EXPERTS_REGISTRY_FILE`，默认 `web-experts.json`）。
    pub experts_registry_file: PathBuf,
    /// 默认注册表缺失时可读取的同目录种子。
    pub experts_registry_seed_file: Option<PathBuf>,
    /// MCP 服务配置 JSON 文件（`CODEX_WEB_MCP_FILE`，默认 `web-mcp.json`）。
    pub mcp_file: PathBuf,
    /// 默认 MCP 配置缺失时可读取的同目录种子。
    pub mcp_seed_file: Option<PathBuf>,
    /// 自定义模型 Provider JSON 文件（`CODEX_WEB_MODEL_PROVIDERS_FILE`，默认 `web-model-providers.json`）。
    pub model_providers_file: PathBuf,
    /// 上游 Codex 家目录（`WQCODE_WEB_CODEX_HOME` > `CODEX_WEB_CODEX_HOME` > `WQCODE_HOME` > `CODEX_HOME` > `~/.wqcode`，与 `utils/home-dir` 同口径）。
    /// 写穿目标为 `{codex_home}/config.toml [mcp_servers.*]`。
    pub codex_home: PathBuf,
    /// 上游 app-server WS 地址。
    pub upstream_ws: String,
    /// 是否开发模式：自动拉起 Vite 并由本服务统一代理前端。
    pub dev: bool,
    /// Vite dev HTTP 地址（dev 代理目标）。
    pub vite_url: String,
    /// dev 自拉起 vite 用的 pnpm 脚本名（默认 `dev`；`dev:test` 读 `.env.test`）。
    /// CLI `--vite-script` / env `$CODEX_VITE_SCRIPT`。
    pub vite_script: String,
    /// UI 源码目录（dev 拉起 `pnpm dev` 用）。
    pub ui_dir: PathBuf,
    /// 可选鉴权 token（`--auth-token` / `$CODEX_AUTH_TOKEN`），为空=关闭鉴权。
    pub auth_token: Option<String>,
    /// gildata 上游基址（`--gildata-base-url` / `$GILDATA_BASE_URL`，缺失回退 `$GILDATA_FRONT_BASE_URL` 兼容旧配置），
    /// 如 `https://test.webhome.in.gildata.com/cloudtest`。登录/模型/skill/expert 族用此基址直拼。
    /// `None` = 未配置，gildata 转发路由回 502。
    pub gildata_base_url: Option<String>,
    /// gildata 前端基址（`--gildata-front-base-url` / `$GILDATA_FRONT_BASE_URL`），
    /// 如 `https://test.webhome.in.gildata.com`。terminalWQ/交易日历族只用此基址的 origin。
    /// `None` = 未配置，terminal 族回 502（不回退 BASE，避免 `:8082` 误打 HTTPS 端口）。
    pub gildata_front_base_url: Option<String>,
    /// AI 网关基址（`$GILDATA_AI_BASE_URL` > `$GILDATA_SHIM_BASE_URL`，已含服务前缀，直接拼 `/responses`）。
    /// 仅供标题生成直连模型用（口径镜像 app-server 的 `gildata_base_url_from_env`，
    /// web-server 是独立 crate 不能依赖 `model-provider-info`，故在此复刻优先级）。
    /// `None` 时标题链路回退 `{gildata_base_url}/assistant/v2`，再无则生产默认（标题模块内）。
    pub gildata_ai_base_url: Option<String>,
    /// AI 网关鉴权头风格覆写（`$GILDATA_AI_AUTH_STYLE`：`raw`/`bearer`），缺省按基址自动判定（标题模块内）。
    pub gildata_ai_auth_style: Option<String>,
    /// 前缀转发规则（`--proxy-target prefix=target` / `$CODEX_WEB_PROXY_TARGETS`）。
    /// 默认始终包含 `group1`：有 gildata 基址时目标为其 origin，否则 `target=None`（回 502）。
    pub proxy_rules: Vec<ProxyRule>,
    /// 渠道内 IM 授权：`true` = `command/file` 两类转 IM 文本人工（`Y/N/YS/NS`），
    /// `false` = 一律拒绝（默认保现状）。`--channels-approval` / `$CODEX_CHANNELS_APPROVAL=prompt`。
    pub channels_approval: bool,
    /// 内部接口可选口令（`--internal-token` / `$CODEX_INTERNAL_TOKEN`）。
    pub internal_token: Option<String>,
    /// 统一 IO 请求日志开关（`--io-log` / `--no-io-log` / `$CODEX_IO_LOG`，缺省 true 记录）。
    pub io_log_enabled: bool,
}

/// 解析 CLI + env，行为与旧 `parse_args` 兼容，新增 `--dev*` 旗标。
pub fn parse_args() -> ServerConfig {
    let mut port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let mut static_dir =
        std::env::var("CODEX_WEB_STATIC_DIR").unwrap_or_else(|_| "dist".to_string());
    let mut data_file =
        std::env::var("CODEX_WEB_DATA_FILE").unwrap_or_else(|_| "web-workspaces.json".to_string());
    let mut cron_file =
        std::env::var("CODEX_WEB_CRON_FILE").unwrap_or_else(|_| "web-cron.json".to_string());
    let mut channels_file = std::env::var("CODEX_WEB_CHANNELS_FILE")
        .unwrap_or_else(|_| "web-channels.json".to_string());
    let mut experts_dir =
        std::env::var("CODEX_EXPERTS_DIR").unwrap_or_else(|_| "web-experts".to_string());
    let mut experts_recent_file = std::env::var("CODEX_WEB_EXPERTS_FILE")
        .unwrap_or_else(|_| "web-experts-recent.json".to_string());
    let mut experts_registry_file = std::env::var("CODEX_WEB_EXPERTS_REGISTRY_FILE").ok();
    let mut mcp_file = std::env::var("CODEX_WEB_MCP_FILE").ok();
    let mut model_providers_file = std::env::var("CODEX_WEB_MODEL_PROVIDERS_FILE")
        .unwrap_or_else(|_| "web-model-providers.json".to_string());
    let mut codex_home_cli: Option<String> = std::env::var("WQCODE_WEB_CODEX_HOME")
        .ok()
        .or_else(|| std::env::var("CODEX_WEB_CODEX_HOME").ok());
    let mut upstream_ws =
        std::env::var("CODEX_APP_SERVER_WS").unwrap_or_else(|_| DEFAULT_UPSTREAM_WS.to_string());
    let mut dev = std::env::var("CODEX_WEB_DEV")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mut vite_url =
        std::env::var("CODEX_VITE_URL").unwrap_or_else(|_| DEFAULT_VITE_URL.to_string());
    let mut vite_script = std::env::var("CODEX_VITE_SCRIPT").unwrap_or_else(|_| "dev".to_string());
    if vite_script.trim().is_empty() {
        vite_script = "dev".to_string();
    }
    let mut ui_dir_cli: Option<String> = std::env::var("CODEX_WEB_UI_DIR").ok();
    let mut auth_token: Option<String> = std::env::var("CODEX_AUTH_TOKEN").ok();
    let mut gildata_base_url: Option<String> = std::env::var("GILDATA_BASE_URL")
        .ok()
        .or_else(|| std::env::var("GILDATA_FRONT_BASE_URL").ok());
    let mut gildata_front_base_url: Option<String> = std::env::var("GILDATA_FRONT_BASE_URL").ok();
    // AI 基址优先级与 app-server `gildata_base_url_from_env` 一致：AI env > SHIM env（`off` = 未设）。
    let gildata_ai_base_url: Option<String> = std::env::var("GILDATA_AI_BASE_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| {
            std::env::var("GILDATA_SHIM_BASE_URL")
                .ok()
                .map(|v| v.trim().trim_end_matches('/').to_string())
                .filter(|v| !v.is_empty() && v != "off")
        });
    let gildata_ai_auth_style: Option<String> = std::env::var("GILDATA_AI_AUTH_STYLE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let mut proxy_rules = proxy_rules_from_env();
    let mut proxy_targets_cli: Vec<String> = Vec::new();
    let mut channels_approval = crate::channels::approval::approval_prompt_from_env();
    let mut internal_token: Option<String> = std::env::var("CODEX_INTERNAL_TOKEN").ok();
    let mut io_log_enabled = crate::infra::io_log::io_log_enabled_from_env();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                if let Some(v) = args.get(i + 1).and_then(|v| v.parse().ok()) {
                    port = v;
                    i += 1;
                }
            }
            "--static-dir" => {
                if let Some(v) = args.get(i + 1) {
                    static_dir.clone_from(v);
                    i += 1;
                }
            }
            "--data-file" => {
                if let Some(v) = args.get(i + 1) {
                    data_file.clone_from(v);
                    i += 1;
                }
            }
            "--cron-file" => {
                if let Some(v) = args.get(i + 1) {
                    cron_file.clone_from(v);
                    i += 1;
                }
            }
            "--channels-file" => {
                if let Some(v) = args.get(i + 1) {
                    channels_file.clone_from(v);
                    i += 1;
                }
            }
            "--experts-dir" => {
                if let Some(v) = args.get(i + 1) {
                    experts_dir.clone_from(v);
                    i += 1;
                }
            }
            "--experts-recent-file" => {
                if let Some(v) = args.get(i + 1) {
                    experts_recent_file.clone_from(v);
                    i += 1;
                }
            }
            "--experts-registry-file" => {
                if let Some(v) = args.get(i + 1) {
                    experts_registry_file = Some(v.clone());
                    i += 1;
                }
            }
            "--mcp-file" => {
                if let Some(v) = args.get(i + 1) {
                    mcp_file = Some(v.clone());
                    i += 1;
                }
            }
            "--model-providers-file" => {
                if let Some(v) = args.get(i + 1) {
                    model_providers_file.clone_from(v);
                    i += 1;
                }
            }
            "--wqcode-home" | "--codex-home" => {
                if let Some(v) = args.get(i + 1) {
                    codex_home_cli = Some(v.clone());
                    i += 1;
                }
            }
            "--app-server-ws" => {
                if let Some(v) = args.get(i + 1) {
                    upstream_ws.clone_from(v);
                    i += 1;
                }
            }
            "--dev" => {
                dev = true;
            }
            "--vite-url" => {
                if let Some(v) = args.get(i + 1) {
                    vite_url.clone_from(v);
                    i += 1;
                }
            }
            "--vite-script" => {
                if let Some(v) = args.get(i + 1) {
                    if !v.trim().is_empty() {
                        vite_script.clone_from(v);
                    }
                    i += 1;
                }
            }
            "--ui-dir" => {
                if let Some(v) = args.get(i + 1) {
                    ui_dir_cli = Some(v.clone());
                    i += 1;
                }
            }
            "--auth-token" => {
                if let Some(v) = args.get(i + 1) {
                    auth_token = Some(v.clone());
                    i += 1;
                }
            }
            "--gildata-base-url" => {
                if let Some(v) = args.get(i + 1) {
                    gildata_base_url = Some(v.clone());
                    i += 1;
                }
            }
            "--gildata-front-base-url" => {
                if let Some(v) = args.get(i + 1) {
                    gildata_front_base_url = Some(v.clone());
                    i += 1;
                }
            }
            "--proxy-target" => {
                if let Some(v) = args.get(i + 1) {
                    proxy_targets_cli.push(v.clone());
                    i += 1;
                }
            }
            "--channels-approval" => {
                // 显式开渠道内 IM 授权；`--channels-approval=deny|0|false` 可显式关。
                if let Some(v) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                    let t = v.trim().to_lowercase();
                    channels_approval = t == "prompt"
                        || t == "1"
                        || t == "true"
                        || t == "yes"
                        || t == "y"
                        || t == "on";
                    i += 1;
                } else {
                    channels_approval = true;
                }
            }
            "--internal-token" => {
                if let Some(v) = args.get(i + 1) {
                    internal_token = Some(v.clone());
                    i += 1;
                }
            }
            "--io-log" => {
                if let Some(v) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                    let t = v.trim().to_ascii_lowercase();
                    io_log_enabled = !matches!(
                        t.as_str(),
                        "0" | "false" | "no" | "off" | "n" | "disable" | "disabled"
                    );
                    i += 1;
                } else {
                    io_log_enabled = true;
                }
            }
            "--no-io-log" => {
                io_log_enabled = false;
            }
            "--help" | "-h" => {
                eprintln!(
                    "usage: codex-web-server [--port 21956] [--static-dir ./dist] \
                      [--data-file ./web-workspaces.json] [--cron-file ./web-cron.json] [--app-server-ws ws://127.0.0.1:18705] \
                     [--dev] [--vite-url http://127.0.0.1:5173] [--vite-script dev] [--ui-dir ../ui] [--auth-token TOKEN] \
                     [--gildata-base-url https://pure.warrenq.com/cloudtest] \
                     [--gildata-front-base-url https://test.webhome.in.gildata.com] \
                     [--proxy-target group1=https://test.webhome.in.gildata.com]... \
                     [--channels-approval [prompt|deny]] [--internal-token TOKEN] \
                     [--io-log [1|0]] [--no-io-log]"
                );
                std::process::exit(0);
            }
            _ => {}
        }
        i += 1;
    }

    for raw in proxy_targets_cli {
        match parse_proxy_rule(&raw) {
            Some(rule) => upsert_proxy_rule(&mut proxy_rules, rule),
            None => tracing::warn!(
                "ignore invalid --proxy-target {raw} (expected prefix=http(s)://host[:port][/base])"
            ),
        }
    }
    // 默认行为保持不变：/group1 转发到 gildata origin；显式配置 group1 时以显式规则为准。
    if !proxy_rules.iter().any(|r| r.prefix == "group1") {
        proxy_rules.push(ProxyRule {
            prefix: "group1".to_string(),
            target: gildata_base_url.as_deref().and_then(origin_of_url),
        });
    }

    let static_dir = resolve_static_dir(static_dir);
    let ui_dir = resolve_ui_dir(ui_dir_cli);
    let codex_home = resolve_codex_home(codex_home_cli);
    let (experts_registry_file, experts_registry_seed_file) = resolve_seeded_json_file(
        experts_registry_file,
        "web-experts.json",
        "web-experts.default.json",
    );
    let (mcp_file, mcp_seed_file) =
        resolve_seeded_json_file(mcp_file, "web-mcp.json", "web-mcp.default.json");
    ServerConfig {
        port,
        static_dir,
        data_file: PathBuf::from(data_file),
        cron_file: PathBuf::from(cron_file),
        channels_file: PathBuf::from(channels_file),
        experts_dir: resolve_experts_dir(experts_dir),
        experts_recent_file: PathBuf::from(experts_recent_file),
        experts_registry_file,
        experts_registry_seed_file,
        mcp_file,
        mcp_seed_file,
        model_providers_file: PathBuf::from(model_providers_file),
        codex_home,
        upstream_ws,
        dev,
        vite_url,
        vite_script,
        ui_dir,
        auth_token,
        gildata_base_url: gildata_base_url.map(|v| v.trim().trim_end_matches('/').to_string()),
        gildata_front_base_url: gildata_front_base_url
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty()),
        gildata_ai_base_url,
        gildata_ai_auth_style,
        proxy_rules,
        channels_approval,
        internal_token: internal_token
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        io_log_enabled,
    }
}

fn resolve_seeded_json_file(
    configured_path: Option<String>,
    default_path: &str,
    seed_name: &str,
) -> (PathBuf, Option<PathBuf>) {
    if let Some(path) = configured_path {
        return (PathBuf::from(path), None);
    }
    let path = PathBuf::from(default_path);
    let seed_path = path.with_file_name(seed_name);
    (path, Some(seed_path))
}

/// Read the local file first. A missing default file can use a read-only seed.
pub(crate) fn read_seeded_json(path: &Path, seed_path: Option<&Path>) -> io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            seed_path.map_or(Err(error), std::fs::read)
        }
        result => result,
    }
}

/// 解析一条 `prefix=target` 规则；非法/保留前缀返回 `None`。
pub fn parse_proxy_rule(raw: &str) -> Option<ProxyRule> {
    let (prefix, target) = raw.split_once('=')?;
    let prefix = normalize_proxy_prefix(prefix)?;
    if RESERVED_PROXY_PREFIXES.contains(&prefix.as_str()) {
        return None;
    }
    let target = target.trim().trim_end_matches('/');
    if target.is_empty() || !(target.starts_with("http://") || target.starts_with("https://")) {
        return None;
    }
    Some(ProxyRule {
        prefix,
        target: Some(target.to_string()),
    })
}

/// 规范化前缀：去掉首尾斜杠，只允许单段安全字符。
fn normalize_proxy_prefix(raw: &str) -> Option<String> {
    let prefix = raw.trim().trim_matches('/');
    if prefix.is_empty()
        || prefix == "."
        || prefix == ".."
        || prefix.contains('/')
        || !prefix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(prefix.to_string())
}

/// 同前缀后配置覆盖先配置（env 先、CLI 后）。
fn upsert_proxy_rule(rules: &mut Vec<ProxyRule>, rule: ProxyRule) {
    if let Some(existing) = rules.iter_mut().find(|r| r.prefix == rule.prefix) {
        *existing = rule;
    } else {
        rules.push(rule);
    }
}

/// `$CODEX_WEB_PROXY_TARGETS`：逗号分隔的 `prefix=target` 列表。
fn proxy_rules_from_env() -> Vec<ProxyRule> {
    let Ok(raw) = std::env::var("CODEX_WEB_PROXY_TARGETS") else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match parse_proxy_rule(part) {
            Some(rule) => upsert_proxy_rule(&mut rules, rule),
            None => tracing::warn!(
                "ignore invalid CODEX_WEB_PROXY_TARGETS entry {part} \
                 (expected prefix=http(s)://host[:port][/base])"
            ),
        }
    }
    rules
}

/// 从 `https://host/prefix` 形态基址取 origin（`https://host`），terminalWQ 族用。
/// 非 http(s) 或 host 为空时返回 `None`（调用方回 502，不启动失败）。
pub fn origin_of_url(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches('/');
    let (scheme, rest) = raw.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = rest.split('/').next().filter(|h| !h.is_empty())?;
    Some(format!("{scheme}://{host}"))
}

/// 专家目录双 cwd 兜底：`web-dev.bat` 从仓库根 `cargo run` 时 cwd=仓库根，
/// 缺省 `web-experts` 会误解析到 `<repo>/web-experts`（不存在），真数据在
/// `web/server/web-experts`；`cd web/server` 启动时反之。与 `resolve_static_dir` 同口径，
/// 仅做存在性探测，不改协议与行为。
fn resolve_experts_dir(raw: String) -> PathBuf {
    let p = PathBuf::from(raw.trim());
    if p.exists() {
        return p;
    }
    if !p.is_absolute() {
        let alt = PathBuf::from("web/server").join(&p);
        if alt.exists() {
            return alt;
        }
        if let Ok(stripped) = p.strip_prefix("web/server") {
            let rel = stripped.to_path_buf();
            if rel.exists() {
                return rel;
            }
        }
    }
    p
}

/// 兼容两种 cwd：`web/server` 下跑（`dist`）和仓库根下跑（`web/server/dist`）。
fn resolve_static_dir(cli: String) -> PathBuf {
    let p = PathBuf::from(&cli);
    if p.exists() {
        return p;
    }
    if !p.is_absolute() {
        let alt = PathBuf::from("web/server").join(&cli);
        if alt.exists() {
            return alt;
        }
    }
    p
}

/// 兼容两种 cwd：`web/server` 下（`../ui`）和仓库根下（`web/ui`）。
fn resolve_ui_dir(cli: Option<String>) -> PathBuf {
    if let Some(v) = cli {
        return PathBuf::from(v);
    }
    for cand in [
        "../ui/package.json",
        "web/ui/package.json",
        "ui/package.json",
    ] {
        if std::path::Path::new(cand).exists() {
            if let Some(parent) = std::path::Path::new(cand).parent() {
                return parent.to_path_buf();
            }
        }
    }
    PathBuf::from("../ui")
}

/// 上游家目录（`WQCODE_WEB_CODEX_HOME` > `CODEX_WEB_CODEX_HOME` > `--wqcode-home` > `WQCODE_HOME` > `CODEX_HOME` > `~/.wqcode`）。
/// 与 `codex-rs/utils/home-dir` 同口径；启动期不校验存在，写穿时再报错。
fn resolve_codex_home(cli: Option<String>) -> PathBuf {
    if let Some(v) = cli {
        let t = v.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    if let Ok(v) = std::env::var("WQCODE_HOME") {
        let t = v.trim().to_string();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    if let Ok(v) = std::env::var("CODEX_HOME") {
        let t = v.trim().to_string();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
    {
        return home.join(".wqcode");
    }
    PathBuf::from(".wqcode")
}

/// 项目级点目录名单一来源（`$WQCODE_DOT_DIR`，缺省 `.wqcode`）。
/// 与 `codex-rs/config/src/project_dot_dir.rs` 同名同口径双写（web-server 未依赖 codex-config）；
/// 改名只改环境变量：`WQCODE_DOT_DIR=.xxx` 则落盘/扫描/项目配置发现全切到 `.xxx`。
pub const DEFAULT_PROJECT_DOT_DIR: &str = ".wqcode";
/// 覆盖项目点目录的环境变量名。
pub const PROJECT_DOT_DIR_ENV: &str = "WQCODE_DOT_DIR";

fn is_valid_project_dot_dir(raw: &str) -> bool {
    if raw.len() < 2 || !raw.starts_with('.') {
        return false;
    }
    if raw == "." || raw == ".." {
        return false;
    }
    for ch in raw.chars() {
        if ch == '/' || ch == '\\' || ch == ':' || ch.is_control() {
            return false;
        }
    }
    true
}

/// 读取 `$WQCODE_DOT_DIR`，非法/缺省回退 `.wqcode`。
pub fn project_dot_dir() -> String {
    normalize_project_dot_dir(
        std::env::var(PROJECT_DOT_DIR_ENV)
            .ok()
            .map(|v| v.trim().to_string()),
    )
}

fn normalize_project_dot_dir(raw: Option<String>) -> String {
    raw.map(|v| v.trim().to_string())
        .filter(|v| is_valid_project_dot_dir(v))
        .unwrap_or_else(|| DEFAULT_PROJECT_DOT_DIR.to_string())
}

/// `root` 参数/回参用的去点 id（如 `.wqcode` -> `wqcode`）。
pub fn project_dot_dir_id() -> String {
    normalize_project_dot_id(&project_dot_dir())
}

fn normalize_project_dot_id(dot_dir: &str) -> String {
    dot_dir
        .strip_prefix('.')
        .unwrap_or(DEFAULT_PROJECT_DOT_DIR)
        .to_string()
}

/// 默认工具区名（应用初始化保证存在）。
pub const DEFAULT_WORKSPACE_NAME: &str = "小Q";

/// 默认工具区目录：`~/.qwcode/workspace`（`$WQCODE_WORKSPACE_DIR` 可覆盖，相对路径按 cwd 解析）。
/// 与现有 `.wqcode` 口径解耦：明确要求 `.qwcode/workspace`，故不复用 `codex_home`。
pub fn default_workspace_dir() -> PathBuf {
    if let Ok(v) = std::env::var("WQCODE_WORKSPACE_DIR") {
        let t = v.trim().to_string();
        if !t.is_empty() {
            let p = PathBuf::from(t);
            if p.is_absolute() {
                return p;
            }
            if let Ok(cwd) = std::env::current_dir() {
                return cwd.join(p);
            }
            return p;
        }
    }
    if let Some(home) = std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
    {
        return home.join(".qwcode").join("workspace");
    }
    if let Ok(cwd) = std::env::current_dir() {
        return cwd.join(".qwcode").join("workspace");
    }
    PathBuf::from(".qwcode").join("workspace")
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_project_dot_dir, normalize_project_dot_id, origin_of_url, parse_proxy_rule,
        resolve_seeded_json_file, upsert_proxy_rule, ProxyRule,
    };
    use std::path::PathBuf;

    #[test]
    fn seed_applies_only_without_a_configured_file() {
        let (path, seed) = resolve_seeded_json_file(None, "state/store.json", "store.default.json");
        assert_eq!(path, PathBuf::from("state/store.json"));
        assert_eq!(seed, Some(PathBuf::from("state/store.default.json")));

        let (path, seed) = resolve_seeded_json_file(
            Some("state/store.json".to_string()),
            "state/store.json",
            "store.default.json",
        );
        assert_eq!(path, PathBuf::from("state/store.json"));
        assert_eq!(seed, None);
    }

    #[test]
    fn parses_proxy_rule_and_normalizes() {
        let Some(rule) = parse_proxy_rule(" /group2/ = http://127.0.0.1:8082/base/ ") else {
            panic!("expected valid proxy rule");
        };
        assert_eq!(rule.prefix, "group2");
        assert_eq!(rule.target.as_deref(), Some("http://127.0.0.1:8082/base"));
    }

    #[test]
    fn rejects_invalid_proxy_rules() {
        assert!(parse_proxy_rule("api=http://127.0.0.1:8082").is_none());
        assert!(parse_proxy_rule("group1=ftp://127.0.0.1").is_none());
        assert!(parse_proxy_rule("group1=").is_none());
        assert!(parse_proxy_rule("a/b=http://127.0.0.1").is_none());
        assert!(parse_proxy_rule("../x=http://127.0.0.1").is_none());
        assert!(parse_proxy_rule("group1").is_none());
    }

    #[test]
    fn later_rule_overrides_same_prefix() {
        let mut rules = Vec::new();
        upsert_proxy_rule(
            &mut rules,
            ProxyRule {
                prefix: "group1".to_string(),
                target: Some("http://a".to_string()),
            },
        );
        upsert_proxy_rule(
            &mut rules,
            ProxyRule {
                prefix: "group1".to_string(),
                target: Some("http://b".to_string()),
            },
        );
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].target.as_deref(), Some("http://b"));
    }

    #[test]
    fn derives_origin_from_gildata_base() {
        assert_eq!(
            origin_of_url("https://test.webhome.in.gildata.com/cloudtest").as_deref(),
            Some("https://test.webhome.in.gildata.com")
        );
    }

    #[test]
    fn normalizes_project_dot_dir_values() {
        assert_eq!(normalize_project_dot_dir(None), ".wqcode");
        assert_eq!(
            normalize_project_dot_dir(Some("  .mycode  ".to_string())),
            ".mycode"
        );
        assert_eq!(
            normalize_project_dot_dir(Some("wqcode".to_string())),
            ".wqcode"
        );
        assert_eq!(normalize_project_dot_id(".mycode"), "mycode");
    }
}
