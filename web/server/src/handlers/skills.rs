//! 技能安装/本地状态/卸载：默认落到全局 `$WQCODE_HOME/skills`（跨工作区生效）。
//!
//! 对标源项目 `skills-market-install.ts` + `skills-status.ts`：
//! - `POST /api/skills/install`：原始 zip body，安全解压 → 校验 `SKILL.md`
//!   frontmatter（`name` + `description`）→ 原子替换到
//!   `$WQCODE_HOME/skills/<dir>`（默认 `global`；显式 `root=agents/wqcode` 才落
//!   `<cwd>/.agents/skills/<dir>` 或 `.wqcode/skills`）→ 写
//!   `.market/origin.json` v2。`source=market/upload` 都走同一全局默认。
//! - `GET /api/skills/local?cwd=`：扫描全局 + 工作区 `.agents/skills` + `.wqcode/skills`
//!   的本地技能（工作区同名优先），返回 origin/版本，供前端对比市场 `myList` 最新版。
//! - `POST /api/skills/uninstall`：只允许删除技能根目录下的直接子目录，
//!   防路径穿越/符号链接逃逸。
//! - `POST /api/skills/openFolder`：在系统文件管理器中打开技能安装目录
//!   （与卸载同口径的目录名校验/符号链接拒绝，防任意目录打开）。
//!
//! 全局根（`global`）与 `cwd` 无关：落盘目录只由 `$WQCODE_HOME` 决定，因此
//! 四个接口的 `cwd` 均可缺省（技能广场不再依赖"先选工具区"）；显式给了且能对上
//! 已登记工作区就透传，对不上也不报错。`root=agents/wqcode` 仍必须传已登记的
//! 工作区 `cwd`（`store` 小表做鉴权），否则 400/403。
//! 安装包上限 50MB、解压上限 100MB/2000 文件；zip-slip 由
//! `ZipFile::enclosed_name` + 路径组件校验双重兜底。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zip::ZipArchive;

use crate::infra::state::AppState;
use crate::store::WorkspaceStore;

/// 原始 zip 请求体上限（与源上传限制一致）。
pub const MAX_SKILL_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
/// 解压后总大小上限。
const MAX_SKILL_UNCOMPRESSED_BYTES: u64 = 100 * 1024 * 1024;
/// 解压后文件数上限。
const MAX_SKILL_FILES: usize = 2000;
/// SKILL.md 读取上限（Codex 侧同口径）。
const MAX_SKILL_MD_BYTES: u64 = 256 * 1024;

const AGENTS_DIR: &str = ".agents";
const SKILLS_DIR: &str = "skills";
const SKILL_MD: &str = "SKILL.md";

/// 安装目标根：全局 `$WQCODE_HOME/skills`（默认，缺省 `~/.wqcode/skills`，跨工作区生效）
/// 或工作区 `.agents/skills` / `$WQCODE_DOT_DIR/skills`（显式隔离安装）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkillRoot {
    Agents,
    Wqcode,
    Global,
}

impl SkillRoot {
    fn parse(raw: Option<&str>) -> Result<Self, SkillError> {
        let want = crate::infra::config::project_dot_dir_id();
        let normalized = raw.unwrap_or("global").trim().to_ascii_lowercase();
        if normalized.is_empty() || normalized == "global" {
            return Ok(Self::Global);
        }
        if normalized == "agents" {
            return Ok(Self::Agents);
        }
        if normalized == want.to_ascii_lowercase() {
            return Ok(Self::Wqcode);
        }
        Err(SkillError::BadRequest(format!(
            "invalid skill root `{normalized}` (expected global/agents/{want})"
        )))
    }

    fn dir_name(self) -> String {
        match self {
            Self::Agents => AGENTS_DIR.to_string(),
            Self::Wqcode => crate::infra::config::project_dot_dir(),
            Self::Global => String::new(),
        }
    }

    fn id(self) -> String {
        match self {
            Self::Agents => "agents".to_string(),
            Self::Wqcode => crate::infra::config::project_dot_dir_id(),
            Self::Global => "global".to_string(),
        }
    }

    fn skills_dir(self, cwd: &Path, codex_home: &Path) -> PathBuf {
        match self {
            Self::Global => codex_home.join(SKILLS_DIR),
            Self::Agents | Self::Wqcode => cwd.join(self.dir_name()).join(SKILLS_DIR),
        }
    }

    fn root_dir(self, cwd: &Path, codex_home: &Path) -> PathBuf {
        match self {
            // 全局 skills_dir = $WQCODE_HOME/skills，父目录即 $WQCODE_HOME（放临时/备份目录）。
            Self::Global => codex_home.to_path_buf(),
            Self::Agents | Self::Wqcode => cwd.join(self.dir_name()),
        }
    }
}

