use std::path::PathBuf;

use codex_utils_absolute_path::AbsolutePathBuf;

use crate::command_safety::try_parse_powershell_commands;
use crate::shell_detect::ShellType;
use crate::shell_detect::detect_shell_type;

const POWERSHELL_FLAGS: &[&str] = &["-nologo", "-noprofile", "-command", "-c"];

/// Prefixed command for powershell shell calls to request UTF-8 console output.
pub const UTF8_OUTPUT_PREFIX: &str =
    "try { [Console]::OutputEncoding=[System.Text.Encoding]::UTF8 } catch {}\n";

pub fn prefix_powershell_script_with_utf8(command: &[String]) -> Vec<String> {
    let Some((_, script)) = extract_powershell_command(command) else {
        return command.to_vec();
    };

    let trimmed = script.trim_start();
    let script = if trimmed.starts_with(UTF8_OUTPUT_PREFIX) {
        script.to_string()
    } else {
        format!("{UTF8_OUTPUT_PREFIX}{script}")
    };

    let mut command: Vec<String> = command[..(command.len() - 1)]
        .iter()
        .map(std::string::ToString::to_string)
        .collect();
    command.push(script);
    command
}

/// 检测 PowerShell 脚本里两类确定性坏味道，命中返回给模型的拒绝说明（None = 放行）。
///
/// 背景（真实翻车样本）：模型按 bash 习惯写命令，而 PowerShell 双引号串里
/// 反斜杠不是转义符、`$` 会被外层先展开，于是：
/// 1. 双层嵌套：`powershell -Command "...$img.Save(...)..."` —— `$img` 被外层吃空，
///    内层看到 `=[System.Drawing.Image]::FromFile()` 直接 ParserError；
/// 2. `python -c` 多行/内嵌引号：`python -c "...\"...\"..."` 或多行脚本塞进 -c，
///    内层引号被剥掉后 Python 报 SyntaxError（常还会近乎原样重试再烧一次）。
///
/// 只拦截这两类明确坏味道；一行的简单 `python -c`（无内嵌引号/变量）放行，
/// 探测命令、管道截取等不在此列（靠提示纪律处理，不做泛化猜测）。
pub fn check_powershell_script_smells(script: &str) -> Option<String> {
    if has_nested_powershell_invocation(script) {
        return Some(
            "拒绝执行：检测到双层 PowerShell 嵌套（`powershell|pwsh -Command \"...$...\"`）。\
             当前 exec 已经运行在 PowerShell 里，外层双引号会先把 $ 变量展开吃空，内层必然解析失败。\
             请直接写脚本本体（剥掉外层 `powershell -Command` 包装）；确实需要子 PowerShell 时，\
             把脚本落一个 .ps1 文件再调用，或用脚本块形式 `& pwsh -NoProfile -Command { ... }`。"
                .to_string(),
        );
    }
    if has_problematic_python_dash_c(script) {
        return Some(
            "拒绝执行：检测到 `python -c` 内嵌多行代码或引号。PowerShell 双引号里反斜杠不是转义符、\
             $ 变量会被提前展开，内层引号会被剥掉导致 SyntaxError。\
             请改用单引号 here-string 管道 `@'...'@ | python -`，或用 apply_patch 落一个 .py 文件再执行；\
             只有一行简单表达式时才可用 `python -c`，且外层用单引号包裹。"
                .to_string(),
        );
    }
    None
}

/// 脚本里是否出现 `powershell|pwsh[.exe] ... -Command|-c ...` 且其后双引号串内含 `$`。
fn has_nested_powershell_invocation(script: &str) -> bool {
    // 只能在字符边界上切片：按字节 i+=1 推进时，i 落进多字节字符内部
    // （如中文文件名/表头字面量）再做 &script[i..] 会直接 panic
    // `start byte index N is not a char boundary`（2026-12-23 实测 15 次）。
    for (i, _) in script.char_indices() {
        if let Some(end) = match_powershell_word(&script[i..]) {
            // end 是 ASCII 单词长度，after 必落在字符边界上。
            let after = i + end;
            if let Some(flag_end) = find_command_flag(&script[after..]) {
                let args_start = after + flag_end;
                if contains_dollar_in_double_quotes(&script[args_start..]) {
                    return true;
                }
            }
        }
    }
    false
}

