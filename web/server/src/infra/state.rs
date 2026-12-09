//! 共享应用状态：单服务网关的唯一装配点。
//!
//! 后续要加数据请求转发/鉴权/存储时往这里加字段
//!（如 `db_pool`、`api_keys`），handlers 通过 `State` 直接取。

use std::sync::Arc;

use crate::channels::ChannelManager;
use crate::cron::CronScheduler;
use crate::cron::approval::CronApprovalHub;
use crate::experts::ExpertStore;
use crate::handlers::thread_title::TitleGenerator;
use crate::infra::auth::AuthConfig;
use crate::infra::config::ProxyRule;
use crate::store::WorkspaceStore;

/// Gildata 登录会话（内存真相源，前端登录即生效，JY 经内部接口拉取）。
#[derive(Debug, Clone)]
pub struct GildataSession {
    pub token: String,
    pub user_id: String,
    pub tenant_id: String,
}

/// 全局共享状态（axum `State`）。
#[derive(Clone)]
pub struct AppState {
    /// 工作区小表存储（后续可换 sqlite 实现）。
    pub store: Arc<WorkspaceStore>,
    /// 定时任务调度器（自带任务表 + 运行日志存储）。
    pub cron: Arc<CronScheduler>,
    /// 浏览器选择、调度执行器和 RPC 转发共用的定时任务授权请求。
    pub cron_approvals: Arc<CronApprovalHub>,
    /// 渠道管理器（`chatId -> Binding` + 入站串行 + 白名单）。
    pub channels: Arc<ChannelManager>,
    /// 专家本地源（目录源 + 近期表；`None` = 未配置，接口回 500）。
    pub experts: Option<Arc<ExpertStore>>,
    /// 上游 app-server WS 地址，如 `ws://127.0.0.1:18705`。
    pub upstream_ws: String,
    /// Vite dev HTTP 地址（dev 代理目标），如 `http://127.0.0.1:5173`。
    pub vite_url: String,
    /// 转发前端 dev 资源用的 HTTP 客户端。
    pub http_client: reqwest::Client,
    /// gildata 上游基址（带路径前缀，如 `.../cloudtest`；登录/oauth/platform/skill/expert/chat 族直拼）。
    pub gildata_base: Option<String>,
    /// gildata 前端 origin（terminalWQ/交易日历族用，由 FRONT 基址派生，如 `https://test.webhome.in.gildata.com`）。
    pub gildata_origin: Option<String>,
    /// 专用登录上游，与技能和模型使用的 Gildata 基址独立配置。
    pub zd_login: crate::handlers::zd_login::ZdLoginService,
    /// 前缀转发规则（`/group1/*`、`/group2/*` 等，启动时挂载路由）。
    pub proxy_rules: Arc<Vec<ProxyRule>>,
    /// MCP 服务配置文件（`CODEX_WEB_MCP_FILE`，默认 `web-mcp.json`）。
    pub mcp_file: std::path::PathBuf,
    /// 默认 MCP 配置缺失时可读取的同目录种子。
    pub mcp_seed_file: Option<std::path::PathBuf>,
    /// 自定义模型 Provider 文件（`CODEX_WEB_MODEL_PROVIDERS_FILE`，默认 `web-model-providers.json`）。
    pub model_providers_file: std::path::PathBuf,
    /// 上游家目录（`WQCODE_WEB_CODEX_HOME` > `WQCODE_HOME` > `~/.wqcode`），写穿 `config.toml` 用。
    pub codex_home: std::path::PathBuf,
    /// 可选鉴权配置。
    pub auth: AuthConfig,
    /// 交互和定时任务共用标题生成去重与并发限制。
    pub titles: Arc<TitleGenerator>,
    /// 内存 Gildata 会话（登录即写，登出即清；内部接口唯一真相源）。
    pub gildata_session: std::sync::Arc<tokio::sync::RwLock<Option<GildataSession>>>,
    /// 内部接口可选口令（`--internal-token` / `$CODEX_INTERNAL_TOKEN`，为空则仅靠 127.0.0.1 绑定隔离）。
    pub internal_token: Option<String>,
    /// 统一 IO 日志开关（`--io-log` / `$CODEX_IO_LOG`，缺省 true，落盘 `log/io-requests.log`）。
    pub io_log_enabled: bool,
    /// 对话分享截图存储（`/api/share/*` jobs/image，内存 TTL）。
    pub share: Arc<crate::handlers::share::ShareStore>,
}
