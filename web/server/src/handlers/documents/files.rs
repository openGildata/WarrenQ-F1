//! 只接受本次会话由 report_artifacts 明确申报的本地文件。
use super::super::cron_artifacts::{
    checked_workspace_path, declared_artifact_paths, is_local_absolute, read_history,
};
use crate::infra::state::AppState;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(super) type Result<T> = std::result::Result<T, &'static str>;
const FORBIDDEN: &str = "文件不属于当前对话的工作区产物，或已被移动。";
const UNAVAILABLE: &str = "无法读取文件，请确认文件仍在工作区。";
const CONFLICT: &str = "文件已被其他程序修改，未覆盖原件。请保留修改后重新打开。";
const WRITE_ERROR: &str = "文件保存失败，请检查写入权限或文件占用情况。";
const MAX_TEXT: u64 = 4 * 1024 * 1024;
const MAX_OFFICE: u64 = 50 * 1024 * 1024;

pub(super) struct Catalog {
    workspace: String,
    thread: String,
    pub cwd: PathBuf,
    root: PathBuf,
    paths: HashSet<PathBuf>,
    copies: HashSet<PathBuf>,
}

impl Catalog {
    pub async fn new(workspace: String, thread: String, cwd: PathBuf) -> Result<Self> {
        if !is_local_absolute(&cwd) {
            return Err(FORBIDDEN);
        }
        let root = tokio::fs::canonicalize(&cwd).await.map_err(|_| FORBIDDEN)?;
        if !is_local_absolute(&root) {
            return Err(FORBIDDEN);
        }
        Ok(Self {
            workspace,
            thread,
            cwd,
            root,
            paths: HashSet::new(),
            copies: HashSet::new(),
        })
    }

    pub async fn resolve(&mut self, state: &AppState, file: &Path) -> Result<PathBuf> {
        if !state
            .store
            .list()
            .await
            .iter()
            .any(|w| w.id == self.workspace && Path::new(&w.cwd) == self.cwd)
        {
            return Err(FORBIDDEN);
        }
        if !self.paths.contains(file) && !self.copies.contains(file) {
            let data = read_history(&state.upstream_ws, &self.thread)
                .await
                .ok_or("暂时无法核对对话产物，请稍后重试。")?;
            let cwd = self.cwd.clone();
            let thread = self.thread.clone();
            self.paths = tokio::task::spawn_blocking(move || reported(&data, &thread, &cwd))
                .await
                .map_err(|_| UNAVAILABLE)??;
        }
        if !self.paths.contains(file) && !self.copies.contains(file) {
            return Err(FORBIDDEN);
        }
        let cwd = self.cwd.clone();
        let root = self.root.clone();
        let path = file.to_path_buf();
        tokio::task::spawn_blocking(move || {
            if cwd.canonicalize().map_err(|_| FORBIDDEN)? != root {
                return Err(FORBIDDEN);
            }
            checked(&cwd, &root, &path)
        })
        .await
        .map_err(|_| UNAVAILABLE)?
    }

    pub fn allow_copy(&mut self, original: &Path, copy: &Path) -> bool {
        if extension(original) != "xls"
            || copy.parent() != original.parent()
            || extension(copy) != "xlsx"
            || !copy.starts_with(&self.root)
        {
            return false;
        }
        self.copies.insert(copy.to_owned());
        true
    }
}

