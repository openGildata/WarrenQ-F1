//! 基础实施层：启动配置 + 共享状态 + 鉴权。
//!
//! 后续加 `db_pool`、`api_keys` 等往 `state.rs` 加字段即可。

pub mod auth;
pub mod config;
pub mod headless_permissions;
pub mod io_log;
pub mod model_provider;
pub mod state;
pub mod windows_sandbox;
