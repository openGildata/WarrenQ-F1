use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

#[derive(Debug, PartialEq, Eq, Clone, Copy, Serialize, Deserialize)]
pub enum ShellType {
    Zsh,
    Bash,
    PowerShell,
    Sh,
    Cmd,
}

impl ShellType {
    pub fn name(self) -> &'static str {
        match self {
            Self::Zsh => "zsh",
            Self::Bash => "bash",
            Self::PowerShell => "powershell",
            Self::Sh => "sh",
            Self::Cmd => "cmd",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedShell {
    pub shell_type: ShellType,
    pub shell_path: PathBuf,
}

impl DetectedShell {
    pub fn name(&self) -> &'static str {
        self.shell_type.name()
    }
}

pub fn detect_shell_type(shell_path: impl AsRef<std::path::Path>) -> Option<ShellType> {
    let shell_path = shell_path.as_ref();
    match shell_path.as_os_str().to_str() {
        Some("zsh") => Some(ShellType::Zsh),
        Some("sh") => Some(ShellType::Sh),
        Some("cmd") => Some(ShellType::Cmd),
        Some("bash") => Some(ShellType::Bash),
        Some("pwsh") => Some(ShellType::PowerShell),
        Some("powershell") => Some(ShellType::PowerShell),
        _ => {
            let shell_name = shell_path.file_stem();
            if let Some(shell_name) = shell_name {
                let shell_name_path = std::path::Path::new(shell_name);
                if shell_name_path != shell_path {
                    return detect_shell_type(shell_name_path);
                }
            }
            None
        }
    }
}

#[cfg(unix)]
fn get_user_shell_path() -> Option<PathBuf> {
    get_user_path(|passwd| passwd.pw_shell)
        .map(|path| PathBuf::from(path.to_string_lossy().into_owned()))
}

/// Read the current account's home directory without consulting the environment.
#[cfg(unix)]
pub fn get_user_home_path() -> Option<PathBuf> {
    get_user_path(|passwd| passwd.pw_dir).filter(|path| !path.as_os_str().is_empty())
}

#[cfg(unix)]
fn get_user_path(field: fn(&libc::passwd) -> *mut libc::c_char) -> Option<PathBuf> {
    let uid = unsafe { libc::getuid() };
    use std::ffi::CStr;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;
    use std::ptr;

    let mut passwd = MaybeUninit::<libc::passwd>::uninit();

    // We cannot use getpwuid here: it returns pointers into libc-managed
    // storage, which is not safe to read concurrently on all targets (the musl
    // static build used by the CLI can segfault when parallel callers race on
    // that buffer). getpwuid_r keeps the passwd data in caller-owned memory.
    let suggested_buffer_len = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let buffer_len = usize::try_from(suggested_buffer_len)
        .ok()
        .filter(|len| *len > 0)
        .unwrap_or(1024);
    let mut buffer = vec![0; buffer_len];

    loop {
        let mut result = ptr::null_mut();
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                passwd.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };

        if status == 0 {
            if result.is_null() {
                return None;
            }

            let passwd = unsafe { passwd.assume_init_ref() };
            let path = field(passwd);
            if path.is_null() {
                return None;
            }

            // Both callers select a field stored in the still-live passwd buffer.
            let path = unsafe { CStr::from_ptr(path) };
            return Some(PathBuf::from(std::ffi::OsStr::from_bytes(path.to_bytes())));
        }

        if status != libc::ERANGE {
            return None;
        }

        // Retry with a larger buffer until libc can materialize the passwd entry.
        let new_len = buffer.len().checked_mul(2)?;
        if new_len > 1024 * 1024 {
            return None;
        }
        buffer.resize(new_len, 0);
    }
}

#[cfg(not(unix))]
fn get_user_shell_path() -> Option<PathBuf> {
    None
}

fn file_exists(path: &std::path::Path) -> Option<PathBuf> {
    if std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        Some(PathBuf::from(path))
    } else {
        None
    }
}

// Store PowerShell cannot run under MXC and can be inaccessible to the elevated sandbox account;
// WindowsApps also contains valid Codex frameworks.
fn is_inaccessible_windows_apps_powershell_path(path: &std::path::Path) -> bool {
    path.as_os_str()
        .to_string_lossy()
        .split(['\\', '/'])
        .skip_while(|component| !component.eq_ignore_ascii_case("WindowsApps"))
        .nth(1)
        .is_some_and(|component| {
            component.eq_ignore_ascii_case("pwsh.exe")
                || component.eq_ignore_ascii_case("powershell.exe")
                || component
                    .to_ascii_lowercase()
                    .starts_with("microsoft.powershell")
        })
}