/// 安装来源：市场（聚源官方）或上传（我创建的）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkillSource {
    Market,
    Upload,
}

impl SkillSource {
    fn parse(raw: Option<&str>) -> Result<Self, SkillError> {
        match raw.unwrap_or("market").trim().to_ascii_lowercase().as_str() {
            "" | "market" => Ok(Self::Market),
            "upload" => Ok(Self::Upload),
            other => Err(SkillError::BadRequest(format!(
                "invalid skill source `{other}` (expected market/upload)"
            ))),
        }
    }

    fn source_str(self) -> &'static str {
        match self {
            Self::Market => "market",
            Self::Upload => "upload",
        }
    }

    fn origin_type(self) -> &'static str {
        match self {
            Self::Market => "gildata-official",
            Self::Upload => "user-created",
        }
    }
}

/// 安装参数（query string；camelCase 与前端一致）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallSkillParams {
    /// `global` 根可缺省；`agents`/`wqcode` 根必填且必须是已登记工作区。
    pub cwd: Option<String>,
    pub slug: Option<String>,
    pub version: Option<String>,
    pub dir_name: Option<String>,
    pub display_name: Option<String>,
    pub source: Option<String>,
    pub root: Option<String>,
    #[serde(default)]
    pub force: bool,
}

/// 本地技能查询参数。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalSkillsParams {
    /// 不传 `root` 时（合并全局+工作区扫描）必填；`root=global` 时可缺省。
    pub cwd: Option<String>,
    pub root: Option<String>,
}

/// 卸载参数。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UninstallSkillParams {
    /// `global` 根可缺省；`agents`/`wqcode` 根必填。
    pub cwd: Option<String>,
    pub dir_name: String,
    pub root: Option<String>,
}

/// 打开技能安装目录参数。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSkillFolderParams {
    /// `global` 根可缺省；`agents`/`wqcode` 根必填。
    pub cwd: Option<String>,
    pub dir_name: String,
    pub root: Option<String>,
}

#[derive(Debug)]
enum SkillError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    Internal(String),
}