/// 在 `s` 开头匹配 powershell/pwsh 单词（含可选 .exe），要求词前是命令边界、词后是空白或开关；
/// 返回匹配长度（不含前导边界字符）。
fn match_powershell_word(s: &str) -> Option<usize> {
    let lower: String = s.chars().take(12).collect::<String>().to_ascii_lowercase();
    for word in ["powershell.exe", "pwsh.exe", "powershell", "pwsh"] {
        if lower.starts_with(word) {
            let rest = &s[word.len()..];
            // 词后必须不是字母数字（避免 powershell_ise 之类误判），.exe 已在词内时同理。
            let next_ok = rest
                .chars()
                .next()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            if next_ok {
                return Some(word.len());
            }
        }
    }
    None
}

/// 在 `s` 里找第一个独立的 `-Command` 或 `-c` 开关，返回其结束字节偏移。
fn find_command_flag(s: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    let mut search_from = 0usize;
    loop {
        let rel = lower[search_from..].find("-c")?;
        let start = search_from + rel;
        let flag = if lower[start..].starts_with("-command") {
            "-command"
        } else {
            "-c"
        };
        let after = start + flag.len();
        let boundary_ok = lower[..start]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace);
        let tail_ok = lower[after..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if boundary_ok && tail_ok {
            return Some(after);
        }
        // start 指向 ASCII '-'（find("-c") 的命中点），start+1 是下一字符的
        // 边界；lower 由 to_ascii_lowercase 生成，与原串字节偏移逐一对应。
        search_from = start + 1;
        if search_from >= lower.len() {
            return None;
        }
    }
}

/// `s` 里是否存在位于双引号串内的 `$`（单引号串内的 $ 不展开，不算）。
fn contains_dollar_in_double_quotes(s: &str) -> bool {
    let mut in_single = false;
    let mut in_double = false;
    let mut prev = '\0';
    for c in s.chars() {
        match c {
            '\'' if !in_double => {
                if in_single && prev == '\'' {
                    // '' 是单引号串内的转义，保持在串内。
                    prev = c;
                    continue;
                }
                in_single = !in_single;
            }
            '"' if !in_single && prev != '`' => in_double = !in_double,
            '$' if in_double => return true,
            _ => {}
        }
        prev = c;
    }
    false
}

/// 脚本里是否出现带多行代码、内嵌转义引号或 $ 展开风险的 `python -c "..."`。
fn has_problematic_python_dash_c(script: &str) -> bool {
    // 按空白切词定位 python 系可执行名 + 其后的 -c；-X utf8 等开关跳过。
    // 用 char_indices 记录 token 起点：旧 fold 以 idx+1 推算下一词起点，
    // 假设空白恒为 1 字节，遇全角空格（U+3000，3 字节）等宽字符时起点
    // 落在字符内部、切片 panic；且从不收尾，末尾 token 被丢弃。
    let mut tokens: Vec<(usize, &str)> = Vec::new();
    let mut token_start: Option<usize> = None;
    for (idx, ch) in script.char_indices() {
        if ch.is_whitespace() {
            if let Some(start) = token_start.take() {
                tokens.push((start, &script[start..idx]));
            }
        } else if token_start.is_none() {
            token_start = Some(idx);
        }
    }
    if let Some(start) = token_start {
        tokens.push((start, &script[start..]));
    }
    let mut idx = 0usize;
    while idx < tokens.len() {
        let token = tokens[idx].1;
        if is_python_executable_token(token) {
            // -c 一般在紧随其后的几个开关之内（-X utf8 / -u 等）。
            let mut j = idx + 1;
            let mut found_dash_c = false;
            while j < tokens.len() && j <= idx + 4 {
                let t = tokens[j].1;
                if t == "-c" {
                    found_dash_c = true;
                    break;
                }
                if !t.starts_with('-') {
                    break;
                }
                j += 1;
            }
            if found_dash_c
                && let Some(arg_start) = script[tokens[j].0 + tokens[j].1.len()..]
                    .find(|c: char| !c.is_whitespace())
                    .map(|off| tokens[j].0 + tokens[j].1.len() + off)
                && let Some(quote) = script[arg_start..].chars().next()
                && (quote == '"' || quote == '\'')
                && python_dash_c_argument_is_problematic(&script[arg_start..], quote)
            {
                return true;
            }
        }
        idx += 1;
    }
    false
}