fn targets_inaccessible_windows_apps_powershell(path: &std::path::Path) -> bool {
    is_inaccessible_windows_apps_powershell_path(path)
        || std::fs::canonicalize(path)
            .ok()
            .is_some_and(|resolved| is_inaccessible_windows_apps_powershell_path(&resolved))
}

/// Windows App Execution Alias（应用执行别名）识别。
///
/// Microsoft Store 打包应用会在 `%LOCALAPPDATA%\Microsoft\WindowsApps\` 下放置
/// 0 字节的 reparse point（tag `0x8000001B` = `IO_REPARSE_TAG_APPEXECLINK`）。
/// 执行它需要 AppX 激活框架，而 **受限令牌（unelevated 沙箱）无法激活打包应用**，
/// `CreateProcessAsUserW` 会直接返回 `ERROR_ACCESS_DENIED(5)`，进程根本没有创建。
/// 因此沙箱内不能把这些别名当作 shell 的 argv[0]。
///
/// 判定用文件属性而非路径，避免误判真正未打包的同名 exe。
#[cfg(windows)]
pub fn is_app_exec_alias(path: &std::path::Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    // `FILE_ATTRIBUTE_REPARSE_POINT`（winnt.h 定义为 0x400）。这里用字面量避免为本
    // 单一判定给 `codex-shell-command` 引入 `windows-sys` 依赖。
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    // `symlink_metadata` 不跟随 reparse point，才能看到别名本身的属性。
    std::fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 && metadata.len() == 0
    })
}

#[cfg(not(windows))]
pub fn is_app_exec_alias(_path: &std::path::Path) -> bool {
    false
}

/// shell 能否在受限令牌类沙箱里直接 CreateProcess。
///
/// 除 App Execution Alias 外，`\WindowsApps\` 下的打包 exe 也起不来
/// （实测 `0xC0070005`，缺包标识），所以两者一起排除。
pub fn is_sandbox_spawnable_shell_path(path: &std::path::Path) -> bool {
    !is_app_exec_alias(path)
        && !is_inaccessible_windows_apps_powershell_path(path)
        && !std::fs::canonicalize(path)
            .ok()
            .is_some_and(|resolved| is_inaccessible_windows_apps_powershell_path(&resolved))
}

fn is_windows_sandbox_compatible_powershell_path(path: &std::path::Path) -> bool {
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return false;
    }

    !targets_inaccessible_windows_apps_powershell(path) && is_sandbox_spawnable_shell_path(path)
}

fn get_windows_sandbox_compatible_powershell_path(
    binary_name: &str,
    fallback_paths: &[&str],
) -> Option<PathBuf> {
    if let Ok(mut paths) = which::which_all(binary_name)
        && let Some(path) = paths.find(|path| is_windows_sandbox_compatible_powershell_path(path))
    {
        return Some(path);
    }

    for path in fallback_paths {
        let path = std::path::Path::new(path);
        if is_windows_sandbox_compatible_powershell_path(path)
            && let Some(path) = file_exists(path)
        {
            return Some(path);
        }
    }

    None
}

fn get_shell_path(
    shell_type: ShellType,
    binary_name: &str,
    fallback_paths: &[&str],
) -> Option<PathBuf> {
    let default_shell_path = get_user_shell_path();
    if let Some(default_shell_path) = default_shell_path
        && detect_shell_type(&default_shell_path) == Some(shell_type)
        && file_exists(&default_shell_path).is_some()
    {
        return Some(default_shell_path);
    }

    if let Ok(path) = which::which(binary_name) {
        return Some(path);
    }

    for path in fallback_paths {
        if let Some(path) = file_exists(std::path::Path::new(path)) {
            return Some(path);
        }
    }

    None
}

const ZSH_FALLBACK_PATHS: &[&str] = &["/bin/zsh"];

fn get_zsh_shell() -> Option<DetectedShell> {
    let shell_path = get_shell_path(ShellType::Zsh, "zsh", ZSH_FALLBACK_PATHS);

    shell_path.map(|shell_path| DetectedShell {
        shell_type: ShellType::Zsh,
        shell_path,
    })
}

const BASH_FALLBACK_PATHS: &[&str] = &["/bin/bash", "/usr/bin/bash"];

fn get_bash_shell() -> Option<DetectedShell> {
    let shell_path = get_shell_path(ShellType::Bash, "bash", BASH_FALLBACK_PATHS);

    shell_path.map(|shell_path| DetectedShell {
        shell_type: ShellType::Bash,
        shell_path,
    })
}