impl SkillError {
    fn status(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl std::fmt::Display for SkillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::Forbidden(message)
            | Self::NotFound(message)
            | Self::Conflict(message)
            | Self::Internal(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SkillError {}

fn error_response(err: SkillError) -> Response {
    (
        err.status(),
        Json(serde_json::json!({ "error": err.to_string() })),
    )
        .into_response()
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({ "error": "unauthorized" })),
    )
        .into_response()
}

/// `POST /api/skills/install`：原始 zip body。
pub async fn install_skill(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<InstallSkillParams>,
    body: Bytes,
) -> Response {
    if state.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let root = match SkillRoot::parse(params.root.as_deref()) {
        Ok(root) => root,
        Err(err) => return error_response(err),
    };
    let cwd = match resolve_skill_cwd(&state.store, params.cwd.as_deref(), Some(root)).await {
        Ok(cwd) => cwd,
        Err(err) => return error_response(err),
    };
    let source = match SkillSource::parse(params.source.as_deref()) {
        Ok(source) => source,
        Err(err) => return error_response(err),
    };
    if body.is_empty() {
        return error_response(SkillError::BadRequest("技能包内容为空".to_string()));
    }
    if body.len() > MAX_SKILL_ARCHIVE_BYTES {
        return error_response(SkillError::BadRequest(format!(
            "技能包超过 {}MB 限制",
            MAX_SKILL_ARCHIVE_BYTES / (1024 * 1024)
        )));
    }
    let opts = InstallOptions {
        slug: normalized_optional(params.slug),
        version: normalized_optional(params.version),
        dir_name: normalized_optional(params.dir_name),
        display_name: normalized_optional(params.display_name),
        source,
        force: params.force,
    };
    match install_archive(&cwd, &state.codex_home, root, &opts, &body) {
        Ok(outcome) => Json(outcome).into_response(),
        Err(err) => error_response(err),
    }
}

/// `GET /api/skills/local?cwd=...&root=...`。
pub async fn list_local_skills(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<LocalSkillsParams>,
) -> Response {
    if state.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let root = match params
        .root
        .as_deref()
        .map(|value| SkillRoot::parse(Some(value)))
        .transpose()
    {
        Ok(root) => root,
        Err(err) => return error_response(err),
    };
    let cwd = match resolve_skill_cwd(&state.store, params.cwd.as_deref(), root).await {
        Ok(cwd) => cwd,
        Err(err) => return error_response(err),
    };
    match scan_local_skills(&cwd, &state.codex_home, root) {
        Ok(items) => Json(LocalSkillsResponse { items }).into_response(),
        Err(err) => error_response(err),
    }
}

/// `POST /api/skills/uninstall`。
pub async fn uninstall_skill(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(params): Json<UninstallSkillParams>,
) -> Response {
    if state.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let root = match SkillRoot::parse(params.root.as_deref()) {
        Ok(root) => root,
        Err(err) => return error_response(err),
    };
    let cwd = match resolve_skill_cwd(&state.store, params.cwd.as_deref(), Some(root)).await {
        Ok(cwd) => cwd,
        Err(err) => return error_response(err),
    };
    // Snapshot slug keys BEFORE delete (origin.json + SKILL.md gone after).
    let pre_keys = snapshot_skill_keys(&cwd, &state.codex_home, root, &params.dir_name);
    match uninstall_skill_dir(&cwd, &state.codex_home, root, &params.dir_name) {
        Ok(()) => {
            // Cascade: dir key + pre-delete origin.slug / SKILL.md name (lowercased).
            let mut affected: Vec<String> = Vec::new();
            if let Some(experts) = state.experts.as_ref() {
                let mut keys: Vec<String> = Vec::new();
                let dir_key = params.dir_name.trim().to_ascii_lowercase();
                if !dir_key.is_empty() {
                    keys.push(dir_key);
                }
                for extra in pre_keys {
                    if !extra.is_empty() && !keys.contains(&extra) {
                        keys.push(extra);
                    }
                }
                for k in keys {
                    match experts.cascade_disable_by_skill(&k).await {
                        Ok(list) => affected.extend(list),
                        Err(e) => tracing::warn!("experts cascade disable failed for `{k}`: {e}"),
                    }
                }
                affected.sort();
                affected.dedup();
                if !affected.is_empty() {
                    tracing::warn!(
                        "skill uninstall `{}` disabled {} experts: {}",
                        params.dir_name,
                        affected.len(),
                        affected.join(",")
                    );
                }
            }
            Json(serde_json::json!({ "ok": true, "cascadeDisabled": affected })).into_response()
        }
        Err(err) => error_response(err),
    }
}

/// `POST /api/skills/openFolder`：在系统文件管理器中打开技能安装目录。
/// 与 uninstall 同口径的安全校验：cwd 必须是已登记工作区、dirName 只允许
/// 技能根下的直接子目录（防路径穿越），拒绝符号链接。
pub async fn open_skill_folder(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(params): Json<OpenSkillFolderParams>,
) -> Response {
    if state.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let root = match SkillRoot::parse(params.root.as_deref()) {
        Ok(root) => root,
        Err(err) => return error_response(err),
    };
    let cwd = match resolve_skill_cwd(&state.store, params.cwd.as_deref(), Some(root)).await {
        Ok(cwd) => cwd,
        Err(err) => return error_response(err),
    };
    match open_skill_dir(&cwd, &state.codex_home, root, &params.dir_name) {
        Ok(path) => Json(serde_json::json!({ "ok": true, "path": path })).into_response(),
        Err(err) => error_response(err),
    }
}

/// 校验目录名 → 拼技能根下直接子目录 → 存在且为目录 → 用系统文件管理器打开。
fn open_skill_dir(
    cwd: &Path,
    codex_home: &Path,
    root: SkillRoot,
    dir_name: &str,
) -> Result<String, SkillError> {
    let dir_name = sanitize_dir_name(dir_name)?;
    let target = root.skills_dir(cwd, codex_home).join(&dir_name);
    let metadata = fs::symlink_metadata(&target)
        .map_err(|_| SkillError::NotFound(format!("技能目录不存在: {}", target.display())))?;
    if metadata.file_type().is_symlink() {
        return Err(SkillError::BadRequest(
            "拒绝打开符号链接技能目录".to_string(),
        ));
    }
    if !metadata.is_dir() {
        return Err(SkillError::BadRequest(format!(
            "技能路径不是目录: {}",
            target.display()
        )));
    }
    // Windows 用 explorer，macOS 用 open，Linux 用 xdg-open；spawn 不等待退出
    // （explorer 打开成功时退出码也是 1，不能靠 status 判断成败）。
    let program = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(&target)
        .spawn()
        .map_err(|err| SkillError::Internal(format!("打开文件夹失败: {err}")))?;
    Ok(target.display().to_string())
}

struct InstallOptions {
    slug: Option<String>,
    version: Option<String>,
    dir_name: Option<String>,
    display_name: Option<String>,
    source: SkillSource,
    force: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct InstallOutcome {
    ok: bool,
    name: String,
    dir_name: String,
    root: String,
    target_dir: String,
    slug: Option<String>,
    version: Option<String>,
}

#[derive(Debug, Clone)]
struct SkillFrontmatter {
    name: String,
    description: String,
    version: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginFile {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    origin_type: Option<String>,
    #[serde(default)]
    installed_version: Option<String>,
    #[serde(default)]
    installed_at: Option<i64>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    scenario_pack_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct OriginView {
    source: Option<String>,
    origin_type: Option<String>,
    installed_version: Option<String>,
    installed_at: Option<i64>,
    slug: Option<String>,
    display_name: Option<String>,
    scenario_pack_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalSkill {
    dir_name: String,
    name: String,
    description: String,
    version: Option<String>,
    skill_path: String,
    root: String,
    origin_type: String,
    origin: Option<OriginView>,
    installed_at: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LocalSkillsResponse {
    items: Vec<LocalSkill>,
}

/// 只允许已登记工作区；返回小表里的原始绝对路径（不 canonicalize，
/// 避免 Windows `\\?\` 前缀和 Codex `skills/list` path 不一致）。
async fn resolve_workspace_cwd(store: &WorkspaceStore, raw: &str) -> Result<PathBuf, SkillError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(SkillError::BadRequest("cwd is required".to_string()));
    }
    let requested = PathBuf::from(raw);
    if !requested.is_absolute() {
        return Err(SkillError::BadRequest(
            "cwd must be an absolute path".to_string(),
        ));
    }
    for workspace in store.list().await {
        if workspace.cwd == raw || same_path(Path::new(&workspace.cwd), &requested) {
            let path = PathBuf::from(&workspace.cwd);
            if path.is_dir() {
                return Ok(path);
            }
        }
    }
    Err(SkillError::Forbidden(
        "cwd is not a registered workspace".to_string(),
    ))
}

/// 解析技能操作的目标工作区。
///
/// - `Some(SkillRoot::Global)`（安装/卸载/开目录的默认根）：全局技能目录
///   `$WQCODE_HOME/skills` 只由 `codex_home` 决定，与 `cwd` 无关，因此 `cwd` 可缺省；
///   给了且能对上已登记工作区就透传，对不上（工作区被删等）也不再 4xx——否则整个
///   技能广场会被"当前工具区"绑架。
/// - `None`（`/api/skills/local` 合并全局+工作区扫描）或工作区根
///   （`agents` / `$WQCODE_DOT_DIR`）：`cwd` 必填且必须是已登记工作区。
async fn resolve_skill_cwd(
    store: &WorkspaceStore,
    raw: Option<&str>,
    root: Option<SkillRoot>,
) -> Result<PathBuf, SkillError> {
    let raw = raw.map(str::trim).filter(|value| !value.is_empty());
    if !requires_workspace_cwd(root) {
        // 全局根不看 cwd：能对上已登记工作区就透传，否则退化为空路径。
        let resolved = match raw {
            Some(raw) => resolve_workspace_cwd(store, raw).await.ok(),
            None => None,
        };
        return Ok(resolved.unwrap_or_default());
    }
    match raw {
        Some(raw) => resolve_workspace_cwd(store, raw).await,
        None => Err(SkillError::BadRequest(
            "cwd is required for workspace-scoped skill roots".to_string(),
        )),
    }
}

/// 该根目录是否依赖工作区 `cwd`：只有全局根不依赖。
fn requires_workspace_cwd(root: Option<SkillRoot>) -> bool {
    !matches!(root, Some(SkillRoot::Global))
}

fn same_path(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    matches!(
        (fs::canonicalize(left), fs::canonicalize(right)),
        (Ok(left), Ok(right)) if left == right
    )
}

fn normalized_optional(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn install_archive(
    cwd: &Path,
    codex_home: &Path,
    root: SkillRoot,
    opts: &InstallOptions,
    body: &[u8],
) -> Result<InstallOutcome, SkillError> {
    let root_dir = root.root_dir(cwd, codex_home);
    fs::create_dir_all(&root_dir)
        .map_err(|err| SkillError::Internal(format!("创建技能根目录失败: {err}")))?;
    let temp_dir = root_dir.join(format!(".tmp-skill-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&temp_dir)
        .map_err(|err| SkillError::Internal(format!("创建临时目录失败: {err}")))?;
    let result = install_archive_inner(cwd, codex_home, root, opts, body, &root_dir, &temp_dir);
    let _ = fs::remove_dir_all(&temp_dir);
    result
}

fn install_archive_inner(
    cwd: &Path,
    codex_home: &Path,
    root: SkillRoot,
    opts: &InstallOptions,
    body: &[u8],
    root_dir: &Path,
    temp_dir: &Path,
) -> Result<InstallOutcome, SkillError> {
    extract_archive(body, temp_dir)?;
    let (skill_source_dir, frontmatter) = find_skill_root(temp_dir)?;
    let dir_name = resolve_dir_name(opts, &frontmatter, &skill_source_dir)?;
    let skills_dir = root.skills_dir(cwd, codex_home);
    fs::create_dir_all(&skills_dir)
        .map_err(|err| SkillError::Internal(format!("创建 skills 目录失败: {err}")))?;
    let target_dir = skills_dir.join(&dir_name);

    let backup_dir = if target_dir.exists() {
        if !opts.force {
            return Err(SkillError::Conflict(format!(
                "技能目录已存在: {}",
                target_dir.display()
            )));
        }
        let backup = root_dir.join(format!(".backup-skill-{}", Uuid::new_v4().simple()));
        fs::rename(&target_dir, &backup)
            .map_err(|err| SkillError::Internal(format!("备份旧技能失败: {err}")))?;
        Some(backup)
    } else {
        None
    };

    if let Err(err) = fs::rename(&skill_source_dir, &target_dir) {
        if let Some(backup) = backup_dir.as_deref() {
            let _ = fs::rename(backup, &target_dir);
        }
        return Err(SkillError::Internal(format!("安装技能目录失败: {err}")));
    }

    if let Err(err) = write_origin_json(&target_dir, opts, &frontmatter) {
        let _ = fs::remove_dir_all(&target_dir);
        if let Some(backup) = backup_dir.as_deref() {
            let _ = fs::rename(backup, &target_dir);
        }
        return Err(err);
    }

    if let Some(backup) = backup_dir {
        let _ = fs::remove_dir_all(backup);
    }

    let installed_version = installed_version(opts, &frontmatter);
    Ok(InstallOutcome {
        ok: true,
        name: frontmatter.name,
        dir_name,
        root: root.id().to_string(),
        target_dir: target_dir.to_string_lossy().to_string(),
        slug: opts.slug.clone(),
        version: installed_version,
    })
}

fn extract_archive(body: &[u8], dest: &Path) -> Result<(), SkillError> {
    let mut archive = ZipArchive::new(Cursor::new(body))
        .map_err(|err| SkillError::BadRequest(format!("技能包不是有效的 zip: {err}")))?;
    if archive.len() > MAX_SKILL_FILES {
        return Err(SkillError::BadRequest(format!(
            "技能包文件数超过 {MAX_SKILL_FILES} 限制"
        )));
    }
    let mut total_size = 0u64;
    let mut total_written = 0u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|err| SkillError::BadRequest(format!("读取技能包条目失败: {err}")))?;
        let Some(relative) = entry.enclosed_name() else {
            return Err(SkillError::BadRequest(
                "技能包包含非法路径（zip-slip）".to_string(),
            ));
        };
        if relative.as_os_str().is_empty() {
            continue;
        }
        if relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(SkillError::BadRequest(
                "技能包包含非法路径（zip-slip）".to_string(),
            ));
        }
        if relative
            .components()
            .next()
            .is_some_and(|component| component.as_os_str() == "__MACOSX")
        {
            continue;
        }
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            continue;
        }
        let size = entry.size();
        total_size = total_size.saturating_add(size);
        if total_size > MAX_SKILL_UNCOMPRESSED_BYTES {
            return Err(SkillError::BadRequest(format!(
                "技能包解压后超过 {}MB 限制",
                MAX_SKILL_UNCOMPRESSED_BYTES / (1024 * 1024)
            )));
        }
        let output = dest.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&output)
                .map_err(|err| SkillError::Internal(format!("创建解压目录失败: {err}")))?;
            continue;
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| SkillError::Internal(format!("创建解压父目录失败: {err}")))?;
        }
        let mut file = File::create(&output)
            .map_err(|err| SkillError::Internal(format!("写入解压文件失败: {err}")))?;
        let remaining = MAX_SKILL_UNCOMPRESSED_BYTES.saturating_sub(total_written);
        let mut limited = (&mut entry).take(remaining.saturating_add(1));
        let written = io::copy(&mut limited, &mut file)
            .map_err(|err| SkillError::Internal(format!("解压技能包失败: {err}")))?;
        if written > remaining {
            return Err(SkillError::BadRequest(format!(
                "技能包解压后超过 {}MB 限制",
                MAX_SKILL_UNCOMPRESSED_BYTES / (1024 * 1024)
            )));
        }
        total_written = total_written.saturating_add(written);
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&output, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn find_skill_root(temp_dir: &Path) -> Result<(PathBuf, SkillFrontmatter), SkillError> {
    if let Some(marker) = find_skill_marker(temp_dir) {
        return read_skill_root(temp_dir, &marker);
    }
    let entries = fs::read_dir(temp_dir)
        .map_err(|err| SkillError::Internal(format!("读取解压目录失败: {err}")))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(marker) = find_skill_marker(&path) {
            return read_skill_root(&path, &marker);
        }
    }
    Err(SkillError::BadRequest(
        "技能包中未找到 SKILL.md，请确认技能包格式".to_string(),
    ))
}

fn read_skill_root(root: &Path, marker: &Path) -> Result<(PathBuf, SkillFrontmatter), SkillError> {
    let contents = read_limited_to_string(marker, MAX_SKILL_MD_BYTES)?;
    let frontmatter = parse_skill_markdown(&contents)?;
    Ok((root.to_path_buf(), frontmatter))
}

/// 查找 `SKILL.md`（大小写不敏感）。非标准大小写时重命名为 Codex
/// 要求的 `SKILL.md`，否则 Linux 下 Codex 发现不到。
fn find_skill_marker(dir: &Path) -> Option<PathBuf> {
    let exact = dir.join(SKILL_MD);
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case(SKILL_MD) && path.is_file() {
            let _ = fs::rename(&path, &exact);
            return Some(if exact.is_file() { exact } else { path });
        }
    }
    None
}

