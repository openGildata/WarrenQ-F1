//! Windows 沙箱运行器默认值：首次启动补齐 `[windows] sandbox = "unelevated"`。
//!
//! 背景：Windows 上 `workspace-write` 需要可用的沙箱运行器。`[windows].sandbox`
//! 缺失时，上游 `codex-rs/config/src/config_toml.rs::effective_sandbox_mode()` 会把
//! `workspace-write` 静默降级成 `read-only`（`WindowsSandboxLevel::Disabled`），
//! 于是「工作区信任」预设下每条写盘命令（含 apply_patch）都要走反向审批升级，
//! 表现为「一直弹审批」。
//!
//! `unelevated` 走用户态受限令牌（`CreateRestrictedToken` + per-workspace
//! capability SID 授权），**不需要管理员提权、不安装服务**，装完即可用；
//! `elevated` 依赖每台机器/每个 codex home 跑过管理员 `codex sandbox setup`，
//! 未 setup 会停在 `UpdateRequired`，因此不作默认。
//!
//! 保守规则：
//! - 仅 Windows 生效；`WQCODE_DISABLE_WINDOWS_SANDBOX_DEFAULT=1` 可整体关闭。
//! - 只补缺失项：`[windows].sandbox` 已存在就一律不动（尊重 elevated / mxc /
//!   用户显式选择）。
//! - 任何失败只 warn，不阻断启动（沙箱缺失最坏也只是回到「多弹审批」）。
//! - 托管约束（system requirements.toml）在 core 侧裁剪，这里写值不会绕过限制。

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 关闭该默认值补齐的环境变量（`1` / `true` / `yes` 视为开启）。
const DISABLE_ENV: &str = "WQCODE_DISABLE_WINDOWS_SANDBOX_DEFAULT";
/// 默认写入的沙箱运行器（`WindowsSandboxModeToml::Unelevated` 的 TOML 字面量）。
const DEFAULT_SANDBOX_MODE: &str = "unelevated";

/// `ensure_windows_sandbox_default` 的结果（便于单测断言与启动日志）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureOutcome {
    /// 环境变量显式关闭。
    DisabledByEnv,
    /// 非 Windows 平台，跳过。
    NotWindows,
    /// `[windows].sandbox` 已配置，保持原值。
    AlreadyConfigured(String),
    /// 已写入 `[windows] sandbox = "unelevated"`。
    Written(PathBuf),
}

fn disabled_by_env() -> bool {
    match std::env::var(DISABLE_ENV) {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            v == "1" || v == "true" || v == "yes"
        }
        Err(_) => false,
    }
}

/// 上游 `config.toml` 路径（`{codex_home}/config.toml`）。
fn config_toml_path(codex_home: &Path) -> PathBuf {
    codex_home.join("config.toml")
}

/// 幂等补齐 Windows 沙箱运行器默认值。返回 `Err` 由调用方降级为 warn。
///
/// 幂等性：第二次调用读到已存在的 `[windows].sandbox` 即返回
/// `AlreadyConfigured`，不会重复写盘、也不会改动用户设置。
pub fn ensure_windows_sandbox_default(codex_home: &Path) -> Result<EnsureOutcome, String> {
    if disabled_by_env() {
        return Ok(EnsureOutcome::DisabledByEnv);
    }
    if !cfg!(windows) {
        return Ok(EnsureOutcome::NotWindows);
    }
    if codex_home.as_os_str().is_empty() {
        return Err("codex home is empty".to_string());
    }
    let toml_path = config_toml_path(codex_home);
    let raw = match std::fs::read_to_string(&toml_path) {
        Ok(s) => s,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(format!(
                "read config failed ({}): {err}",
                toml_path.display()
            ));
        }
    };
    let mut doc = if raw.trim().is_empty() {
        toml_edit::DocumentMut::new()
    } else {
        raw.parse::<toml_edit::DocumentMut>()
            .map_err(|err| format!("parse config failed ({}): {err}", toml_path.display()))?
    };

    // 已有值 → 一律保留（含 elevated / mxc 与用户手写值）。
    if let Some(item) = doc.get_mut("windows") {
        let Some(tbl) = item.as_table_mut() else {
            return Err("[windows] is not a table; leaving config untouched".to_string());
        };
        if let Some(existing) = tbl.get("sandbox") {
            return Ok(EnsureOutcome::AlreadyConfigured(
                existing.to_string().trim().to_string(),
            ));
        }
        tbl["sandbox"] = toml_edit::value(DEFAULT_SANDBOX_MODE);
    } else {
        let mut tbl = toml_edit::Table::new();
        tbl["sandbox"] = toml_edit::value(DEFAULT_SANDBOX_MODE);
        doc["windows"] = toml_edit::Item::Table(tbl);
    }

    let text = doc.to_string();
    // 备份（存在才备，失败不阻断）。
    if let Ok(old) = std::fs::read(&toml_path) {
        let _ = std::fs::write(toml_path.with_extension("toml.bak"), old);
    }
    if let Some(parent) = toml_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            return Err(format!("create config dir failed: {err}"));
        }
    }
    // 原子写 tmp+rename（与 `gateway::mcp_bridge` 写穿同口径）。
    let tmp = toml_path.with_extension("toml.tmp");
    if let Err(err) = std::fs::write(&tmp, text.as_bytes()) {
        return Err(format!("write config tmp failed: {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp, &toml_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename config failed: {err}"));
    }
    Ok(EnsureOutcome::Written(toml_path))
}

