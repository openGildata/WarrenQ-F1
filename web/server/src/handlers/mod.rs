//! API handlers：一域一文件。
//!
//! - `health`：`GET /healthz`、`GET /readyz`
//! - `workspace`：`GET/POST /api/workspaces`、`DELETE /api/workspaces/{id}`
//! - `config`：`GET /api/config`
//! - `rpc`：`GET /rpc`
//! - `gildata`：单一入口 `/api/upstream/{*rest}`（首段定上游族，其余前端配置）
//! - `skills`：`/api/skills/*`（市场 zip 安装/本地技能扫描/卸载/打开安装目录）
//! - `file_proxy`：`GET/HEAD /{prefix}/{*rest}`（默认 `/group1`，其余前缀由启动配置追加）
//! - `cron`：`/api/cron/*`（定时任务 CRUD/手动跑/运行日志/调度快照，见 `cron/`）
//! - `thread_title`：`POST /api/threads/{id}/title`（首问超阈值时用当前模型生成标题）
//! - `share`：`/api/share/*`（对话分享截图：capability/jobs/image，见 `share.rs`）
//!
//! 新增数据域按 `workspace.rs` 的样子加文件，并在 `main.rs` 里 `.route(...)` 挂上即可；
//! 鉴权统一调 `state.auth.check`。后续新域见 `agents/06-frontend-migration.md` §5
//!（`chat`、`sessions`、`skills`、`cron`、`expert`、`integration`…）。

//! - `expert`：`/api/experts/*`（本地目录源 + 近期 + 三态召唤，见 `experts/`）

pub mod artifacts;
pub mod channels;
pub mod config;
pub mod cron;
pub(crate) mod cron_artifacts;
pub mod documents;
pub mod experts;
pub mod feedback;
pub mod file_proxy;
pub mod gildata;
pub mod health;
pub mod internal_auth;
pub mod mcp;
pub mod media;
pub mod model_providers;
pub mod rpc;
pub mod share;
pub mod skills;
pub mod thread_title;
pub mod workspace;
pub mod zd_login;

pub use artifacts::list_recent_files;
pub use channels::{
    channel_webhook, channels_status, create_dingtalk_account, create_feishu_account,
    create_wecom_account, delete_dingtalk_account, delete_email_binding, delete_feishu_account,
    delete_wecom_account, delete_weixin_account, get_binding as get_channel_binding,
    get_email_binding, get_email_config, list_bindings as list_channel_bindings,
    list_dingtalk_accounts, list_feishu_accounts, list_wecom_accounts, list_weixin_accounts,
    send_email_code, set_email_config, update_binding_cwd as update_channel_binding_cwd,
    verify_email_binding, weixin_poll_qr, weixin_start_qr, weixin_verify_qr,
};
pub use config::api_config;
pub use cron::{
    create_job, cron_status, delete_job, get_job, list_jobs, list_runs, list_thread_ids, run_job,
    update_job,
};
pub use experts::{
    get_expert_agents_md, install_expert, list_expert_categories, list_experts,
    list_recent_experts, mark_expert_summoned, set_expert_enabled, summon_expert, uninstall_expert,
};
pub use feedback::{collect_feedback_logs, upload_feedback_log};
pub use file_proxy::file_proxy;
pub use gildata::delete_gildata_session;
pub use gildata::gildata_model_status;
pub use gildata::save_gildata_session;
pub use gildata::upstream_proxy;
pub use health::healthz;
pub use internal_auth::internal_gildata_token;
pub use mcp::{
    create_mcp_server, delete_mcp_server, get_mcp_server, list_mcp_servers, mcp_upstream_status,
    refresh_mcp_servers, update_mcp_server,
};
pub use media::media_proxy;
pub use model_providers::{
    create_model_provider, delete_model_provider, get_model_provider, list_model_providers,
    update_model_provider,
};
pub use rpc::rpc_proxy_handler;
pub use share::{create_share_job, get_share_image, get_share_job, share_capability};
pub use skills::{install_skill, list_local_skills, open_skill_folder, uninstall_skill};
pub use thread_title::generate_thread_title;
pub use workspace::{create_workspace, delete_workspace, list_workspaces};