fn read_limited_to_string(path: &Path, max_bytes: u64) -> Result<String, SkillError> {
    let metadata = fs::metadata(path)
        .map_err(|err| SkillError::Internal(format!("读取技能文件失败: {err}")))?;
    if metadata.len() > max_bytes {
        return Err(SkillError::BadRequest(format!(
            "{} 超过 {}KB 限制",
            SKILL_MD,
            max_bytes / 1024
        )));
    }
    let mut file =
        File::open(path).map_err(|err| SkillError::Internal(format!("打开技能文件失败: {err}")))?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)
        .map_err(|err| SkillError::Internal(format!("读取技能文件失败: {err}")))?;
    Ok(contents)
}

fn parse_skill_markdown(contents: &str) -> Result<SkillFrontmatter, SkillError> {
    let text = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let text = text.trim_start();
    let rest = text
        .strip_prefix("---")
        .ok_or_else(|| SkillError::BadRequest("SKILL.md 缺少 YAML frontmatter".to_string()))?;
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest);
    let end = rest
        .find("\n---")
        .ok_or_else(|| SkillError::BadRequest("SKILL.md frontmatter 未以 --- 结束".to_string()))?;
    let block = &rest[..end];
    let value: serde_yaml::Value = match serde_yaml::from_str(block) {
        Ok(value) => value,
        Err(original) => match repair_frontmatter_scalar_fields(block) {
            // 第三方技能常用 `description: Build for AWS: ECS` 这类未加引号的
            // 冒号文本；与 Codex `skills::parser` 同口径做一次行级修复。
            Some(repaired) => serde_yaml::from_str(&repaired).map_err(|_| {
                SkillError::BadRequest(format!("SKILL.md frontmatter YAML 无效: {original}"))
            })?,
            None => {
                return Err(SkillError::BadRequest(format!(
                    "SKILL.md frontmatter YAML 无效: {original}"
                )));
            }
        },
    };
    let mapping = value
        .as_mapping()
        .ok_or_else(|| SkillError::BadRequest("SKILL.md frontmatter 必须是对象".to_string()))?;
    let name = yaml_scalar(mapping, "name")
        .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SkillError::BadRequest("SKILL.md 缺少 name".to_string()))?;
    if name.chars().count() > 64 {
        return Err(SkillError::BadRequest(
            "SKILL.md name 超过 64 字符限制".to_string(),
        ));
    }
    let description = yaml_scalar(mapping, "description")
        .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SkillError::BadRequest("SKILL.md 缺少 description".to_string()))?;
    let version = yaml_scalar(mapping, "version");
    Ok(SkillFrontmatter {
        name,
        description,
        version,
    })
}