/// 启动期调用：把结果统一打成日志，永不 panic / 永不阻断启动。
pub fn ensure_windows_sandbox_default_or_warn(codex_home: &Path) {
    match ensure_windows_sandbox_default(codex_home) {
        Ok(EnsureOutcome::Written(path)) => tracing::info!(
            "windows sandbox: wrote [windows] sandbox = \"{DEFAULT_SANDBOX_MODE}\" to {} \
             (workspace-write now effective; set {DISABLE_ENV}=1 to opt out)",
            path.display()
        ),
        Ok(EnsureOutcome::AlreadyConfigured(value)) => {
            tracing::info!("windows sandbox: [windows].sandbox already set to {value}, keeping it")
        }
        Ok(EnsureOutcome::DisabledByEnv) => {
            tracing::info!("windows sandbox: default skipped ({DISABLE_ENV} set)")
        }
        Ok(EnsureOutcome::NotWindows) => {}
        Err(err) => tracing::warn!("windows sandbox: default not applied: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_default_when_missing() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        std::fs::write(config_toml_path(home), "model = \"demo\"\n")?;
        let outcome = ensure_windows_sandbox_default(home)?;
        if cfg!(windows) {
            assert!(matches!(outcome, EnsureOutcome::Written(_)));
            let text = std::fs::read_to_string(config_toml_path(home))?;
            assert!(text.contains("[windows]"));
            assert!(text.contains("sandbox = \"unelevated\""));
            // 原有内容与格式保留。
            assert!(text.contains("model = \"demo\""));
            assert!(config_toml_path(home).with_extension("toml.bak").exists());
        } else {
            assert_eq!(outcome, EnsureOutcome::NotWindows);
        }
        Ok(())
    }

    #[test]
    fn keeps_user_choice() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        std::fs::write(
            config_toml_path(home),
            "[windows]\nsandbox = \"elevated\"\n",
        )?;
        let outcome = ensure_windows_sandbox_default(home)?;
        if cfg!(windows) {
            assert_eq!(
                outcome,
                EnsureOutcome::AlreadyConfigured("\"elevated\"".to_string())
            );
            let text = std::fs::read_to_string(config_toml_path(home))?;
            assert!(text.contains("elevated"));
            assert!(!text.contains("unelevated"));
        } else {
            assert_eq!(outcome, EnsureOutcome::NotWindows);
        }
        Ok(())
    }

    #[test]
    fn adds_key_to_existing_windows_table() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        std::fs::write(config_toml_path(home), "[windows]\nallow_mxc = false\n")?;
        let outcome = ensure_windows_sandbox_default(home)?;
        if cfg!(windows) {
            assert!(matches!(outcome, EnsureOutcome::Written(_)));
            let text = std::fs::read_to_string(config_toml_path(home))?;
            assert!(text.contains("allow_mxc = false"));
            assert!(text.contains("sandbox = \"unelevated\""));
        } else {
            assert_eq!(outcome, EnsureOutcome::NotWindows);
        }
        Ok(())
    }

    #[test]
    fn broken_toml_is_reported_not_panicked() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let home = dir.path();
        std::fs::write(config_toml_path(home), "model = \n[[[")?;
        let outcome = ensure_windows_sandbox_default(home);
        if cfg!(windows) {
            assert!(outcome.is_err(), "broken config must surface an error");
            // 原文件不被破坏。
            let text = std::fs::read_to_string(config_toml_path(home))?;
            assert_eq!(text, "model = \n[[[");
        } else {
            assert_eq!(outcome?, EnsureOutcome::NotWindows);
        }
        Ok(())
    }
}
