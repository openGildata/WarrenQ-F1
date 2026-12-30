use crate::sandboxing::SandboxPermissions;
use crate::shell::Shell;
use crate::shell::ShellInvocation;
use crate::shell::ShellType;
use crate::shell::get_shell_by_model_provided_path;
use crate::tools::context::ToolInvocation;
use crate::tools::context::ToolOutput;
use crate::tools::context::ToolPayload;
use crate::tools::hook_names::HookToolName;
use crate::tools::registry::PostToolUsePayload;
use codex_protocol::models::AdditionalPermissionProfile;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(test)]
use crate::tools::handlers::parse_arguments;

mod exec_command;
mod write_stdin;

pub use exec_command::ExecCommandHandler;
pub(crate) use exec_command::ExecCommandHandlerOptions;
pub use write_stdin::WriteStdinHandler;

#[derive(Debug, Deserialize)]
pub(crate) struct ExecCommandArgs {
    pub(crate) cmd: String,
    #[serde(default)]
    shell: Option<String>,
    #[serde(default)]
    login: Option<bool>,
    #[serde(default = "default_tty")]
    tty: bool,
    #[serde(default = "default_exec_yield_time_ms")]
    yield_time_ms: u64,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(default)]
    max_output_tokens: Option<usize>,
    #[serde(default)]
    sandbox_permissions: Option<SandboxPermissions>,
    #[serde(default)]
    additional_permissions: Option<AdditionalPermissionProfile>,
    #[serde(default)]
    justification: Option<String>,
    #[serde(default)]
    prefix_rule: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct ExecCommandEnvironmentArgs {
    #[serde(default)]
    environment_id: Option<String>,
    // Keep this raw until after environment selection; relative paths must be
    // resolved against the selected environment cwd, not the process cwd.
    #[serde(default)]
    workdir: Option<String>,
}

fn default_exec_yield_time_ms() -> u64 {
    10_000
}

fn default_write_stdin_yield_time_ms() -> u64 {
    250
}

fn default_tty() -> bool {
    false
}

#[derive(Debug)]
pub(crate) struct ResolvedCommand {
    pub(crate) command: Vec<String>,
    pub(crate) shell: ShellInvocation,
    /// 面向模型的说明（沙箱内换了 shell 时非空），随工具结果回给模型，
    /// 避免它反复用同一个不可启动的路径/语法。
    pub(crate) notice: Option<String>,
}

fn post_unified_exec_tool_use_payload(
    invocation: &ToolInvocation,
    result: &dyn ToolOutput,
) -> Option<PostToolUsePayload> {
    let ToolPayload::Function { .. } = &invocation.payload else {
        return None;
    };

    let tool_input = result.post_tool_use_input(&invocation.payload)?;
    let tool_use_id = result.post_tool_use_id(&invocation.call_id);
    let tool_response = result.post_tool_use_response(&tool_use_id, &invocation.payload)?;
    Some(PostToolUsePayload {
        tool_name: HookToolName::bash(),
        tool_use_id,
        tool_input,
        tool_response,
    })
}

/// 解析一次 exec_command 的最终命令行与 shell。
///
/// `sandbox_active` 表示该次执行落在 Windows 受限令牌/提权/容器沙箱内：沙箱不能
/// 激活 Microsoft Store 应用执行别名（`WindowsApps\pwsh.exe` 这类 0 字节
/// APPEXECLINK），会先换成可启动的等价 shell，并把替换原因与真实版本写进
/// `ResolvedCommand::notice` 透给模型。
pub(crate) fn get_command(
    args: &ExecCommandArgs,
    session_shell: Arc<Shell>,
    allow_login_shell: bool,
    sandbox_active: bool,
) -> Result<ResolvedCommand, String> {
    let use_login_shell = match args.login {
        Some(true) if !allow_login_shell => {
            return Err(
                "login shell is disabled by config; omit `login` or set it to false.".to_string(),
            );
        }
        Some(use_login_shell) => use_login_shell,
        None => allow_login_shell,
    };

    let requested_shell = args
        .shell
        .as_ref()
        .map(|shell_str| get_shell_by_model_provided_path(&PathBuf::from(shell_str)))
        .unwrap_or_else(|| session_shell.as_ref().clone());
    let (shell, notice) = if sandbox_active {
        let requested_detected = codex_shell_command::shell_detect::DetectedShell {
            shell_type: requested_shell.shell_type,
            shell_path: requested_shell.shell_path.clone(),
        };
        match codex_shell_command::shell_detect::sandbox_compatible_shell(&requested_detected) {
            codex_shell_command::shell_detect::SandboxShellOutcome::Unchanged => {
                (requested_shell, None)
            }
            codex_shell_command::shell_detect::SandboxShellOutcome::Replaced { shell, notice } => {
                (Shell::from(shell), Some(notice))
            }
            // 找不到替代：直接回给模型一句可执行的建议，而不是让它在
            // CreateProcessAsUserW 的 "拒绝访问" 上反复试。
            codex_shell_command::shell_detect::SandboxShellOutcome::Unavailable {
                notice, ..
            } => return Err(notice),
        }
    } else {
        (requested_shell, None)
    };
    // PowerShell 防护（与 5.1/7 代版本无关）：双层嵌套与 python -c 内嵌引号是确定性坏味道，
    // 当场拒绝并回传正确写法；分号串联改写为带退出码守卫的语句序列，防止前步失败被末步的 0 掩盖。
    let script = if shell.shell_type == ShellType::PowerShell {
        if let Some(reason) =
            codex_shell_command::powershell::check_powershell_script_smells(&args.cmd)
        {
            return Err(reason);
        }
        codex_shell_command::powershell::rewrite_powershell_semicolon_chain(&args.cmd)
    } else {
        args.cmd.clone()
    };
    Ok(ResolvedCommand {
        command: shell.derive_exec_args(&script, use_login_shell),
        shell: ShellInvocation {
            shell,
            use_login_shell,
        },
        notice,
    })
}

#[cfg(test)]
#[path = "unified_exec_tests.rs"]
mod tests;