/// 与 `codex-rs/skills/src/parser.rs::repair_frontmatter_scalar_fields` 同口径：
/// 仅修复「未加引号且值里含 `: `」/ 流式符号的标量行，避免把合法 YAML 改坏。
fn repair_frontmatter_scalar_fields(frontmatter: &str) -> Option<String> {
    let mut changed = false;
    let mut block_scalar_indent: Option<usize> = None;
    let mut repaired_lines = Vec::new();
    for line in frontmatter.lines() {
        let indent = line
            .chars()
            .take_while(|character| *character == ' ')
            .count();
        if let Some(block_indent) = block_scalar_indent {
            if line.trim().is_empty() || indent > block_indent {
                repaired_lines.push(line.to_string());
                continue;
            }
            block_scalar_indent = None;
        }

        let Some((key, value)) = line.split_once(':') else {
            repaired_lines.push(line.to_string());
            continue;
        };
        if key.trim().is_empty() || !value.chars().next().is_none_or(char::is_whitespace) {
            repaired_lines.push(line.to_string());
            continue;
        }

        let trimmed_start = value.trim_start();
        let leading_whitespace = &value[..value.len() - trimmed_start.len()];
        let mut scalar = trimmed_start;
        let mut comment = "";
        for (index, character) in trimmed_start.char_indices() {
            if character == '#'
                && (index == 0
                    || trimmed_start[..index]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_whitespace))
            {
                let comment_start = trimmed_start[..index].trim_end().len();
                scalar = &trimmed_start[..comment_start];
                comment = &trimmed_start[comment_start..];
                break;
            }
        }

        let scalar = scalar.trim_end();
        let Some(first_char) = scalar.chars().next() else {
            repaired_lines.push(line.to_string());
            continue;
        };
        if matches!(first_char, '|' | '>') {
            block_scalar_indent = Some(indent);
            repaired_lines.push(line.to_string());
            continue;
        }
        if matches!(first_char, '\'' | '"') {
            repaired_lines.push(line.to_string());
            continue;
        }
        let mut has_colon_separator = false;
        let mut chars = scalar.chars().peekable();
        while let Some(character) = chars.next() {
            if character == ':'
                && matches!(chars.peek(), Some(next_character) if next_character.is_whitespace())
            {
                has_colon_separator = true;
                break;
            }
        }
        let invalid_flow_like_scalar = matches!(first_char, '[' | '{' | '@' | '`')
            && serde_yaml::from_str::<serde_yaml::Value>(scalar).is_err();
        if !has_colon_separator && !invalid_flow_like_scalar {
            repaired_lines.push(line.to_string());
            continue;
        }

        let quoted_scalar = format!("'{}'", scalar.replace('\'', "''"));
        repaired_lines.push(format!(
            "{key}:{leading_whitespace}{quoted_scalar}{comment}"
        ));
        changed = true;
    }
    changed.then(|| repaired_lines.join("\n"))
}

