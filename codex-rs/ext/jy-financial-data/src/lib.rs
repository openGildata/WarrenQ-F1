//! JY 金融数据工具（给模型用，原生 Rust 工具）。
//!
//! 源：`E:\openClaw\ai-data-agent\extensions\gildata_financial_data\index.ts`
//! （13 query 型 JY-*，`api.registerTool` 原生 Tool，非 MCP）。
//! 目标：`codex-rs/ext/jy-financial-data`，经 `app-server/src/extensions.rs`
//! 注册为模型可见工具（首批 Direct）。
//!
//! 鉴权统一从 web-server 内存拉取（`utils/web-auth`），不走文件：
//! - `GILDATA_BASE_URL != PROD_BASE_URL` 视为测试环境；
//! - `forceProd = isTestEnv && force_test_use_prod_url(缺省 false)`；
//! - forceProd → 强制生产 comp-agent 基址 + AKSK，否则走配置基址 + 桥接 token；
//! - 基址真相源：显式 env > 桥接返回的同源基址 > 硬编码生产默认（`JyConfig::with_bridge_base`）。

mod auth;
mod coderun;
mod config;
mod defs;
mod discipline;
mod extension;
mod output;
mod table;
mod tool;

pub use config::JyConfig;
pub use defs::JY_TOOL_COUNT;
pub use defs::JY_TOOL_DEFINITIONS;
pub use defs::JyToolDef;
pub use defs::JyToolKind;
pub use extension::install;