fn is_python_executable_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    if stem == "py" {
        return true;
    }
    // python / python3 / python3.11 等
    stem.strip_prefix("python")
        .is_some_and(|rest| rest.is_empty() || rest.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

/// 从引号开头扫描 -c 参数：多行、\" 转义引号、双引号内 $字母 展开，未闭合都算坏味道。
fn python_dash_c_argument_is_problematic(arg: &str, quote: char) -> bool {
    let mut prev = '\0';
    let mut chars = arg[quote.len_utf8()..].chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            return true;
        }
        if quote == '"' && prev == '\\' && c == '"' {
            // PowerShell 里 \" 不是转义：这个引号会提前结束外层字符串。
            return true;
        }
        if quote == '"' && c == '$' {
            // 双引号内 $字母/_/{/( 是变量/子表达式展开，会被外层先吃掉；
            // 其余位置的 $（如正则里的字面 $）放行。
            if chars
                .peek()
                .is_some_and(|n| n.is_ascii_alphabetic() || *n == '_' || *n == '{' || *n == '(')
            {
                return true;
            }
        }
        if c == quote && prev != '\\' {
            return false;
        }
        prev = c;
    }
    // 未闭合即坏味道。
    true
}

const EXIT_CODE_GUARD: &str =
    "if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { exit $LASTEXITCODE }";

/// 分号串断路改写：多条顶层语句用 `;` 串联时，在每条之后（末条除外）插入退出码透传检查，
/// 前步以非零退出码结束的原生命令失败不会被后步的 0 掩盖（样本 ord=392 的掩盖型假成功）。
///
/// 只切括号深度 0 的分号（for 头、哈希表、脚本块内部不动），字符串/here-string 内的分号不动；
/// 脚本已含 `&&`（pwsh 7 短路链）或 `$LASTEXITCODE` 检查时原样返回。
pub fn rewrite_powershell_semicolon_chain(script: &str) -> String {
    if script.contains("&&") || script.contains("$LASTEXITCODE") {
        return script.to_string();
    }
    let statements = split_top_level_semicolons(script);
    let nonempty: Vec<&str> = statements
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if nonempty.len() < 2 {
        return script.to_string();
    }
    let mut out = String::new();
    for (i, stmt) in nonempty.iter().enumerate() {
        if i > 0 {
            out.push('\n');
            out.push_str(EXIT_CODE_GUARD);
            out.push('\n');
        }
        out.push_str(stmt);
    }
    out
}

/// 按顶层 `;` 切分（跟踪引号、here-string 与 ()/[]/{} 深度）。
fn split_top_level_semicolons(script: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = script.chars().peekable();
    let mut depth: i32 = 0;
    let mut in_single = false;
    let mut in_double = false;
    while let Some(c) = chars.next() {
        if in_single {
            current.push(c);
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    current.push(chars.next().unwrap_or_default());
                } else {
                    in_single = false;
                }
            }
            continue;
        }
        if in_double {
            current.push(c);
            if c == '"' {
                in_double = false;
            }
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                current.push(c);
            }
            '"' => {
                in_double = true;
                current.push(c);
            }
            '@' if matches!(chars.peek(), Some(&'\'' | &'"')) => {
                // here-string 原样吞到 @' / "@ 收尾（收尾须在行首，简化为找最近的同形收尾）。
                let quote = chars.peek().copied().unwrap_or_default();
                current.push(c);
                current.push(chars.next().unwrap_or_default());
                let closer: String = ['@', quote].iter().collect();
                loop {
                    match chars.next() {
                        None => break,
                        Some(ch) => {
                            current.push(ch);
                            let tail: String = current
                                .chars()
                                .rev()
                                .take(2)
                                .collect::<String>()
                                .chars()
                                .rev()
                                .collect();
                            if tail == closer {
                                break;
                            }
                        }
                    }
                }
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(c);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                current.push(c);
            }
            ';' if depth <= 0 => {
                parts.push(std::mem::take(&mut current));
            }
            _ => current.push(c),
        }
    }
    parts.push(current);
    parts
}