fn yaml_scalar(mapping: &serde_yaml::Mapping, key: &str) -> Option<String> {
    mapping
        .get(serde_yaml::Value::String(key.to_string()))
        .and_then(|value| match value {
            serde_yaml::Value::String(value) => Some(value.clone()),
            serde_yaml::Value::Number(value) => Some(value.to_string()),
            serde_yaml::Value::Bool(value) => Some(value.to_string()),
            _ => None,
        })
}

fn resolve_dir_name(
    opts: &InstallOptions,
    frontmatter: &SkillFrontmatter,
    source_dir: &Path,
) -> Result<String, SkillError> {
    let raw = opts
        .dir_name
        .as_deref()
        .or(opts.slug.as_deref())
        .or(Some(frontmatter.name.as_str()))
        .or_else(|| source_dir.file_name().and_then(|name| name.to_str()))
        .unwrap_or("skill");
    sanitize_dir_name(raw)
}

fn sanitize_dir_name(raw: &str) -> Result<String, SkillError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return Err(SkillError::BadRequest(format!("非法技能目录名: {raw}")));
    }
    let uppercase = trimmed.to_ascii_uppercase();
    if matches!(
        uppercase.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err(SkillError::BadRequest(format!("非法技能目录名: {raw}")));
    }
    Ok(trimmed.to_string())
}

