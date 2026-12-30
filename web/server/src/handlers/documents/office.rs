//! 一个聊天侧栏对应一个独立的 Rust Office 宿主。关闭管道或网关退出时结束子进程。
use super::frame::Frame;
use serde_json::Value;
use std::{env, io, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

fn runtime() -> io::Result<(PathBuf, PathBuf)> {
    let root = env::current_exe()?.with_file_name("Addin").join("Office");
    #[cfg(debug_assertions)]
    let root = if root.is_dir() {
        root
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../office/dist/Addin/Office")
    };
    let os = match env::consts::OS {
        "windows" => "win",
        "macos" => "osx",
        "linux" => "linux",
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    let arch = match env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    let exe = root
        .join("host")
        .join(format!("{os}-{arch}"))
        .join(format!("WarrenQ.Office.Host{}", env::consts::EXE_SUFFIX));
    Ok((root.canonicalize()?, exe.canonicalize()?))
}

pub(super) struct Office {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    pub frame: Frame,
}

impl Office {
    pub async fn launch(parent: &str) -> io::Result<Self> {
        let (root, exe) = runtime()?;
        let mut cmd = Command::new(exe);
        cmd.arg("--stdio")
            .arg(&root)
            .arg("--xlsx-copy")
            .current_dir(&root)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // 只传递平台与临时目录信息，不继承模型密钥等业务环境变量。
        for name in [
            "SystemRoot",
            "WINDIR",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LANG",
            "LC_ALL",
        ] {
            if let Some(value) = env::var_os(name) {
                cmd.env(name, value);
            }
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = cmd.spawn()?;
        let input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let mut output =
            BufReader::new(child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?).lines();
        let line = timeout(Duration::from_secs(10), output.next_line())
            .await
            .map_err(|_| io::ErrorKind::TimedOut)??
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        let event: Value = serde_json::from_str(&line)?;
        if event["type"] != "listening" || event["version"] != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let url = event["url"].as_str().ok_or(io::ErrorKind::InvalidData)?;
        let frame = Frame::start(url, parent).await?;
        Ok(Self {
            child,
            input,
            output,
            frame,
        })
    }

    pub async fn send(&mut self, command: Value) -> io::Result<()> {
        let mut data = serde_json::to_vec(&command)?;
        data.push(b'\n');
        self.input.write_all(&data).await
    }

    pub async fn next(&mut self) -> Option<Value> {
        let line = self.output.next_line().await.ok()??;
        serde_json::from_str(&line).ok()
    }

    pub async fn shutdown(mut self) {
        let _ = self.input.shutdown().await;
        drop(self.input);
        if timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
    }
}