/// Extract the PowerShell script body from an invocation such as:
///
/// - ["pwsh", "-NoProfile", "-Command", "Get-ChildItem -Recurse | Select-String foo"]
/// - ["powershell.exe", "-Command", "Write-Host hi"]
/// - ["powershell", "-NoLogo", "-NoProfile", "-Command", "...script..."]
///
/// Returns (`shell`, `script`) when the first arg is a PowerShell executable and a
/// `-Command` (or `-c`) flag is present followed by a script string.
pub fn extract_powershell_command(command: &[String]) -> Option<(&str, &str)> {
    if command.len() < 3 {
        return None;
    }

    let shell = &command[0];
    if !matches!(
        detect_shell_type(PathBuf::from(shell)),
        Some(ShellType::PowerShell)
    ) {
        return None;
    }

    // Find the first occurrence of -Command (accept common short alias -c as well)
    let mut i = 1usize;
    while i + 1 < command.len() {
        let flag = &command[i];
        // Reject unknown flags
        if !POWERSHELL_FLAGS.contains(&flag.to_ascii_lowercase().as_str()) {
            return None;
        }
        if flag.eq_ignore_ascii_case("-Command") || flag.eq_ignore_ascii_case("-c") {
            let script = &command[i + 1];
            return Some((shell, script));
        }
        i += 1;
    }
    None
}

/// Parse the script body from a top-level PowerShell wrapper into argv-like commands.
///
/// This only unwraps the `-Command`/`-c` body from a PowerShell invocation we
/// already recognize, then lowers the script in-process.
pub fn parse_powershell_command_into_plain_commands(
    command: &[String],
) -> Option<Vec<Vec<String>>> {
    let (_, script) = extract_powershell_command(command)?;
    try_parse_powershell_commands(script)
}

/// Parse literal PowerShell commands without starting a PowerShell executable.
///
/// Unknown or dynamic syntax stays opaque so unfamiliar executables can be
/// evaluated without running them before approval.
pub fn parse_powershell_script_into_plain_commands(script: &str) -> Option<Vec<Vec<String>>> {
    try_parse_powershell_commands(script)
}

/// This function attempts to find a powershell.exe executable on the system.
pub fn try_find_powershell_executable_blocking() -> Option<AbsolutePathBuf> {
    try_find_powershellish_executable_in_path(&["powershell.exe"])
}