fn installed_version(opts: &InstallOptions, frontmatter: &SkillFrontmatter) -> Option<String> {
    opts.version
        .clone()
        .or_else(|| frontmatter.version.clone())
        .or_else(|| match opts.source {
            SkillSource::Upload => Some("1.0.0".to_string()),
            SkillSource::Market => None,
        })
}

fn write_origin_json(
    skill_dir: &Path,
    opts: &InstallOptions,
    frontmatter: &SkillFrontmatter,
) -> Result<(), SkillError> {
    let market_dir = skill_dir.join(".market");
    fs::create_dir_all(&market_dir)
        .map_err(|err| SkillError::Internal(format!("创建 .market 目录失败: {err}")))?;
    let installed_at = now_millis();
    let origin = OriginFile {
        version: Some(2),
        source: Some(opts.source.source_str().to_string()),
        origin_type: Some(opts.source.origin_type().to_string()),
        installed_version: installed_version(opts, frontmatter),
        installed_at: Some(installed_at),
        slug: opts.slug.clone(),
        display_name: Some(
            opts.display_name
                .clone()
                .unwrap_or_else(|| frontmatter.name.clone()),
        ),
        scenario_pack_id: None,
    };
    let bytes = serde_json::to_vec_pretty(&origin)
        .map_err(|err| SkillError::Internal(format!("序列化 origin.json 失败: {err}")))?;
    fs::write(market_dir.join("origin.json"), bytes)
        .map_err(|err| SkillError::Internal(format!("写入 origin.json 失败: {err}")))?;
    Ok(())
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn scan_local_skills(
    cwd: &Path,
    codex_home: &Path,
    root_filter: Option<SkillRoot>,
) -> Result<Vec<LocalSkill>, SkillError> {
    let mut items = Vec::new();
    let mut seen_names = HashSet::new();
    // 工作区优先、全局兜底：同名以工作区为准。
    let roots = [SkillRoot::Agents, SkillRoot::Wqcode, SkillRoot::Global];
    for &root in root_filter
        .as_ref()
        .map_or(roots.as_slice(), std::slice::from_ref)
    {
        let skills_dir = root.skills_dir(cwd, codex_home);
        let Ok(entries) = fs::read_dir(&skills_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if file_name.starts_with('.') {
                continue;
            }
            let Some(marker) = find_existing_skill_marker(&path) else {
                continue;
            };
            let Ok(contents) = read_limited_to_string(&marker, MAX_SKILL_MD_BYTES) else {
                continue;
            };
            let Ok(frontmatter) = parse_skill_markdown(&contents) else {
                continue;
            };
            if !seen_names.insert(frontmatter.name.clone()) {
                continue;
            }
            let origin = read_origin_json(&path);
            let origin_type = origin
                .as_ref()
                .and_then(|origin| origin.origin_type.clone())
                .unwrap_or_else(|| {
                    if origin
                        .as_ref()
                        .and_then(|origin| origin.source.as_deref())
                        .is_some_and(|source| source == "market" || source == "pack_install")
                    {
                        "gildata-official".to_string()
                    } else {
                        "user-created".to_string()
                    }
                });
            let installed_at = origin.as_ref().and_then(|origin| origin.installed_at);
            let version = origin
                .as_ref()
                .and_then(|origin| origin.installed_version.clone())
                .filter(|value| !value.is_empty() && value != "unknown")
                .or_else(|| frontmatter.version.clone());
            items.push(LocalSkill {
                dir_name: file_name.to_string(),
                name: frontmatter.name,
                description: frontmatter.description,
                version,
                skill_path: marker.to_string_lossy().to_string(),
                root: root.id().to_string(),
                origin_type,
                origin: origin.as_ref().map(|origin| OriginView {
                    source: origin.source.clone(),
                    origin_type: origin.origin_type.clone(),
                    installed_version: origin.installed_version.clone(),
                    installed_at: origin.installed_at,
                    slug: origin.slug.clone(),
                    display_name: origin.display_name.clone(),
                    scenario_pack_id: origin.scenario_pack_id.clone(),
                }),
                installed_at,
            });
        }
    }
    items.sort_by(|left, right| {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.dir_name.cmp(&right.dir_name))
    });
    Ok(items)
}