fn reported(data: &Value, id: &str, cwd: &Path) -> Result<HashSet<PathBuf>> {
    let thread_root = data["cwd"]
        .as_str()
        .map(Path::new)
        .filter(|p| is_local_absolute(p))
        .ok_or(FORBIDDEN)?;
    if data["id"] != id
        || !is_local_absolute(cwd)
        || thread_root.canonicalize().map_err(|_| FORBIDDEN)?
            != cwd.canonicalize().map_err(|_| FORBIDDEN)?
    {
        return Err(FORBIDDEN);
    }
    Ok(data["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|turn| turn["items"].as_array().into_iter().flatten())
        .flat_map(|item| declared_artifact_paths(item, cwd))
        .collect())
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

// 格式判定只在网关执行，预览类型和写入权限使用同一份清单。
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum FileKind {
    Office,
    Csv,
    Markdown,
    Text,
    Image,
    Pdf,
    Html,
    Unknown,
}

impl FileKind {
    pub fn of(path: &Path) -> Self {
        match extension(path).as_str() {
            "doc" | "docx" | "docm" | "dot" | "dotx" | "dotm" | "rtf" | "xls" | "xlsx" | "xlsm"
            | "xlsb" | "xlt" | "xltx" | "xltm" | "ppt" | "pptx" | "pptm" | "pot" | "potx"
            | "potm" | "pps" | "ppsx" | "ppsm" | "ods" | "odt" | "odp" => Self::Office,
            "csv" => Self::Csv,
            "txt" | "log" | "tsv" | "json" | "xml" | "yaml" | "yml" | "ini" | "cfg" | "conf"
            | "cs" | "ts" | "js" | "css" | "py" => Self::Text,
            "md" | "markdown" => Self::Markdown,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" => Self::Image,
            "pdf" => Self::Pdf,
            "html" | "htm" => Self::Html,
            _ => Self::Unknown,
        }
    }

    pub fn is_text(self) -> bool {
        matches!(self, Self::Text | Self::Markdown)
    }
}

fn checked(cwd: &Path, root: &Path, path: &Path) -> Result<PathBuf> {
    if !is_local_absolute(root) || !is_local_absolute(path) {
        return Err(FORBIDDEN);
    }
    let canonical = checked_workspace_path(cwd, root, path).ok_or(FORBIDDEN)?;
    let meta = canonical.metadata().map_err(|_| UNAVAILABLE)?;
    if !meta.is_file() || extension(path) != extension(&canonical) {
        return Err(FORBIDDEN);
    }
    if meta.len() > MAX_OFFICE {
        return Err("文件超过 50 MB，请用本地应用打开。");
    }
    Ok(canonical)
}

#[derive(Clone)]
pub(super) struct TextVersion {
    digest: [u8; 32],
    bom: bool,
    crlf: bool,
}

impl TextVersion {
    pub fn read(path: &Path) -> Result<(Self, String)> {
        let mut bytes = Vec::new();
        File::open(path)
            .and_then(|f| f.take(MAX_TEXT + 1).read_to_end(&mut bytes))
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() as u64 > MAX_TEXT {
            return Err("文本超过 4 MB，请用本地应用打开。");
        }
        let digest = Sha256::digest(&bytes).into();
        let text = String::from_utf8(bytes).map_err(|_| "仅支持 UTF-8 文本。")?;
        if text.contains('\0') {
            return Err("无法将二进制文件作为文本打开。");
        }
        let bom = text.starts_with('\u{feff}');
        let crlf = text.contains("\r\n");
        let text = text
            .strip_prefix('\u{feff}')
            .unwrap_or(&text)
            .replace("\r\n", "\n");
        Ok((Self { digest, bom, crlf }, text))
    }

    pub fn write(&mut self, cwd: &Path, path: &Path, text: String) -> Result<()> {
        if !FileKind::of(path).is_text() || text.contains('\0') {
            return Err(FORBIDDEN);
        }
        let mut data = text.replace("\r\n", "\n");
        if self.crlf {
            data = data.replace('\n', "\r\n");
        }
        if self.bom {
            data.insert(0, '\u{feff}');
        }
        if data.len() as u64 > MAX_TEXT {
            return Err("文本超过 4 MB，未保存。");
        }
        // 串行执行版本核对和原子替换，防止两个窗口同时覆盖同一份产物。
        static SAVE: Mutex<()> = Mutex::new(());
        let _guard = SAVE.lock().map_err(|_| WRITE_ERROR)?;
        let root = cwd.canonicalize().map_err(|_| FORBIDDEN)?;
        if checked(cwd, &root, path)? != path {
            return Err(FORBIDDEN);
        }
        let permissions = path.metadata().map_err(|_| WRITE_ERROR)?.permissions();
        if permissions.readonly() {
            return Err(WRITE_ERROR);
        }
        let tmp = path.with_file_name(format!(".wq-{}.tmp", uuid::Uuid::new_v4()));
        let mut file = File::create_new(&tmp).map_err(|_| WRITE_ERROR)?;
        let result = (|| {
            file.write_all(data.as_bytes())
                .and_then(|_| file.sync_all())
                .map_err(|_| WRITE_ERROR)?;
            drop(file);
            fs::set_permissions(&tmp, permissions).map_err(|_| WRITE_ERROR)?;
            if checked(cwd, &root, path)? != path || Self::read(path)?.0.digest != self.digest {
                return Err(CONFLICT);
            }
            fs::rename(&tmp, path).map_err(|_| WRITE_ERROR)?;
            self.digest = Sha256::digest(data.as_bytes()).into();
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_current_threads_reports_are_eligible() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let thread = json!({"id":"a", "cwd":cwd, "turns":[{"items":[
            {"type":"userMessage","content":[{"type":"file","path":"附件.docx"}]},
            {"type":"fileChange","changes":[{"path":"变更.docx"}]},
            {"type":"agentMessage","text":"[链接](说明.md)"},
            {"type":"functionCallOutput","name":"report_artifacts","output":
                json!({"artifacts":[{"path":"报告.docx"},{"path":"报告.docx"}]}).to_string()}
        ]}]});
        assert_eq!(
            reported(&thread, "a", cwd).unwrap(),
            HashSet::from([cwd.join("报告.docx")])
        );
        assert!(reported(&thread, "b", cwd).is_err());
        assert!(reported(&thread, "a", tempfile::tempdir().unwrap().path()).is_err());
    }

    #[test]
    fn hidden_missing_outside_and_parent_paths_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().join("work");
        fs::create_dir(&cwd).unwrap();
        let root = cwd.canonicalize().unwrap();
        fs::write(cwd.join(".private.txt"), "隐藏文件").unwrap();
        fs::write(dir.path().join("outside.md"), "其他目录").unwrap();
        for path in [
            cwd.join(".private.txt"),
            cwd.join("不存在.md"),
            cwd.join("../outside.md"),
            dir.path().join("outside.md"),
            cwd.clone(),
        ] {
            assert!(checked(&cwd, &root, &path).is_err());
        }
    }

    #[test]
    fn text_save_preserves_bom_newlines_and_detects_other_writers() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path();
        let file = cwd.join("备忘.md");
        fs::write(&file, "\u{feff}第一行\r\n").unwrap();
        let path = checked(cwd, &cwd.canonicalize().unwrap(), &file).unwrap();
        let (mut version, text) = TextVersion::read(&path).unwrap();
        let mut stale = version.clone();
        assert_eq!(text, "第一行\n");
        version.write(cwd, &path, "第二行\n".into()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "\u{feff}第二行\r\n");
        assert_eq!(stale.write(cwd, &path, "旧窗口".into()), Err(CONFLICT));
        version.write(cwd, &path, "第三行\n".into()).unwrap();
        fs::write(&path, "外部修改").unwrap();
        assert_eq!(version.write(cwd, &path, "覆盖".into()), Err(CONFLICT));
        assert_eq!(fs::read_to_string(&path).unwrap(), "外部修改");
        assert_eq!(fs::read_dir(cwd).unwrap().count(), 1);
    }

    #[test]
    fn text_mode_does_not_rewrite_binary_or_large_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("备注.txt");
        for bytes in [
            vec![0xff, 0xfe],
            vec![b'A', 0, b'B'],
            vec![b'A'; MAX_TEXT as usize + 1],
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(TextVersion::read(&path).is_err());
        }
    }

    #[test]
    fn preview_and_edit_share_one_format_list() {
        for (name, kind) in [
            ("文件.PPTX", FileKind::Office),
            ("数据.CSV", FileKind::Csv),
            ("备忘.md", FileKind::Markdown),
            ("说明.txt", FileKind::Text),
            ("图表.png", FileKind::Image),
            ("报告.PDF", FileKind::Pdf),
            ("网页.html", FileKind::Html),
            ("程序.exe", FileKind::Unknown),
        ] {
            assert_eq!(FileKind::of(Path::new(name)), kind);
        }
        assert!(!FileKind::Html.is_text());
        assert!(!FileKind::Csv.is_text());
        assert!(!FileKind::Office.is_text());
    }
}