const SH_FALLBACK_PATHS: &[&str] = &["/bin/sh"];

fn get_sh_shell() -> Option<DetectedShell> {
    let shell_path = get_shell_path(ShellType::Sh, "sh", SH_FALLBACK_PATHS);

    shell_path.map(|shell_path| DetectedShell {
        shell_type: ShellType::Sh,
        shell_path,
    })
}

// Note the `pwsh` and `powershell` fallback paths are where the respective
// shells are commonly installed on GitHub Actions Windows runners, but may not
// be present on all Windows machines:
// https://docs.github.com/en/actions/tutorials/build-and-test-code/powershell

#[cfg(windows)]
const PWSH_FALLBACK_PATHS: &[&str] = &[r#"C:\Program Files\PowerShell\7\pwsh.exe"#];
#[cfg(not(windows))]
const PWSH_FALLBACK_PATHS: &[&str] = &["/usr/local/bin/pwsh"];

#[cfg(windows)]
const POWERSHELL_FALLBACK_PATHS: &[&str] =
    &[r#"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"#];
#[cfg(not(windows))]
const POWERSHELL_FALLBACK_PATHS: &[&str] = &[];

/// 桌面壳注入的内置（便携）pwsh 路径环境变量，与上游 Codex 桌面端同名同语义：
/// 壳把安装包内嵌的 pwsh 7 绝对路径写入该变量，app-server 启动时读到并优先采用
/// （校验见 `is_valid_bundled_powershell_path`），彻底摆脱商店别名回退到 5.1。
pub const BUNDLED_POWERSHELL_ENV: &str = "CODEX_POWERSHELL_PATH";

fn is_powershell_exe(path: &std::path::Path) -> bool {
    path.file_name().is_some_and(|name| {
        name.eq_ignore_ascii_case("pwsh.exe") || name.eq_ignore_ascii_case("powershell.exe")
    })
}

fn has_pe_mz_header(path: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 2];
    file.read_exact(&mut header).is_ok() && &header == b"MZ"
}

fn is_local_disk_absolute_path(path: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Component;
        use std::path::Prefix;
        path.is_absolute()
            && matches!(
                path.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            )
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

/// 内置 pwsh 候选是否可信：本地磁盘绝对路径 + 真 exe 名 + 沙箱可启动（非商店别名/打包程序）
/// + PE 镜像头合法。与上游 `is_desktop_powershell_path` + `is_windows_image` 同口径。
pub fn is_valid_bundled_powershell_path(path: &std::path::Path) -> bool {
    is_local_disk_absolute_path(path)
        && is_powershell_exe(path)
        && file_exists(path).is_some()
        && is_sandbox_spawnable_shell_path(path)
        && has_pe_mz_header(path)
}

/// 定位安装包内置 pwsh：优先桌面壳注入的环境变量，其次「当前可运行文件同目录
/// `tools/powershell/pwsh.exe`」（无壳启动/外部常驻 app-server 时兜底）。
pub fn bundled_powershell_candidate() -> Option<PathBuf> {
    if let Ok(value) = std::env::var(BUNDLED_POWERSHELL_ENV) {
        let candidate = PathBuf::from(value);
        if is_valid_bundled_powershell_path(&candidate) {
            return Some(candidate);
        }
    }
    let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    let candidate = exe_dir.join("tools").join("powershell").join("pwsh.exe");
    is_valid_bundled_powershell_path(&candidate).then_some(candidate)
}

fn get_powershell_shell() -> Option<DetectedShell> {
    // 系统已装的真 pwsh（PATH 或标准安装位）优先；都没有时用安装包内置便携 pwsh，
    // 最后才落系统自带 powershell.exe(5.1)。内置候选存在性已校验，不在此重复起进程。
    let shell_path = get_shell_path(ShellType::PowerShell, "pwsh", PWSH_FALLBACK_PATHS)
        .or_else(bundled_powershell_candidate)
        .or_else(|| {
            get_shell_path(
                ShellType::PowerShell,
                "powershell",
                POWERSHELL_FALLBACK_PATHS,
            )
        });

    shell_path.map(|shell_path| DetectedShell {
        shell_type: ShellType::PowerShell,
        shell_path,
    })
}

/// Returns a replacement only when shell_path targets Store PowerShell and
/// an unpackaged PowerShell executable can be discovered.
///
/// The caller decides whether the sandbox backend requires a fallback. Normal shell discovery
/// intentionally keeps the user's ordered PATH selection unchanged.
pub fn fallback_powershell_shell_for_windows_sandbox(
    shell_path: &std::path::Path,
) -> Option<DetectedShell> {
    if !cfg!(windows) || !targets_inaccessible_windows_apps_powershell(shell_path) {
        return None;
    }

    let shell_path = get_windows_sandbox_compatible_powershell_path("pwsh", PWSH_FALLBACK_PATHS)
        .or_else(|| {
            bundled_powershell_candidate()
                .filter(|path| is_windows_sandbox_compatible_powershell_path(path))
        })
        .or_else(|| {
            get_windows_sandbox_compatible_powershell_path("powershell", POWERSHELL_FALLBACK_PATHS)
        })?;

    Some(DetectedShell {
        shell_type: ShellType::PowerShell,
        shell_path,
    })
}

fn get_cmd_shell() -> Option<DetectedShell> {
    let shell_path = get_shell_path(ShellType::Cmd, "cmd", &[]);

    shell_path.map(|shell_path| DetectedShell {
        shell_type: ShellType::Cmd,
        shell_path,
    })
}

/// 在 PATH 与已知安装位置里找一个「沙箱内能真正 CreateProcess」的可执行文件。
fn find_sandbox_spawnable_path(
    binary_names: &[&str],
    fallback_paths: &[PathBuf],
) -> Option<std::path::PathBuf> {
    for name in binary_names {
        if let Ok(paths) = which::which_all(name)
            && let Some(path) = paths
                .into_iter()
                .find(|path| is_sandbox_spawnable_shell_path(path))
        {
            return Some(path);
        }
    }

    for path in fallback_paths {
        if is_sandbox_spawnable_shell_path(path)
            && let Some(path) = file_exists(path)
        {
            return Some(path);
        }
    }

    None
}

/// PowerShell 家族推断（决定给模型的语法约束提示）。
///
/// `powershell.exe` 是 Windows PowerShell（≤5.1），`pwsh.exe` 是 PowerShell 7+。
/// 只按文件名判断，不额外起进程探测版本，避免每条命令多一次 spawn。
pub fn powershell_edition(shell_path: &std::path::Path) -> Option<&'static str> {
    let name = shell_path
        .file_name()?
        .to_string_lossy()
        .to_ascii_lowercase();
    match name.as_str() {
        "powershell.exe" => Some("Windows PowerShell 5.1"),
        "pwsh.exe" => Some("PowerShell 7+"),
        _ => None,
    }
}

/// 沙箱内 shell 选择的结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxShellOutcome {
    /// 该 shell 本身就能在沙箱内启动，无需改动。
    Unchanged,
    /// 已从不可启动的 shell 换成等价的可启动 shell。
    Replaced {
        shell: DetectedShell,
        /// 面向模型的说明：换了什么、为什么换、真实版本不支持哪些语法。
        notice: String,
    },
    /// 需要替换但找不到任何可启动的等价 shell。
    Unavailable {
        requested: std::path::PathBuf,
        /// 面向模型的说明：为什么起不来、建议改用哪种 shell。
        notice: String,
    },
}

