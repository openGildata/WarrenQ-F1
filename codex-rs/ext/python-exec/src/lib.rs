//! 通用 Python 直执工具（给模型用，原生 Rust 工具）。
//!
//! 模型直传代码字符串即可运行，无需经 `exec_command` + shell 转手：工具以
//! argv 方式直接拉起解释器（不经 shell，无引号转义问题），在工作区目录执行，
//! 并自动注入 Python 环境（UTF-8、解释器目录进 `PATH`、工作区进 `PYTHONPATH`）。
//!
//! 解释器发现与 `JY-Compute`（`ext/jy-financial-data/src/coderun.rs`）同口径：
//! `JY_PYTHON` > PATH 的 `python` > `python3` > 安装包内置便携 Python
//! （`tools/python/python.exe`）。与工作区已有便携 Python（staging 到
//! `src-tauri/tools/python`）共用同一份解释器与办公依赖。
//!
//! 安全面：扩展工具直连 spawn，不走 codex 沙箱/审批（与 `JY-Compute` 同口径），
//! 代码以 app-server 进程权限执行；仅保留灾难模式粗筛。可用环境变量
//! `CODEX_PYTHON_EXEC=0` 关停本工具。

mod extension;
mod hint;
mod runner;
mod tool;

pub use extension::install;
