//! headless（渠道 / 定时）线程的沙箱与审批策略：单一真相源。
//!
//! 背景：`thread/start` / `thread/resume` 不传 `sandbox` 时，上游走
//! `SandboxMode::default()` = `ReadOnly`（`codex-rs/protocol/src/config_types.rs`
//! 的 `#[default] ReadOnly`）。于是渠道 / 定时线程里任何写盘
//! （`Set-Content`、`apply_patch`、建目录）都会 `PermissionDenied`；模型想升级权限
//! 只能带 `sandbox_permissions: "require_escalated"`，反向 `requestApproval` 又被
//! 渠道默认 `approval_prompt=false` 一律 `deny`（`channels: non-interactive,
//! approval denied` → `CreateProcess Rejected("approval request failed")`），
//! 最终表现为「渠道消息总提示没有工作区写入权限」。
//!
//! 为什么 `thread/resume` 也必须显式下发：`thread_processor.rs::has_permission_override`
//! 只在本次请求带 `sandbox`（或 `permissions`）时才不再回填 rollout 里持久化的
//! `permission_profile`（`persisted_permission_profile`）。只改 `thread/start`
//! 会让已存在的旧线程 resume 回来仍是 read-only，永远写不了盘。
//!
//! 语义边界（不放宽越界）：`workspace-write` 只放行 `cwd` 内读写；越界写仍走反向
//! `item/permissions/requestApproval`，渠道侧 `approval::trusted_grant_for_cwd`
//! 判 cwd 内自动 grant、越界回空授权（turn 继续降级），`command/file` 两类人工
//! 审批仍由 `CODEX_CHANNELS_APPROVAL` 开关控制，默认 `deny` 不变。

/// headless 线程 `thread/start` / `thread/resume` 的 `sandbox` 取值
/// （`SandboxMode` 是 kebab-case 序列化，`WorkspaceWrite` → `"workspace-write"`）。
pub const HEADLESS_SANDBOX: &str = "workspace-write";

/// headless 线程的审批策略（`AskForApproval` kebab-case，`OnRequest` → `"on-request"`）。
///
/// 与 `workspace-write` 成对：工作区内直接放行不打扰用户，越界才发反向审批。
pub const HEADLESS_APPROVAL_POLICY: &str = "on-request";

/// 就地把沙箱 / 审批策略写进 `thread/start` / `thread/resume` 的 params。
///
/// `params` 必须是 JSON object（调用方都用 `json!({...})` 构造）；非 object 时
/// 上游会按缺省参数处理，这里不额外兜底以免掩盖调用方 bug。
pub fn apply(params: &mut serde_json::Value) {
    params["sandbox"] = serde_json::Value::String(HEADLESS_SANDBOX.to_string());
    params["approvalPolicy"] = serde_json::Value::String(HEADLESS_APPROVAL_POLICY.to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_sandbox_and_approval_policy() {
        let mut params = serde_json::json!({ "threadId": "t1", "cwd": "C:\\\\ws" });
        apply(&mut params);
        assert_eq!(params["sandbox"], serde_json::json!("workspace-write"));
        assert_eq!(params["approvalPolicy"], serde_json::json!("on-request"));
        // 不碰调用方已有字段。
        assert_eq!(params["threadId"], serde_json::json!("t1"));
        assert_eq!(params["cwd"], serde_json::json!("C:\\\\ws"));
    }

    /// 覆盖调用方预置值：resume 复用线程时必须盖掉 rollout 里的 read-only 继承。
    #[test]
    fn overwrites_preset_values() {
        let mut params = serde_json::json!({ "sandbox": "read-only", "approvalPolicy": "never" });
        apply(&mut params);
        assert_eq!(params["sandbox"], serde_json::json!(HEADLESS_SANDBOX));
        assert_eq!(
            params["approvalPolicy"],
            serde_json::json!(HEADLESS_APPROVAL_POLICY)
        );
    }

    /// 字面量必须与上游 serde 口径一致，写错上游会直接 `invalid params`。
    #[test]
    fn literals_match_protocol_kebab_case() {
        assert_eq!(HEADLESS_SANDBOX, "workspace-write");
        assert_eq!(HEADLESS_APPROVAL_POLICY, "on-request");
    }
}
