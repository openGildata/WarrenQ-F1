//! Codex Web 单服务网关：托管 React `dist/` + 最小 workspace API。
//!
//! ```text
//! Browser --> 127.0.0.1:21956/ (唯一入口，dev/prod 同端口)
//!         --> 127.0.0.1:21956/api/workspaces (JSON 小表，见 store/)
//!         --> 127.0.0.1:21956/api/config (发现上游 app-server WS)
//!         --> 127.0.0.1:21956/api/upstream/{*rest} (单一入口：首段定上游族
//!             auth→{base}/oauth/v2/oauth/，platform→{base}/platform/v2/，
//!             skill→{base}/assistant/v2/skill/，
//!             expert→{base}/assistant/v2/expert/，terminal→{origin}/terminalWQ/；路径其余部分前端配置，见 handlers/gildata.rs)
//!         --> 127.0.0.1:21956/api/skills/* (市场 zip 安装/本地技能扫描/卸载，见 handlers/skills.rs)
//!         --> 127.0.0.1:21956/api/cron/* (定时任务 CRUD/手动跑/运行日志/调度快照，见 cron/)
//!         --> 127.0.0.1:21956/api/threads/{id}/title (首问超阈值时用当前模型生成标题，见 handlers/thread_title.rs)
//!         --> 127.0.0.1:21956/api/share/* (对话分享截图：capability/jobs/image，见 handlers/share.rs)
//!         --> 127.0.0.1:21956/api/media?path=<绝对路径>|url=<http(s)> (统一媒体直链：本地流式/远端透传，见 handlers/media.rs)
//!         --> 127.0.0.1:21956/group1/{*rest} (默认图片/附件：转发到 gildata origin
//!             同路径，GET/HEAD、免鉴权、流式响应，见 handlers/file_proxy.rs)
//!         --> 127.0.0.1:21956/{prefix}/{*rest} (CODEX_WEB_PROXY_TARGETS /
//!             --proxy-target 追加的多前缀→多目标规则，启动时挂载)
//!         --> 127.0.0.1:21956/rpc (WS 反向代理到 app-server，见 handlers/)
//!         --> 127.0.0.1:21956/__vite_hmr (dev 专线，WS 代理到 Vite，见 gateway/)
//!         --> 127.0.0.1:21956/healthz | /readyz
//! dev:  除 /api、/rpc、/healthz、/readyz 外全部 HTTP 代理到 Vite dev（见 gateway/frontend.rs），
//!       --dev 自动拉起 `pnpm dev` 子进程（见 gateway/dev.rs），保存即 HMR，无需 build。
//! prod: SPA fallback index.html（dist/ 缺失只 warn 占位）。
//! ```
//! Same-port `/rpc` keeps the browser same-origin (no `Origin` rejection,
//! no CORS): the server-to-server hop carries no `Origin` header, so the
//! app-server's `reject_requests_with_origin_header` middleware is bypassed
//! without touching `codex-rs/app-server-transport`.
//!
//! 目录划分（行为零差别，纯分类）：
//! - `infra/`：启动配置 + 共享状态 + 鉴权
//! - `store/`：工作区小表存储（后续换 sqlite 只改这里）
//! - `handlers/`：一域一文件（后续加域直接加文件，路由仍集中在此挂载）
//! - `gateway/`：WS 对泵 + 前端分发 + dev 自拉起
//!
//! 路由表集中在本文件（校验脚本只扫这里），不要散到各 handler。

mod channels;
mod cron;
mod experts;
mod gateway;
mod handlers;
mod infra;
mod store;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    extract::DefaultBodyLimit,
    routing::{delete, get, post},
    Router,
};
use tower_http::services::{ServeDir, ServeFile};