/// This function attempts to find a pwsh.exe executable on the system.
/// Note that pwsh.exe and powershell.exe are different executables:
///
/// - pwsh.exe is the cross-platform PowerShell Core (v6+) executable
/// - powershell.exe is the Windows PowerShell (v5.1 and earlier) executable
///
/// Further, while powershell.exe is included by default on Windows systems,
/// pwsh.exe must be installed separately by the user. And even when the user
/// has installed pwsh.exe, it may not be available in the system PATH, in which
/// case we attempt to locate it via other means.
pub fn try_find_pwsh_executable_blocking() -> Option<AbsolutePathBuf> {
    if let Some(ps_home) = std::process::Command::new("cmd")
        .args(["/C", "pwsh", "-NoProfile", "-Command", "$PSHOME"])
        .output()
        .ok()
        .and_then(|out| {
            if !out.status.success() {
                return None;
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let trimmed = stdout.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        })
    {
        let candidate = AbsolutePathBuf::resolve_path_against_base("pwsh.exe", &ps_home);

        if is_powershellish_executable_available(candidate.as_path()) {
            return Some(candidate);
        }
    }

    try_find_powershellish_executable_in_path(&["pwsh.exe"])
}

fn try_find_powershellish_executable_in_path(candidates: &[&str]) -> Option<AbsolutePathBuf> {
    for candidate in candidates {
        let Ok(resolved_path) = which::which(candidate) else {
            continue;
        };

        if !is_powershellish_executable_available(&resolved_path) {
            continue;
        }

        let Ok(abs_path) = AbsolutePathBuf::from_absolute_path(resolved_path) else {
            continue;
        };

        return Some(abs_path);
    }

    None
}

fn is_powershellish_executable_available(powershell_or_pwsh_exe: &std::path::Path) -> bool {
    // This test works for both powershell.exe and pwsh.exe.
    std::process::Command::new(powershell_or_pwsh_exe)
        .args(["-NoLogo", "-NoProfile", "-Command", "Write-Output ok"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::UTF8_OUTPUT_PREFIX;
    use super::check_powershell_script_smells;
    use super::extract_powershell_command;
    #[cfg(windows)]
    use super::parse_powershell_command_into_plain_commands;
    use super::parse_powershell_script_into_plain_commands;
    use super::prefix_powershell_script_with_utf8;
    use super::rewrite_powershell_semicolon_chain;

    #[test]
    fn extracts_basic_powershell_command() {
        let cmd = vec![
            "powershell".to_string(),
            "-Command".to_string(),
            "Write-Host hi".to_string(),
        ];
        let (_shell, script) = extract_powershell_command(&cmd).expect("extract");
        assert_eq!(script, "Write-Host hi");
    }

    #[test]
    fn extracts_lowercase_flags() {
        let cmd = vec![
            "powershell".to_string(),
            "-nologo".to_string(),
            "-command".to_string(),
            "Write-Host hi".to_string(),
        ];
        let (_shell, script) = extract_powershell_command(&cmd).expect("extract");
        assert_eq!(script, "Write-Host hi");
    }

    #[test]
    fn extracts_full_path_powershell_command() {
        let command = if cfg!(windows) {
            "C:\\windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe".to_string()
        } else {
            "/usr/local/bin/powershell.exe".to_string()
        };
        let cmd = vec![command, "-Command".to_string(), "Write-Host hi".to_string()];
        let (_shell, script) = extract_powershell_command(&cmd).expect("extract");
        assert_eq!(script, "Write-Host hi");
    }

    #[test]
    fn extracts_with_noprofile_and_alias() {
        let cmd = vec![
            "pwsh".to_string(),
            "-NoProfile".to_string(),
            "-c".to_string(),
            "Get-ChildItem | Select-String foo".to_string(),
        ];
        let (_shell, script) = extract_powershell_command(&cmd).expect("extract");
        assert_eq!(script, "Get-ChildItem | Select-String foo");
    }

    #[test]
    fn parses_powershell_command_chains_and_preserves_windows_paths() {
        assert_eq!(
            parse_powershell_script_into_plain_commands(r"echo safe && Remove-Item C:\important"),
            Some(vec![
                vec!["echo".to_string(), "safe".to_string()],
                vec!["Remove-Item".to_string(), r"C:\important".to_string()],
            ]),
        );
    }

    #[test]
    fn prefixes_powershell_command_with_best_effort_utf8() {
        let cmd = vec![
            "powershell".to_string(),
            "-Command".to_string(),
            "Write-Host hi".to_string(),
        ];

        let prefixed = prefix_powershell_script_with_utf8(&cmd);

        assert_eq!(
            prefixed,
            vec![
                "powershell".to_string(),
                "-Command".to_string(),
                format!("{UTF8_OUTPUT_PREFIX}Write-Host hi"),
            ]
        );
    }

    #[test]
    fn does_not_duplicate_utf8_prefix() {
        let cmd = vec![
            "powershell".to_string(),
            "-Command".to_string(),
            format!("{UTF8_OUTPUT_PREFIX}Write-Host hi"),
        ];

        assert_eq!(prefix_powershell_script_with_utf8(&cmd), cmd);
    }

    #[test]
    fn nested_powershell_invocation_with_dollar_is_rejected() {
        // 样本 ord=79：双层 powershell -Command "...$img..."，$ 会被外层展开吃空。
        let script =
            r#"powershell -Command "$img=[System.Drawing.Image]::FromFile($src); $img.Save($dst)"#;
        let reason = check_powershell_script_smells(script).expect("should reject");
        assert!(reason.contains("双层"), "reason={reason}");
        let script_pwsh = r#"pwsh -c "Write-Output $PSVersionTable""#;
        assert!(check_powershell_script_smells(script_pwsh).is_some());
    }

    #[test]
    fn nested_powershell_without_dollar_in_double_quotes_passes() {
        // 单引号内的 $ 不展开；无 $ 的嵌套调用不属于坏味道。
        assert!(check_powershell_script_smells("powershell -Command 'Write-Output $x'").is_none());
        assert!(check_powershell_script_smells(r#"powershell -Command "Get-Date""#).is_none());
        assert!(check_powershell_script_smells("Get-ChildItem $HOME").is_none());
    }

    #[test]
    fn python_dash_c_multiline_or_escaped_quotes_is_rejected() {
        // 样本 ord=139/347：python -c 多行脚本、内层 \" 引号。
        let multiline = "python -c \"import json\nprint(json.load(open('x.json')))\"";
        assert!(check_powershell_script_smells(multiline).is_some());
        let escaped = "python -c \"import re; m = re.search(\\\"(\\d+)\\\", s)\"";
        assert!(check_powershell_script_smells(escaped).is_some());
        let dollar = r#"python -c "print($HOME)""#;
        assert!(check_powershell_script_smells(dollar).is_some());
    }

    #[test]
    fn python_dash_c_simple_one_liner_passes() {
        assert!(check_powershell_script_smells(r#"python -c "print(1)""#).is_none());
        assert!(check_powershell_script_smells("python -X utf8 -c \"print('ok')\"").is_none());
        // 正则里的字面 $ 不展开，放行。
        assert!(
            check_powershell_script_smells(r#"python -c "print(re.search(r'\d+$', s))""#).is_none()
        );
        // here-string 喂给 python 是正道写法，不拦。
        let here = "@'\nimport json\nprint(json.load(open(r\"x.json\")))\n'@ | python -X utf8 -";
        assert!(check_powershell_script_smells(here).is_none());
    }

    #[test]
    fn semicolon_chain_gets_exit_code_guards() {
        // 样本 ord=392：python build.py; python inspect.py 的掩盖型失败。
        let script = "python build.py; python inspect.py";
        let rewritten = rewrite_powershell_semicolon_chain(script);
        assert!(
            rewritten.contains("python build.py\nif ($null -ne $LASTEXITCODE"),
            "{rewritten}"
        );
        assert!(rewritten.contains("python inspect.py"), "{rewritten}");
        // 末条之后不加守卫（单个守卫含 3 处 $LASTEXITCODE 引用）。
        assert_eq!(rewritten.matches("$LASTEXITCODE").count(), 3, "{rewritten}");
    }

    #[test]
    fn semicolon_rewrite_skips_strings_for_headers_and_chains() {
        // 字符串内的分号、for 头内的分号都不是顶层语句分隔。
        assert_eq!(
            rewrite_powershell_semicolon_chain(r#"Write-Output "a;b""#),
            r#"Write-Output "a;b""#
        );
        let for_loop = "for ($i = 0; $i -lt 3; $i++) { Write-Output $i }";
        assert_eq!(rewrite_powershell_semicolon_chain(for_loop), for_loop);
        // pwsh 7 的 && 短路链原样。
        let chain = "python a.py && python b.py";
        assert_eq!(rewrite_powershell_semicolon_chain(chain), chain);
        // 单条语句原样。
        assert_eq!(rewrite_powershell_semicolon_chain("Get-Date"), "Get-Date");
    }

    #[test]
    fn semicolon_chain_three_statements_two_guards() {
        let rewritten = rewrite_powershell_semicolon_chain("python a.py; python b.py; python c.py");
        assert_eq!(
            rewritten.matches("if ($null -ne $LASTEXITCODE").count(),
            2,
            "{rewritten}"
        );
    }

    #[test]
    fn cjk_scripts_do_not_panic_and_keep_verdicts() {
        // 2026-12-23 回归样本（开发会话 ord=88/161/188/231/251/385）：
        // 扫描器曾逐字节推进并按字节下标切片，命令含中文即在执行前 panic
        // `is not a char boundary`。带中文的合法命令应放行，确属坏味道的
        // 带中文版本仍应被检出。
        assert!(
            check_powershell_script_smells(
                "Get-Item -LiteralPath 'C:\\Users\\wjian\\.qwcode\\workspace\\2026-05-29_A股明细.xlsx' | Select-Object FullName,Length"
            )
            .is_none()
        );
        assert!(
            check_powershell_script_smells("markitdown '新闻明细.xlsx' | Select-Object -First 80")
                .is_none()
        );
        // python -c 简单一行，含中文筛选字面量 / 中文表头作 dict key：放行。
        let reason_cjk = check_powershell_script_smells(
            "python -c \"import csv; print([r for r in d if '医药' in r[2]])\"",
        );
        assert!(reason_cjk.is_none(), "reason={reason_cjk:?}");
        assert!(
            check_powershell_script_smells(
                "python -c \"mc={r['证券代码']: r for r in rows}; print(mc)\""
            )
            .is_none()
        );
        // emoji 为 4 字节字符，同样不能在切片时踩空。
        assert!(check_powershell_script_smells("Get-Item 'report-📈.xlsx'").is_none());
        assert!(check_powershell_script_smells(r#"python -c "print('📈')""#).is_none());
        // 坏味道 + 中文：判定不能因为修复而丢失。
        assert!(
            check_powershell_script_smells(
                r#"powershell -Command "Get-Item '明细.xlsx'; $img.Save($dst)""#
            )
            .is_some()
        );
        let multiline_cjk = "python -c \"import csv\nprint('证券代码')\"";
        assert!(check_powershell_script_smells(multiline_cjk).is_some());
    }

    #[test]
    fn tokenization_handles_multibyte_whitespace_and_tail_token() {
        // 全角空格 U+3000（3 字节）与 NBSP U+00A0（2 字节）作分隔符：
        // 旧切词以 idx+1 推算下一词起点，起点落在字符内部直接 panic。
        assert!(check_powershell_script_smells("python\u{3000}-c \"print(1)\"").is_none());
        assert!(check_powershell_script_smells("python\u{a0}-c \"print(1)\"").is_none());
        // 末尾 token 不再被丢弃：脚本尾部的 python -c 多行含中文仍被检出，
        // 简单一行则放行。
        let tail_bad = "Write-Output done; python -c \"import csv\nprint('证券')\"";
        assert!(check_powershell_script_smells(tail_bad).is_some());
        assert!(
            check_powershell_script_smells("Write-Output done; python -c \"print('医药')\"")
                .is_none()
        );
    }

    #[test]
    fn semicolon_rewrite_preserves_cjk_statements() {
        let rewritten =
            rewrite_powershell_semicolon_chain("python build_明细.py; python inspect_明细.py");
        assert!(rewritten.contains("python build_明细.py"), "{rewritten}");
        assert!(rewritten.contains("python inspect_明细.py"), "{rewritten}");
        assert_eq!(
            rewritten.matches("if ($null -ne $LASTEXITCODE").count(),
            1,
            "{rewritten}"
        );
        // 单条含中文语句原样返回。
        let single = "Get-Item '明细.xlsx'";
        assert_eq!(rewrite_powershell_semicolon_chain(single), single);
    }

    #[cfg(windows)]
    #[test]
    fn parses_plain_powershell_commands() {
        let commands = parse_powershell_command_into_plain_commands(&[
            "powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "echo hi".to_string(),
        ])
        .expect("parse");

        assert_eq!(commands, vec![vec!["echo".to_string(), "hi".to_string()]]);
    }

    #[cfg(windows)]
    #[test]
    fn parses_multiple_plain_powershell_commands() {
        let commands = parse_powershell_command_into_plain_commands(&[
            "powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "Write-Output foo | Measure-Object".to_string(),
        ])
        .expect("parse");

        assert_eq!(
            commands,
            vec![
                vec!["Write-Output".to_string(), "foo".to_string()],
                vec!["Measure-Object".to_string()],
            ]
        );
    }
}