/// 把「沙箱内无法启动」的 shell 换成可启动的等价 shell。
///
/// 受限令牌沙箱不能激活 Microsoft Store 打包应用（App Execution Alias 与
/// `\WindowsApps\` 下的打包 exe 都会 `ERROR_ACCESS_DENIED` / `0xC0070005`），
/// 而这些别名在 PATH 里往往排在真正未打包的同名程序之前（`pwsh` 尤其常见）。
/// 这里按 shell 类型重新挑选，并把结论通过 `notice` 透给模型，避免它反复
/// 用同一条命令踩同一个坑。
pub fn sandbox_compatible_shell(shell: &DetectedShell) -> SandboxShellOutcome {
    if is_sandbox_spawnable_shell_path(&shell.shell_path) {
        return SandboxShellOutcome::Unchanged;
    }

    let requested = shell.shell_path.clone();
    // PowerShell 的后备顺序：系统标准位 pwsh 7 → 安装包内置便携 pwsh → 系统 5.1。
    // 内置候选只在文件真实存在且校验通过时入列，否则链路与改造前一致。
    let powershell_fallbacks: Vec<PathBuf> = [
        Some(PathBuf::from(r#"C:\Program Files\PowerShell\7\pwsh.exe"#)),
        bundled_powershell_candidate(),
        Some(PathBuf::from(
            r#"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"#,
        )),
    ]
    .into_iter()
    .flatten()
    .collect();
    let (candidates, fallbacks): (&[&str], Vec<PathBuf>) = match shell.shell_type {
        // 只按 pwsh 名查 PATH：PATH 里的 powershell 恒为 5.1 家族，必须排在
        // 回退表（系统标准位 pwsh 7 → 内置便携 pwsh → 系统 5.1）之后，
        // 否则系统 5.1 会抢在内置 pwsh 之前被选中（实测踩过）。
        ShellType::PowerShell => (&["pwsh"], powershell_fallbacks),
        ShellType::Cmd => (
            &["cmd"],
            vec![PathBuf::from(r#"C:\Windows\System32\cmd.exe"#)],
        ),
        ShellType::Bash => (
            &["bash"],
            vec![PathBuf::from(r#"C:\Program Files\Git\bin\bash.exe"#)],
        ),
        ShellType::Zsh => (&["zsh"], Vec::new()),
        ShellType::Sh => (&["sh"], Vec::new()),
    };

    let Some(replacement_path) = find_sandbox_spawnable_path(candidates, &fallbacks) else {
        return SandboxShellOutcome::Unavailable {
            requested: requested.clone(),
            notice: format!(
                "shell `{}` 无法在受限令牌沙箱内启动（Microsoft Store 应用执行别名/打包程序需 AppX 激活，沙箱拿不到该权限），\
                 且本机未找到可替代的未打包 `{}`。请改用沙箱内可用的 shell（如 `cmd` / `powershell`），不要重复尝试该路径。",
                requested.display(),
                shell.shell_type.name()
            ),
        };
    };

    let shell_name = shell.shell_type.name();
    let replacement = DetectedShell {
        shell_type: shell.shell_type,
        shell_path: replacement_path.clone(),
    };
    let expected_edition = powershell_edition(&replacement_path);
    let notice = match (shell.shell_type, expected_edition) {
        (ShellType::PowerShell, Some("PowerShell 7+")) => format!(
            "沙箱已把 shell 从 `{}`（无法在沙箱内启动：Microsoft Store 应用执行别名/打包程序需要 AppX 激活）\
             替换为 `{}`（PowerShell 7+）。请按 PowerShell 7 语法写命令，`&&`/`||` 链式操作符、\
             `??` 空合并、三元运算符 `? :` 等可用；不要重复使用原别名路径。",
            requested.display(),
            replacement_path.display()
        ),
        (ShellType::PowerShell, Some(edition)) => format!(
            "沙箱已把 shell 从 `{}`（无法在沙箱内启动：Microsoft Store 应用执行别名/打包程序需要 AppX 激活）\
             替换为 `{}`（{edition}）。请按该版本语法写命令：{edition} 不支持的写法要避开，\
             例如 `&&`/`||` 链式操作符、`??` 空合并、三元运算符 `? :`、`-Parallel`、`-AsByteStream` \
             都需要改用 `;` 分隔、`if/else` 与兼容参数；需要新版语法时请显式改用未打包安装的 `pwsh`，不要重复使用原别名路径。",
            requested.display(),
            replacement_path.display()
        ),
        _ => format!(
            "沙箱已把 `{shell_name}` 从 `{}`（无法在沙箱内启动）替换为 `{}`。请继续使用后者，不要重复尝试原路径。",
            requested.display(),
            replacement_path.display()
        ),
    };

    SandboxShellOutcome::Replaced {
        shell: replacement,
        notice,
    }
}

pub fn ultimate_fallback_shell() -> DetectedShell {
    if cfg!(windows) {
        DetectedShell {
            shell_type: ShellType::Cmd,
            shell_path: PathBuf::from("cmd.exe"),
        }
    } else {
        DetectedShell {
            shell_type: ShellType::Sh,
            shell_path: PathBuf::from("/bin/sh"),
        }
    }
}

/// Uses the model-provided path only to select a shell type, then discovers its executable.
pub fn get_shell_by_model_provided_path(shell_path: &PathBuf) -> DetectedShell {
    detect_shell_type(shell_path)
        .and_then(get_shell)
        .unwrap_or_else(ultimate_fallback_shell)
}

pub fn get_shell(shell_type: ShellType) -> Option<DetectedShell> {
    match shell_type {
        ShellType::Zsh => get_zsh_shell(),
        ShellType::Bash => get_bash_shell(),
        ShellType::PowerShell => get_powershell_shell(),
        ShellType::Sh => get_sh_shell(),
        ShellType::Cmd => get_cmd_shell(),
    }
}

pub fn default_user_shell() -> DetectedShell {
    // Windows 上用户 shell 由桌面壳经 CODEX_POWERSHELL_PATH 注入（内置便携 pwsh）；
    // 其它平台沿用 passwd 记录的登录 shell。
    #[cfg(windows)]
    let path = std::env::var_os(BUNDLED_POWERSHELL_ENV).map(PathBuf::from);
    #[cfg(not(windows))]
    let path = get_user_shell_path();
    default_user_shell_from_path(path)
}

pub fn default_user_shell_from_path(user_shell_path: Option<PathBuf>) -> DetectedShell {
    if cfg!(windows) {
        // 注入的内置 pwsh 须过完整校验（本地磁盘绝对路径/真 exe/非商店别名/PE 头）才采用；
        // 不合格直接走正常发现（系统 pwsh → 内置候选 → 5.1），不信任未校验的路径字符串。
        if let Some(path) = user_shell_path
            && is_valid_bundled_powershell_path(&path)
        {
            return DetectedShell {
                shell_type: ShellType::PowerShell,
                shell_path: path,
            };
        }
        get_shell(ShellType::PowerShell).unwrap_or_else(ultimate_fallback_shell)
    } else {
        let user_default_shell = user_shell_path
            .and_then(|shell| detect_shell_type(&shell))
            .and_then(get_shell);

        let shell_with_fallback = if cfg!(target_os = "macos") {
            user_default_shell
                .or_else(|| get_shell(ShellType::Zsh))
                .or_else(|| get_shell(ShellType::Bash))
        } else {
            user_default_shell
                .or_else(|| get_shell(ShellType::Bash))
                .or_else(|| get_shell(ShellType::Zsh))
        };

        shell_with_fallback.unwrap_or_else(ultimate_fallback_shell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn elevated_sandbox_filter_rejects_store_and_script_powershell_paths() {
        for path in [
            r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.4.0_x64__8wekyb3d8bbwe\pwsh.exe",
            r"C:\Program Files\WindowsApps\Microsoft.PowerShellPreview_8wekyb3d8bbwe\pwsh.exe",
            r"C:\Users\user\AppData\Local\Microsoft\WindowsApps\pwsh.exe",
            r"C:\Users\user\AppData\Local\Microsoft\WindowsApps\powershell.exe",
            r"C:\Users\user\AppData\Local\Microsoft\WindowsApps\Microsoft.PowerShell_8wekyb3d8bbwe\pwsh.exe",
            r"C:\PROGRAM FILES\WINDOWSAPPS\MICROSOFT.POWERSHELL\PWSH.EXE",
            r"C:\portable\pwsh.cmd",
        ] {
            assert!(!is_windows_sandbox_compatible_powershell_path(
                std::path::Path::new(path)
            ));
        }

        for path in [
            r"C:\Program Files\PowerShell\7\pwsh.exe",
            r"C:\Program Files\WindowsApps\OpenAI.CodexPrimaryRuntime.v26-813-10124-0_26.813.10124.0_x64__3k8sg7r9htsxt\dependencies\native\powershell\pwsh.exe",
            r"C:\Program Files\WindowsApps\OpenAI.CodexPrimaryRuntime.v26-813-10124-0_26.813.10124.0_arm64__3k8sg7r9htsxt\dependencies\native\powershell\pwsh.exe",
            r"C:\PROGRAM FILES\WINDOWSAPPS\OPENAI.CODEXPRIMARYRUNTIME.V26-813-10124-0\DEPENDENCIES\NATIVE\POWERSHELL\PWSH.EXE",
            r"\\?\C:\Program Files\WindowsApps\OpenAI.CodexPrimaryRuntime.v26-813-10124-0\dependencies\native\powershell\pwsh.exe",
            r"C:\Users\user\.cache\codex-runtimes\codex-primary-runtime\dependencies\native\powershell\pwsh.exe",
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
            r"C:\portable\NotWindowsApps\pwsh.EXE",
        ] {
            assert!(is_windows_sandbox_compatible_powershell_path(
                std::path::Path::new(path)
            ));
        }
    }

    #[test]
    fn elevated_sandbox_filter_preserves_ordered_fallback() {
        let portable = PathBuf::from(
            r"C:\Users\user\.cache\codex-runtimes\codex-primary-runtime\dependencies\native\powershell\pwsh.exe",
        );
        let found = [
            PathBuf::from(
                r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.4.0_x64__8wekyb3d8bbwe\pwsh.exe",
            ),
            PathBuf::from(r"C:\Users\user\AppData\Local\Microsoft\WindowsApps\pwsh.exe"),
            PathBuf::from(r"C:\runtime\dependencies\bin\fallback\pwsh.cmd"),
            portable.clone(),
            PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"),
        ]
        .into_iter()
        .find(|path| is_windows_sandbox_compatible_powershell_path(path));

        assert_eq!(found, Some(portable));
    }

    #[test]
    fn test_detect_shell_type() {
        assert_eq!(
            detect_shell_type(PathBuf::from("zsh")),
            Some(ShellType::Zsh)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("bash")),
            Some(ShellType::Bash)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("pwsh")),
            Some(ShellType::PowerShell)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("powershell")),
            Some(ShellType::PowerShell)
        );
        assert_eq!(detect_shell_type(PathBuf::from("fish")), None);
        assert_eq!(detect_shell_type(PathBuf::from("other")), None);
        assert_eq!(
            detect_shell_type(PathBuf::from("/bin/zsh")),
            Some(ShellType::Zsh)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("/bin/bash")),
            Some(ShellType::Bash)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("/usr/bin/bash")),
            Some(ShellType::Bash)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("powershell.exe")),
            Some(ShellType::PowerShell)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from(if cfg!(windows) {
                "C:\\windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
            } else {
                "/usr/local/bin/pwsh"
            })),
            Some(ShellType::PowerShell)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("pwsh.exe")),
            Some(ShellType::PowerShell)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("/usr/local/bin/pwsh")),
            Some(ShellType::PowerShell)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("/bin/sh")),
            Some(ShellType::Sh)
        );
        assert_eq!(detect_shell_type(PathBuf::from("sh")), Some(ShellType::Sh));
        assert_eq!(
            detect_shell_type(PathBuf::from("cmd")),
            Some(ShellType::Cmd)
        );
        assert_eq!(
            detect_shell_type(PathBuf::from("cmd.exe")),
            Some(ShellType::Cmd)
        );
    }
    #[test]
    fn sandbox_compatible_shell_keeps_spawnable_shell_unchanged() {
        // 真实未打包 exe（测试进程自身）应判定为可沙箱启动，不做替换。
        let exe = std::env::current_exe().expect("current exe");
        let shell = DetectedShell {
            shell_type: ShellType::Cmd,
            shell_path: exe,
        };
        assert_eq!(
            sandbox_compatible_shell(&shell),
            SandboxShellOutcome::Unchanged
        );
    }

    #[test]
    fn app_exec_alias_is_detected_and_rejected_for_sandbox() {
        // 0 字节 reparse point 才是 App Execution Alias；普通文件不是。
        let dir = tempfile::TempDir::new().expect("tempdir");
        let normal = dir.path().join("pwsh.exe");
        std::fs::write(&normal, b"not-an-alias").expect("write");
        assert!(!is_app_exec_alias(&normal));
        assert!(is_sandbox_spawnable_shell_path(&normal));
        // 不存在的路径不能被误判成别名。
        assert!(!is_app_exec_alias(&dir.path().join("missing.exe")));
    }

    #[test]
    fn powershell_edition_comes_from_binary_name() {
        assert_eq!(
            powershell_edition(std::path::Path::new(
                r"C:\Windows\System32\WindowsPowerShell1.0\powershell.exe"
            )),
            Some("Windows PowerShell 5.1")
        );
        assert_eq!(
            powershell_edition(std::path::Path::new(
                r"C:\Program Files\PowerShell\pwsh.exe"
            )),
            Some("PowerShell 7+")
        );
        assert_eq!(powershell_edition(std::path::Path::new("cmd.exe")), None);
    }

    #[cfg(windows)]
    #[test]
    fn bundled_powershell_validation_accepts_pe_and_rejects_untrusted_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        // 真 PE（MZ 头）+ 正确文件名 → 可信内置 pwsh。
        let good = dir.path().join("pwsh.exe");
        std::fs::write(&good, b"MZ\x90\x00fake-pe-body").expect("write good");
        assert!(is_valid_bundled_powershell_path(&good));
        assert_eq!(
            default_user_shell_from_path(Some(good.clone())).shell_path,
            good
        );
        // 无 MZ 头的文本文件不可信。
        let fake = dir.path().join("sub").join("pwsh.exe");
        std::fs::create_dir_all(fake.parent().expect("parent")).expect("mkdir");
        std::fs::write(&fake, b"not a pe").expect("write fake");
        assert!(!is_valid_bundled_powershell_path(&fake));
        // .cmd shim 不算 exe。
        let shim = dir.path().join("pwsh.cmd");
        std::fs::write(&shim, b"MZ shim").expect("write shim");
        assert!(!is_valid_bundled_powershell_path(&shim));
        // 不存在的路径不可信，默认 shell 不采用它。
        let missing = dir.path().join("missing").join("pwsh.exe");
        assert!(!is_valid_bundled_powershell_path(&missing));
        assert_ne!(
            default_user_shell_from_path(Some(missing.clone())).shell_path,
            missing
        );
    }

    /// 手动端到端：`CODEX_POWERSHELL_PATH=<staged pwsh> cargo test -p codex-shell-command --lib -- --ignored`
    /// 验证开发机上商店别名在场时，默认 shell 仍命中环境变量指向的未打包 pwsh。
    #[cfg(windows)]
    #[test]
    #[ignore = "manual e2e: set CODEX_POWERSHELL_PATH to the staged portable pwsh.exe"]
    fn bundled_pwsh_from_env_is_discovered() {
        let expected = std::env::var_os(BUNDLED_POWERSHELL_ENV).expect("env must be set");
        let shell = default_user_shell();
        assert_eq!(
            shell.shell_path.to_string_lossy().to_ascii_lowercase(),
            PathBuf::from(expected)
                .to_string_lossy()
                .to_ascii_lowercase()
        );
        assert_eq!(powershell_edition(&shell.shell_path), Some("PowerShell 7+"));
        assert!(is_sandbox_spawnable_shell_path(&shell.shell_path));
    }

    /// 回归：沙箱替换不得先选 PATH 里的 powershell(5.1) 而跳过回退表里的 pwsh 7。
    /// 候选只查 pwsh 名，回退序为标准位 → 内置便携(env 指向) → 系统 5.1。
    #[cfg(windows)]
    #[test]
    fn sandbox_replacement_prefers_bundled_pwsh7_over_system_powershell51() {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK.lock().expect("env lock");
        let dir = tempfile::tempdir().expect("tempdir");
        let bundled = dir.path().join("tools").join("powershell").join("pwsh.exe");
        std::fs::create_dir_all(bundled.parent().expect("parent")).expect("mkdir");
        std::fs::write(&bundled, b"MZ\x90\x00fake-pe").expect("write bundled");
        // 商店别名形态路径（文件不存在，仅路径命中不可达规则）。
        let alias = dir.path().join("WindowsApps").join("pwsh.exe");
        let previous = std::env::var_os(BUNDLED_POWERSHELL_ENV);
        // SAFETY: 持有 ENV_LOCK 且窗口内只同步调用本模块逻辑，结束后立即恢复原值。
        unsafe {
            std::env::set_var(BUNDLED_POWERSHELL_ENV, &bundled);
        }
        let outcome = sandbox_compatible_shell(&DetectedShell {
            shell_type: ShellType::PowerShell,
            shell_path: alias,
        });
        // SAFETY: 同上，恢复窗口外的原环境变量。
        unsafe {
            match previous {
                Some(value) => std::env::set_var(BUNDLED_POWERSHELL_ENV, value),
                None => std::env::remove_var(BUNDLED_POWERSHELL_ENV),
            }
        }
        match outcome {
            SandboxShellOutcome::Replaced { shell, notice } => {
                assert_eq!(powershell_edition(&shell.shell_path), Some("PowerShell 7+"));
                assert!(
                    !shell
                        .shell_path
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .contains("windowspowershell"),
                    "must not fall back to 5.1: {} notice={notice}",
                    shell.shell_path.display()
                );
                assert!(is_sandbox_spawnable_shell_path(&shell.shell_path));
            }
            other => panic!("expected pwsh7 replacement, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn store_alias_replacement_reports_notice_for_the_model() {
        // 只在真正存在 Store 别名时验证替换与提示文案。
        let alias = std::path::PathBuf::from(std::env::var("LOCALAPPDATA").unwrap_or_default())
            .join(r"Microsoft\WindowsApps\pwsh.exe");
        if !alias.exists() {
            return;
        }
        let shell = DetectedShell {
            shell_type: ShellType::PowerShell,
            shell_path: alias.clone(),
        };
        match sandbox_compatible_shell(&shell) {
            SandboxShellOutcome::Replaced { shell, notice } => {
                assert!(is_sandbox_spawnable_shell_path(&shell.shell_path));
                assert_ne!(shell.shell_path, alias);
                // 提示必须同时说清「换了什么」和「按哪个版本写」。
                assert!(notice.contains("替换为"), "notice={notice}");
                assert!(
                    notice.contains("PowerShell 7+") || notice.contains("Windows PowerShell 5.1")
                );
            }
            other => panic!("expected replacement for store alias, got {other:?}"),
        }
    }
}