use cron::{ensure_cron_mcp_upstream, mcp_cron_get, mcp_cron_post};
use handlers::zd_login::{send_zd_login_sms, zd_login, ZdLoginService};
use handlers::{
    api_config, channel_webhook, channels_status, collect_feedback_logs, create_dingtalk_account,
    create_feishu_account, create_job, create_mcp_server, create_model_provider, create_share_job,
    create_wecom_account, create_workspace, cron_status, delete_dingtalk_account,
    delete_email_binding, delete_feishu_account, delete_gildata_session, delete_job,
    delete_mcp_server, delete_model_provider, delete_wecom_account, delete_weixin_account,
    delete_workspace, file_proxy, generate_thread_title, get_channel_binding, get_email_binding,
    get_email_config, get_expert_agents_md, get_job, get_mcp_server, get_model_provider,
    get_share_image, get_share_job, gildata_model_status, healthz, install_expert, install_skill,
    internal_gildata_token, list_channel_bindings, list_dingtalk_accounts, list_expert_categories,
    list_experts, list_feishu_accounts, list_jobs, list_local_skills, list_mcp_servers,
    list_model_providers, list_recent_experts, list_recent_files, list_runs, list_thread_ids,
    list_wecom_accounts, list_weixin_accounts, list_workspaces, mark_expert_summoned,
    mcp_upstream_status, media_proxy, open_skill_folder, refresh_mcp_servers, rpc_proxy_handler,
    run_job, save_gildata_session, send_email_code, set_email_config, set_expert_enabled,
    share_capability, skills::MAX_SKILL_ARCHIVE_BYTES, summon_expert, uninstall_expert,
    uninstall_skill, update_channel_binding_cwd, update_job, update_mcp_server,
    update_model_provider, upload_feedback_log, upstream_proxy, verify_email_binding,
    weixin_poll_qr, weixin_start_qr, weixin_verify_qr,
};
use infra::{auth::AuthConfig, config::parse_args, state::AppState};
use store::WorkspaceStore;