fn find_existing_skill_marker(dir: &Path) -> Option<PathBuf> {
    let exact = dir.join(SKILL_MD);
    if exact.is_file() {
        return Some(exact);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.eq_ignore_ascii_case(SKILL_MD) && path.is_file() {
            return Some(path);
        }
    }
    None
}

fn read_origin_json(skill_dir: &Path) -> Option<OriginFile> {
    let path = skill_dir.join(".market").join("origin.json");
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Snapshot skill keys before delete: dir + origin.slug + SKILL.md name (lowercased).
/// Best-effort: missing dir/file returns only dir key (never errors).
fn snapshot_skill_keys(
    cwd: &Path,
    codex_home: &Path,
    root: SkillRoot,
    raw_dir: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let trimmed = raw_dir.trim();
    if trimmed.is_empty() || trimmed.contains('/') || trimmed.contains('\\') {
        return out;
    }
    let skill_dir = root.skills_dir(cwd, codex_home).join(trimmed);
    if let Some(origin) = read_origin_json(&skill_dir) {
        if let Some(slug) = origin.slug {
            let key = slug.trim().to_ascii_lowercase();
            if !key.is_empty() && !out.contains(&key) {
                out.push(key);
            }
        }
    }
    let marker = skill_dir.join(SKILL_MD);
    if let Ok(contents) = read_limited_to_string(&marker, MAX_SKILL_MD_BYTES) {
        if let Ok(frontmatter) = parse_skill_markdown(&contents) {
            let key = frontmatter.name.trim().to_ascii_lowercase();
            if !key.is_empty() && !out.contains(&key) {
                out.push(key);
            }
        }
    }
    out
}

fn uninstall_skill_dir(
    cwd: &Path,
    codex_home: &Path,
    root: SkillRoot,
    dir_name: &str,
) -> Result<(), SkillError> {
    let dir_name = sanitize_dir_name(dir_name)?;
    let target = root.skills_dir(cwd, codex_home).join(&dir_name);
    let metadata = fs::symlink_metadata(&target)
        .map_err(|_| SkillError::NotFound(format!("技能目录不存在: {}", target.display())))?;
    if metadata.file_type().is_symlink() {
        return Err(SkillError::BadRequest(
            "拒绝删除符号链接技能目录".to_string(),
        ));
    }
    if !metadata.is_dir() {
        return Err(SkillError::BadRequest(format!(
            "技能路径不是目录: {}",
            target.display()
        )));
    }
    fs::remove_dir_all(&target)
        .map_err(|err| SkillError::Internal(format!("删除技能目录失败: {err}")))
}

#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;