#[tokio::main]
async fn main() {
    // 未显式设 `RUST_LOG` 时默认 `info`：原来 `from_default_env()` 在桌面壳（不传 RUST_LOG）
    // 下只放 ERROR，`tracing::warn!` 一律被丢弃 —— 安装包里「Edge 后台截图失败，请重试」
    // 这类故障在 `log/` 里查不到任何线索。显式设置 RUST_LOG 仍然优先。
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    // 进程级 rustls CryptoProvider：reqwest 走 ring（rustls-tls）、feishu-ws 走 aws-lc-rs，
    // 两者特性统一后 rustls 无法自动判定，`tokio-tungstenite` 的 `ClientConfig::builder()`
    // 会直接 panic（"Could not automatically determine the process-level CryptoProvider"）。
    // 企微 wss 建连（注册校验/常驻 monitor/主动发送）全部走该路径，故启动时显式装一次。
    // 已装过返回 Err，忽略即可；不阻断启动（失败时只有 TLS 通道受影响）。
    if rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .is_err()
    {
        tracing::debug!("rustls crypto provider already installed");
    }

    let cfg = parse_args();
    // Windows 沙箱运行器默认值：`[windows] sandbox = "unelevated"` 缺失会让
    // workspace-write 被静默降级成 read-only（表现为「工作区信任仍然处处弹审批」）。
    // 只补缺失项、尊重已有配置，失败仅 warn 不阻断启动。
    infra::windows_sandbox::ensure_windows_sandbox_default_or_warn(&cfg.codex_home);
    let zd_login_service = match ZdLoginService::from_env() {
        Ok(service) => service,
        Err(error) => {
            tracing::error!("{error}");
            std::process::exit(1);
        }
    };
    let store = Arc::new(WorkspaceStore::new(cfg.data_file.clone()));
    // 应用初始化默认工具区：名称 `小Q`，目录 `~/.qwcode/workspace`
    //（`$WQCODE_WORKSPACE_DIR` 可覆盖）。fail-open：建不起只 warn，不阻断启动。
    {
        let default_dir = infra::config::default_workspace_dir();
        match store.ensure_default_workspace(&default_dir).await {
            Ok(true) => {
                tracing::info!("created default workspace at {}", default_dir.display())
            }
            Ok(false) => {}
            Err(error) => tracing::warn!("ensure default workspace failed: {error}"),
        }
    }
    // 测服 `test.webhome` 是自签/内网 CA（curl 不加 `-k` 即 `rc=60`），默认校验必建连失败→502。
    // `GILDATA_INSECURE_TLS=1` 或基址含 `test.webhome` 时放行自签（生产 `pure.warrenq.com` 不受影响）。
    let insecure_tls = std::env::var("GILDATA_INSECURE_TLS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
        || cfg
            .gildata_base_url
            .as_deref()
            .is_some_and(|b| b.contains("test.webhome"))
        || cfg
            .gildata_front_base_url
            .as_deref()
            .is_some_and(|b| b.contains("test.webhome"));
    let http_client = reqwest::Client::builder()
        .danger_accept_invalid_certs(insecure_tls)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    if insecure_tls {
        tracing::warn!("gildata upstream TLS verification disabled (test env self-signed cert)");
    }
    let channels = Arc::new(
        channels::ChannelManager::new(
            cfg.channels_file.clone(),
            cfg.upstream_ws.clone(),
            http_client.clone(),
            cfg.codex_home.clone(),
        )
        .with_approval_prompt(cfg.channels_approval),
    );
    tracing::info!(
        "channels approval mode={} (CODEX_CHANNELS_APPROVAL/--channels-approval)",
        if cfg.channels_approval {
            "prompt"
        } else {
            "deny"
        }
    );
    channels.spawn();
    // 内存唯一真相源：登录写、登出清、重启即失效；cron 日历与 handlers 共用同一 Arc。
    let gildata_session: Arc<tokio::sync::RwLock<Option<infra::state::GildataSession>>> =
        Arc::new(tokio::sync::RwLock::new(None));
    let titles = Arc::new(handlers::thread_title::TitleGenerator::new(
        handlers::thread_title::TitleDeps {
            http_client: http_client.clone(),
            gildata_session: gildata_session.clone(),
            gildata_ai_base_url: cfg.gildata_ai_base_url.clone(),
            gildata_ai_auth_style: cfg.gildata_ai_auth_style.clone(),
            gildata_base_url: cfg.gildata_base_url.clone(),
            model_providers_file: cfg.model_providers_file.clone(),
            codex_home: cfg.codex_home.clone(),
        },
    ));
    let cron_approvals = Arc::new(cron::approval::CronApprovalHub::default());
    let cron = cron::CronScheduler::new(
        cfg.cron_file.clone(),
        cron::executor::ExecutorContext {
            upstream_ws: cfg.upstream_ws.clone(),
            http_client: http_client.clone(),
            channels: channels.clone(),
            codex_home: cfg.codex_home.clone(),
            titles: titles.clone(),
            approvals: Arc::clone(&cron_approvals),
        },
        cfg.gildata_front_base_url.clone(),
        gildata_session.clone(),
    );
    cron.initial_recompute().await;
    cron.spawn();
    let gildata_base = cfg.gildata_base_url.clone();
    // terminalWQ/交易日历只用 FRONT origin（无端口 https，如 `https://test.webhome.in.gildata.com`）。
    // BASE（无端口 https，如 `https://test.webhome.in.gildata.com/cloudtest`）只给登录/oauth/platform/skill/expert/chat 族。
    let gildata_origin = cfg
        .gildata_front_base_url
        .as_deref()
        .and_then(infra::config::origin_of_url);
    let app_state = AppState {
        store,
        cron,
        cron_approvals,
        channels,
        experts: Some(Arc::new(experts::ExpertStore::new(
            cfg.experts_dir.clone(),
            cfg.experts_recent_file.clone(),
            cfg.experts_registry_file.clone(),
            cfg.experts_registry_seed_file.as_deref(),
        ))),
        upstream_ws: cfg.upstream_ws.clone(),
        vite_url: cfg.vite_url.clone(),
        http_client,
        gildata_base,
        gildata_origin,
        zd_login: zd_login_service,
        proxy_rules: Arc::new(cfg.proxy_rules.clone()),
        mcp_file: cfg.mcp_file.clone(),
        mcp_seed_file: cfg.mcp_seed_file.clone(),
        model_providers_file: cfg.model_providers_file.clone(),
        codex_home: cfg.codex_home.clone(),
        auth: AuthConfig::new(cfg.auth_token.clone()),
        gildata_session,
        internal_token: cfg.internal_token.clone(),
        io_log_enabled: cfg.io_log_enabled,
        titles,
        share: Arc::new(handlers::share::ShareStore::new()),
    };

    // 内置 cron MCP：确保上游 `[mcp_servers.cron]` 指向本机 `/mcp/cron` 并热加载（隐藏，后台重试）。
    {
        let codex_home = cfg.codex_home.clone();
        let upstream_ws = cfg.upstream_ws.clone();
        let port = cfg.port;
        tokio::spawn(async move {
            ensure_cron_mcp_upstream(codex_home, upstream_ws, port).await;
        });
    }

    for rule in &cfg.proxy_rules {
        tracing::info!(
            "proxy /{}/{{*rest}} -> {}",
            rule.prefix,
            rule.target
                .as_deref()
                .unwrap_or("<not configured; requests return 502>")
        );
    }

    // dev 下自动拉起 Vite（失败只 warn，前端代理会 502 提示手动起）。
    let mut vite_child: Option<tokio::process::Child> = None;
    if cfg.dev {
        match gateway::dev::spawn_vite(&cfg.ui_dir, &cfg.vite_script) {
            Ok(child) => {
                vite_child = Some(child);
                gateway::dev::wait_for_vite(&cfg.vite_url, 15).await;
            }
            Err(e) => {
                tracing::warn!(
                    "spawn vite failed ({e}); start it manually: pnpm --dir {} dev",
                    cfg.ui_dir.display()
                );
            }
        }
    }

    // SPA fallback：prod 用 dist，dev 用 Vite 代理（HMR 专线见 /__vite_hmr）。
    let index = cfg.static_dir.join("index.html");
    let has_dist = index.exists();
    if cfg.dev {
        tracing::info!(
            "dev mode: frontend proxied to {} (open http://127.0.0.1:{})",
            cfg.vite_url,
            cfg.port
        );
    } else if !has_dist {
        tracing::warn!(
            "static dir {} has no index.html; run `pnpm --dir ../ui build` first",
            cfg.static_dir.display()
        );
    }
    let static_svc = ServeDir::new(&cfg.static_dir).not_found_service(ServeFile::new(&index));

    #[rustfmt::skip]
    let mut base = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(healthz))
        .route("/api/config", get(api_config))
        .route("/rpc", get(rpc_proxy_handler))
        .route("/rpc/documents/{workspace}/{thread}", get(handlers::documents::connect))
        .route("/api/workspaces", get(list_workspaces).post(create_workspace))
        .route("/api/workspaces/{id}", delete(delete_workspace))
        .route("/api/workspaces/{id}/files/recent", get(list_recent_files))
        .route("/api/skills/local", get(list_local_skills))
        .route("/api/skills/install", post(install_skill).layer(DefaultBodyLimit::max(MAX_SKILL_ARCHIVE_BYTES)))
        .route("/api/skills/uninstall", post(uninstall_skill))
        .route("/api/skills/openFolder", post(open_skill_folder))
        .route("/api/cron/status", get(cron_status))
        .route("/api/cron/jobs", get(list_jobs).post(create_job))
        .route("/api/cron/jobs/{id}", get(get_job).patch(update_job).delete(delete_job))
        .route("/api/cron/jobs/{id}/run", post(run_job))
        .route("/api/cron/jobs/{id}/runs", get(list_runs))
        .route("/api/cron/jobs/{id}/runs/{run_at_ms}/artifacts/{artifact_id}/reveal", post(handlers::cron::reveal_run_artifact))
        .route("/api/cron/threads", get(list_thread_ids))
        .route("/api/cron/approvals", get(handlers::cron::list_approvals))
        .route("/api/cron/approvals/{run_id}/{request_id}", post(handlers::cron::respond_approval))
        .route("/api/channels/status", get(channels_status))
        .route("/api/channels/bindings", get(list_channel_bindings))
        .route("/api/channels/bindings/{chat_id}", get(get_channel_binding))
        .route("/api/channels/bindings/{chat_id}/cwd", get(get_channel_binding).put(update_channel_binding_cwd))
        .route("/api/channels/webhook/{platform}", post(channel_webhook))
        .route("/api/channels/weixin/qrcode", post(weixin_start_qr))
        .route("/api/channels/weixin/qrcode/{session_key}", get(weixin_poll_qr))
        .route("/api/channels/weixin/qrcode/{session_key}/verify", post(weixin_verify_qr))
        .route("/api/channels/weixin/accounts", get(list_weixin_accounts))
        .route("/api/channels/weixin/accounts/{account_id}", delete(delete_weixin_account))
        .route("/api/channels/feishu/accounts", get(list_feishu_accounts).post(create_feishu_account))
        .route("/api/channels/feishu/accounts/{account_id}", delete(delete_feishu_account))
        .route("/api/channels/wecom/accounts", get(list_wecom_accounts).post(create_wecom_account))
        .route("/api/channels/wecom/accounts/{account_id}", delete(delete_wecom_account))
        .route("/api/channels/dingtalk/accounts", get(list_dingtalk_accounts).post(create_dingtalk_account))
        .route("/api/channels/dingtalk/accounts/{account_id}", delete(delete_dingtalk_account))
        .route("/api/channels/email/config", get(get_email_config).post(set_email_config))
        .route("/api/channels/email/binding", get(get_email_binding).delete(delete_email_binding))
        .route("/api/channels/email/code", post(send_email_code))
        .route("/api/channels/email/verify", post(verify_email_binding))
        .route("/api/experts/categories", get(list_expert_categories))
        .route("/api/experts/list", get(list_experts))
        .route("/api/experts/recent", get(list_recent_experts))
        .route("/api/experts/summon", post(summon_expert))
        .route("/api/experts/markSummoned", post(mark_expert_summoned))
        .route("/api/experts/agentsMd", get(get_expert_agents_md))
        .route("/api/experts/install", post(install_expert))
        .route("/api/experts/uninstall", post(uninstall_expert))
        .route("/api/experts/enable", post(set_expert_enabled))
        .route("/api/mcp/servers", get(list_mcp_servers).post(create_mcp_server))
        .route("/api/mcp/servers/{name}", get(get_mcp_server).put(update_mcp_server).delete(delete_mcp_server))
        .route("/api/mcp/upstream-status", get(mcp_upstream_status))
        .route("/api/mcp/refresh", post(refresh_mcp_servers))
        .route("/mcp/cron", post(mcp_cron_post).get(mcp_cron_get))
        .route("/api/model-providers", get(list_model_providers).post(create_model_provider))
        .route("/api/model-providers/{id}", get(get_model_provider).put(update_model_provider).delete(delete_model_provider))
        // /group1 始终挂载（默认 gildata origin；未配置目标时 handler 回 502）。
        .route("/group1/{*rest}", get(file_proxy))
        .route("/api/media", get(media_proxy))
        .route("/api/gildata/model-status", get(gildata_model_status))
        .route("/api/gildata/login", post(zd_login))
        .route("/api/gildata/login/sms-code", post(send_zd_login_sms))
        .route("/api/gildata/session", post(save_gildata_session).delete(delete_gildata_session))
        .route("/internal/gildata/token", get(internal_gildata_token))
        .route("/api/threads/{id}/title", post(generate_thread_title))
        .route("/api/share/capability", get(share_capability))
        .route("/api/share/jobs", post(create_share_job))
        .route("/api/share/jobs/{id}", get(get_share_job))
        .route("/api/share/jobs/{id}/image", get(get_share_image))
        .route("/api/feedback/logs/collect", get(collect_feedback_logs))
        .route("/api/feedback/logs/upload", post(upload_feedback_log))
        .route("/api/upstream/{*rest}", get(upstream_proxy).post(upstream_proxy).put(upstream_proxy).patch(upstream_proxy).delete(upstream_proxy));
    // 追加规则在启动时挂载；group1 已由上面的静态路由覆盖。
    for rule in cfg.proxy_rules.iter().filter(|r| r.prefix != "group1") {
        base = base.route(&format!("/{}/{{*rest}}", rule.prefix), get(file_proxy));
    }
    let app = if cfg.dev {
        base.route("/__vite_hmr", get(gateway::frontend::vite_hmr_proxy))
            .fallback(gateway::frontend::dev_http_proxy)
            .with_state(app_state)
    } else {
        // 入口页不缓存：否则 WebView2/Chromium 会长期缓存旧 index.html
        // （prod 与 dev 共用 :21956，先跑 prod 再起 dev 会一直渲染旧打包产物）。
        base.fallback_service(static_svc)
            .layer(axum::middleware::from_fn(gateway::frontend::index_no_cache))
            .with_state(app_state)
    };

    let addr = SocketAddr::from(([127, 0, 0, 1], cfg.port));
    tracing::info!(
        "xiaoq-web-server listening on http://{addr} (static: {}, upstream: {})",
        cfg.static_dir.display(),
        cfg.upstream_ws
    );
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("bind {addr} failed: {e}");
            std::process::exit(1);
        }
    };
    let serve_result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    if let Err(e) = serve_result {
        tracing::error!("serve {addr} failed: {e}");
        std::process::exit(1);
    }

    // 主服务退出时顺手回收 --dev 拉起的 Vite 子进程。
    if let Some(mut child) = vite_child {
        let _ = child.kill().await;
    }
}

/// Ctrl-C / SIGTERM 优雅退出（dev 下顺带回收 Vite 子进程）。
async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
