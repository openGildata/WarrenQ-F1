//! 对话分享截图：`GET /api/share/capability`、`POST /api/share/jobs`、
//! `GET /api/share/jobs/{id}`、`GET /api/share/jobs/{id}/image`。
//!
//! 对标源 `src/gateway/control-ui-share.ts`（内存 Job + TTL 5min + 轮询），
//! 渲染改 Rust 服务端直出 HTML + 系统 Edge headless 后台截图：
//! - 不打包浏览器内核，不下 `ms-playwright`，只调本机 `msedge.exe`；
//! - 非 Windows 或找不到 Edge 直接 `501 当前系统不支持`，前端弹 toast；
//! - `clippy deny unwrap/expect`：失败一律落 `failed`，不用 `unwrap`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::infra::state::AppState;

/// Job 存活 5 分钟（对标源 `JOB_TTL_MS`）。
const JOB_TTL_MS: i64 = 5 * 60 * 1000;
/// 截图超时 60s（对标源 `JOB_POLL_TIMEOUT_MS`）。
const RENDER_TIMEOUT_SECS: u64 = 60;
/// 渲染视口宽（对标源 860）。
const VIEWPORT_WIDTH: u32 = 860;
/// 单张高度上限（对标源 14000px）。
const MAX_CAPTURE_HEIGHT: u32 = 14_000;
/// 最小视口高。
const MIN_CAPTURE_HEIGHT: u32 = 1200;
/// 单轮文本上限（防超大 body 拖垮网关）。
const MAX_TEXT_CHARS: usize = 20_000;
/// 最大轮次（对标源多选，首期够用）。
const MAX_ROUNDS: usize = 20;
/// 分享头尾资源（对标源 `ui/src/share-render.ts#renderShareCard`，`ui/src/ui/assets/` 原样拷贝）。
const SHARE_LOGO_PNG: &[u8] = include_bytes!("../../assets/share/logo.png");
const SHARE_QR_PNG: &[u8] = include_bytes!("../../assets/share/coder.png");
/// 头部免责声明（对标源 `ui/src/ui/views/chat-common/strings.ts#DISCLAIMER_TEXT`）。
const SHARE_DISCLAIMER_TEXT: &str =
    "以上信息由AI生成，仅做案例参考，不构成投资建议。投资有风险，入市需谨慎。";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ShareJobStatus {
    Pending,
    Rendering,
    Ready,
    Failed,
}

impl ShareJobStatus {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Rendering => "rendering",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareRoundInput {
    #[serde(default)]
    pub user_text: String,
    #[serde(default)]
    pub assistant_text: String,
    #[serde(default)]
    pub user_images: Vec<String>,
    #[serde(default)]
    pub assistant_images: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareCreateRequest {
    #[serde(default)]
    pub assistant_name: String,
    #[serde(default)]
    pub date_timestamp: i64,
    #[serde(default)]
    pub rounds: Vec<ShareRoundInput>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct StoredJob {
    pub id: String,
    pub token: String,
    pub status: ShareJobStatus,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
    pub payload: ShareCreateRequest,
    pub image: Option<Vec<u8>>,
    pub error: Option<String>,
}

/// 分享 Job 内存表（后续换 sqlite 只改这里，对标 `handlers` 规范）。
#[derive(Debug, Default)]
pub struct ShareStore {
    inner: Mutex<HashMap<String, StoredJob>>,
}

impl ShareStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    fn lock_map(&self) -> std::sync::MutexGuard<'_, HashMap<String, StoredJob>> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn insert(&self, job: StoredJob) {
        self.lock_map().insert(job.id.clone(), job);
    }

    pub fn get_cloned(&self, id: &str) -> Option<StoredJob> {
        self.lock_map().get(id).cloned()
    }

    pub fn set_rendering(&self, id: &str) {
        if let Some(job) = self.lock_map().get_mut(id) {
            job.status = ShareJobStatus::Rendering;
        }
    }

    pub fn set_ready(&self, id: &str, png: Vec<u8>) {
        if let Some(job) = self.lock_map().get_mut(id) {
            job.status = ShareJobStatus::Ready;
            job.image = Some(png);
            job.error = None;
        }
    }

    pub fn set_failed(&self, id: &str, reason: String) {
        if let Some(job) = self.lock_map().get_mut(id) {
            job.status = ShareJobStatus::Failed;
            job.error = Some(reason);
            job.image = None;
        }
    }

    pub fn cleanup_expired(&self, now_ms: i64) {
        self.lock_map().retain(|_, job| job.expires_at_ms > now_ms);
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn new_token() -> String {
    uuid::Uuid::new_v4().to_string().replace('-', "")
        + &uuid::Uuid::new_v4().to_string().replace('-', "")
}

/// 当前 OS（`windows/macos/linux` 等，与 `std::env::consts::OS` 一致）。
pub fn current_os() -> String {
    std::env::consts::OS.to_string()
}

/// 系统 Edge/Chromium 二进制探测：
///
/// - 显式覆盖 `CODEX_SHARE_EDGE_PATH` 优先；
/// - Windows：Program Files / (x86) / LocalAppData 三处 `msedge.exe`；
/// - macOS：Edge.app / Chrome.app；
/// - Linux：`microsoft-edge*` / `google-chrome*` / `chromium*`。
pub fn resolve_edge_binary() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("CODEX_SHARE_EDGE_PATH") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let candidate = PathBuf::from(trimmed);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "windows") {
        let program_files =
            std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".to_string());
        let program_files_x86 = std::env::var("ProgramFiles(x86)")
            .unwrap_or_else(|_| "C:\\Program Files (x86)".to_string());
        let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| String::new());
        for base in [program_files, program_files_x86, local_app_data] {
            if base.trim().is_empty() {
                continue;
            }
            candidates.push(
                PathBuf::from(base)
                    .join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
        }
    } else if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ));
        candidates.push(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ));
    } else {
        for raw in [
            "/usr/bin/microsoft-edge",
            "/usr/bin/microsoft-edge-stable",
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
        ] {
            candidates.push(PathBuf::from(raw));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn unsupported_reason() -> Option<String> {
    if std::env::var("CODEX_SHARE_FORCE_UNSUPPORTED")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return Some(
            "当前系统不支持：已通过 CODEX_SHARE_FORCE_UNSUPPORTED 强制关闭（联调 501 用）"
                .to_string(),
        );
    }
    if std::env::consts::OS != "windows" {
        return Some(format!(
            "当前系统不支持：对话分享截图仅支持 Windows（当前 {})",
            std::env::consts::OS
        ));
    }
    if resolve_edge_binary().is_none() {
        return Some(
            "当前系统不支持：未找到系统 Microsoft Edge（分享截图依赖本机 Edge 后台渲染）"
                .to_string(),
        );
    }
    None
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityResponse {
    supported: bool,
    os: String,
    edge_found: bool,
    edge_path: Option<String>,
    reason: Option<String>,
}

/// `GET /api/share/capability`：前端先探活，不满足直接 toast，不建 job。
pub async fn share_capability(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let os = current_os();
    let edge = resolve_edge_binary();
    let reason = unsupported_reason();
    let body = CapabilityResponse {
        supported: reason.is_none(),
        os,
        edge_found: edge.is_some(),
        edge_path: edge.map(|p| p.to_string_lossy().to_string()),
        reason,
    };
    (StatusCode::OK, Json(serde_json::json!(body))).into_response()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobCreateResponse {
    job_id: String,
    token: String,
    expires_at: i64,
}

fn validate_create_request(req: &ShareCreateRequest) -> Result<(), String> {
    if req.rounds.is_empty() {
        return Err("请选择至少一轮对话".to_string());
    }
    if req.rounds.len() > MAX_ROUNDS {
        return Err(format!("最多选择 {MAX_ROUNDS} 轮"));
    }
    for (index, round) in req.rounds.iter().enumerate() {
        if round.user_text.chars().count() > MAX_TEXT_CHARS
            || round.assistant_text.chars().count() > MAX_TEXT_CHARS
        {
            return Err(format!(
                "第 {} 轮文本过长（上限 {MAX_TEXT_CHARS} 字）",
                index + 1
            ));
        }
        if round.user_images.len() > 10 || round.assistant_images.len() > 10 {
            return Err(format!("第 {} 轮图片过多（单侧上限 10 张）", index + 1));
        }
        for src in round
            .user_images
            .iter()
            .chain(round.assistant_images.iter())
        {
            let trimmed = src.trim();
            if trimmed.is_empty() || trimmed.len() > 2000 {
                return Err(format!("第 {} 轮图片地址非法", index + 1));
            }
            let lower = trimmed.to_ascii_lowercase();
            if !(lower.starts_with("http://")
                || lower.starts_with("https://")
                || lower.starts_with("/api/")
                || lower.starts_with("data:image/"))
            {
                return Err(format!(
                    "第 {} 轮图片地址仅支持 http(s)/同源 /api/ 路径",
                    index + 1
                ));
            }
        }
        if round.user_text.trim().is_empty() && round.assistant_text.trim().is_empty() {
            return Err(format!("第 {} 轮内容为空", index + 1));
        }
    }
    Ok(())
}

/// `POST /api/share/jobs`：建 job 即丢后台渲染，前端轮询 `GET /{id}`。
pub async fn create_share_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ShareCreateRequest>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    if let Some(reason) = unsupported_reason() {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(serde_json::json!({"error": reason})),
        )
            .into_response();
    }
    if let Err(reason) = validate_create_request(&req) {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": reason})),
        )
            .into_response();
    }
    let now = now_ms();
    s.share.cleanup_expired(now);
    let job = StoredJob {
        id: new_id(),
        token: new_token(),
        status: ShareJobStatus::Pending,
        created_at_ms: now,
        expires_at_ms: now + JOB_TTL_MS,
        payload: req,
        image: None,
        error: None,
    };
    let job_id = job.id.clone();
    let token = job.token.clone();
    let expires_at = job.expires_at_ms;
    let spawn_job_id = job_id.clone();
    s.share.insert(job);
    let store = s.share.clone();
    tokio::spawn(async move {
        render_job(store, spawn_job_id).await;
    });
    (
        StatusCode::CREATED,
        Json(serde_json::json!(JobCreateResponse {
            job_id,
            token,
            expires_at,
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct ShareTokenQuery {
    pub token: Option<String>,
}

fn extract_token(headers: &HeaderMap, query: &ShareTokenQuery) -> String {
    if let Some(raw) = &query.token {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(value) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(bearer) = value.strip_prefix("Bearer ") {
            return bearer.trim().to_string();
        }
        return value.trim().to_string();
    }
    String::new()
}

fn tokens_equal(a: &str, b: &str) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobStatusResponse {
    status: &'static str,
    error: Option<String>,
}

/// `GET /api/share/jobs/{id}?token=`：轮询（500ms/60s，对标源前端）。
pub async fn get_share_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ShareTokenQuery>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let now = now_ms();
    s.share.cleanup_expired(now);
    let Some(job) = s.share.get_cloned(id.trim()) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "分享任务不存在或已过期"})),
        )
            .into_response();
    };
    let token = extract_token(&headers, &query);
    if !tokens_equal(&token, &job.token) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "token 无效"})),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(serde_json::json!(JobStatusResponse {
            status: job.status.as_str(),
            error: job.error.clone(),
        })),
    )
        .into_response()
}

/// `GET /api/share/jobs/{id}/image?token=`：`ready` 后取 PNG。
pub async fn get_share_image(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<ShareTokenQuery>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    }
    let now = now_ms();
    s.share.cleanup_expired(now);
    let Some(job) = s.share.get_cloned(id.trim()) else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({"error": "分享任务不存在或已过期"})),
        )
            .into_response();
    };
    let token = extract_token(&headers, &query);
    if !tokens_equal(&token, &job.token) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": "token 无效"})),
        )
            .into_response();
    }
    match job.status {
        ShareJobStatus::Ready => match job.image {
            Some(bytes) => {
                let mut response = bytes.into_response();
                response.headers_mut().insert(
                    header::CONTENT_TYPE,
                    header::HeaderValue::from_static("image/png"),
                );
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-cache"),
                );
                response
            }
            None => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "图片缺失，请重新生成"})),
            )
                .into_response(),
        },
        ShareJobStatus::Failed => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"error": job.error.unwrap_or_else(|| "生成失败".to_string())})),
        )
            .into_response(),
        _ => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"error": "图片生成中"})),
        )
            .into_response(),
    }
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn escape_attr(raw: &str) -> String {
    escape_html(raw)
}

fn markdown_to_html(md: &str) -> String {
    let cleaned = clean_share_text(md);
    if cleaned.is_empty() {
        return String::new();
    }
    let parser = pulldown_cmark::Parser::new_ext(&cleaned, pulldown_cmark::Options::all());
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, parser);
    html
}

/// 与前端 `stripComposerTags` 同口径：`[skill|file|expert .../]` 只留 name。
fn strip_composer_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &raw[i..];
        let is_tag =
            rest.starts_with("[skill") || rest.starts_with("[file") || rest.starts_with("[expert");
        if is_tag {
            if let Some(end) = rest.find("/]") {
                let tag = &rest[..end + 2];
                let name = extract_tag_name(tag).unwrap_or_default();
                out.push_str(&name);
                i += end + 2;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out.replace('\u{a0}', " ")
}

fn extract_tag_name(tag: &str) -> Option<String> {
    for key in ["name=\"", "path=\"", "key=\"", "id=\""] {
        let mut search = 0;
        while let Some(pos) = tag[search..].find(key) {
            let start = search + pos + key.len();
            let mut value = String::new();
            let mut escaped = false;
            let mut closed = false;
            for ch in tag[start..].chars() {
                if escaped {
                    value.push(ch);
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    closed = true;
                    break;
                } else {
                    value.push(ch);
                }
            }
            if closed && !value.trim().is_empty() {
                return Some(value.trim().to_string());
            }
            search = start;
        }
    }
    None
}

/// 与前端 `cleanShareLine` 同口径：去媒体行/NO_REPLY/溯源角标。
fn clean_share_text(raw: &str) -> String {
    let stripped = strip_composer_tags(raw);
    let mut kept: Vec<String> = Vec::new();
    for line in stripped.split('\n') {
        let t = line.trim();
        if t.is_empty() {
            kept.push(String::new());
            continue;
        }
        if t.starts_with("[media attached:") {
            continue;
        }
        if t.eq_ignore_ascii_case("NO_REPLY") {
            continue;
        }
        if t.to_ascii_lowercase().starts_with("<monitor-result") {
            continue;
        }
        if t.to_ascii_lowercase().starts_with("</monitor-result") {
            continue;
        }
        kept.push(line.to_string());
    }
    let joined = kept.join("\n");
    let mut collapsed = String::with_capacity(joined.len());
    let mut spaces = 0;
    for ch in joined.chars() {
        if ch == ' ' || ch == '\t' {
            spaces += 1;
            if spaces <= 1 {
                collapsed.push(' ');
            }
        } else {
            spaces = 0;
            collapsed.push(ch);
        }
    }
    collapsed.trim().to_string()
}

/// 用户侧与前端 `RichSegments` 同构：文本 + skill/expert/file chip，不走 markdown。
fn render_user_html(raw: &str) -> String {
    let mut out = String::new();
    let mut last = 0;
    let bytes = raw.as_bytes();
    while last < raw.len() {
        let rest = &raw[last..];
        let is_tag =
            rest.starts_with("[skill") || rest.starts_with("[file") || rest.starts_with("[expert");
        if is_tag {
            if let Some(end) = rest.find("/]") {
                let tag = &rest[..end + 2];
                let kind = if tag.starts_with("[skill") {
                    "skill"
                } else if tag.starts_with("[expert") {
                    "expert"
                } else {
                    "file"
                };
                let name = extract_tag_name(tag).unwrap_or_default();
                let safe_name = escape_html(if name.trim().is_empty() {
                    match kind {
                        "skill" => "技能",
                        "expert" => "专家",
                        _ => "文件",
                    }
                } else {
                    name.trim()
                });
                let chip_class = match kind {
                    "skill" => "ql-skill-chip",
                    "expert" => "ql-expert-chip",
                    _ => "ql-file-card",
                };
                // 先吐出标签前的纯文本
                // （此处 rest 起点即标签起点，纯文本已在上一轮处理）
                out.push_str(&format!(
                    "<span class=\"{chip_class}\"><span class=\"{chip_class}-label\">{safe_name}</span></span>"
                ));
                last += end + 2;
                let _ = bytes;
                continue;
            }
        }
        // 非标签：找下一个标签起点，整段转义 + 换行转 <br>
        let mut next_tag: Option<usize> = None;
        for pat in ["[skill", "[file", "[expert"] {
            if let Some(pos) = rest.find(pat) {
                next_tag = Some(next_tag.map_or(pos, |v: usize| v.min(pos)));
            }
        }
        let end = next_tag.map_or(rest.len(), |v| v);
        let text_part = &rest[..end];
        let cleaned = clean_share_text(text_part);
        if !cleaned.is_empty() {
            out.push_str(&escape_html(&cleaned).replace('\n', "<br>"));
        }
        last += end;
    }
    if out.trim().is_empty() {
        return String::new();
    }
    format!("<div class=\"rich-segments\">{out}</div>")
}

fn format_share_date(timestamp_ms: i64) -> String {
    if timestamp_ms <= 0 {
        return String::new();
    }
    let secs = timestamp_ms / 1000;
    let datetime = chrono::DateTime::from_timestamp(secs, 0);
    match datetime {
        Some(dt) => dt.format("%Y-%m-%d").to_string(),
        None => String::new(),
    }
}

fn estimate_capture_height(payload: &ShareCreateRequest) -> u32 {
    let mut height: u32 = 700;
    for round in &payload.rounds {
        let text_len =
            (round.user_text.chars().count() + round.assistant_text.chars().count()) as u32;
        height = height.saturating_add(220 + text_len * 2 / 3);
        let images = (round.user_images.len() + round.assistant_images.len()) as u32;
        height = height.saturating_add(images.saturating_mul(360));
    }
    height.clamp(MIN_CAPTURE_HEIGHT, MAX_CAPTURE_HEIGHT)
}

/// 从 `--dump-dom` 输出里解析实测内容高（`data-share-height="1234"` 或 `SHARE_HEIGHT:1234`）。
fn parse_measured_height(dump_stdout: &str) -> Option<u32> {
    if let Some(pos) = dump_stdout.find("data-share-height=") {
        let rest = &dump_stdout[pos + "data-share-height=".len()..];
        let digits: String = rest
            .chars()
            .skip_while(|ch| !(ch.is_ascii_digit()))
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if let Ok(h) = digits.parse::<u32>() {
            if h > 0 {
                return Some(h);
            }
        }
    }
    if let Some(pos) = dump_stdout.find("SHARE_HEIGHT:") {
        let rest = &dump_stdout[pos + "SHARE_HEIGHT:".len()..];
        let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if let Ok(h) = digits.parse::<u32>() {
            if h > 0 {
                return Some(h);
            }
        }
    }
    None
}

/// 剥掉继承来的 Windows 兼容性层（`__COMPAT_LAYER`）。
///
/// 安装器 / PCA 会给壳进程挂上 `DetectorsAppHealth`、`RunAsInvoker` 之类的层，
/// 之后整条子进程链（壳 → web-server → msedge）全部继承。`msedge.exe` 一旦检测到
/// 兼容层就会以 `--edge-skip-compat-layer-relaunch` 自我重启：我们传的 `--screenshot`
/// 留在被丢弃的 stub 上，stub `exit 0`、不落盘、stdout/stderr 全空 → 后端判
/// 「Edge 后台截图失败，请重试」，从日志也看不出原因（实测 DetectorsAppHealth 与
/// RunAsInvoker 都会触发；干净环境同一命令 1s 落盘）。
/// 对 headless 截图子进程来说兼容层没有任何正面价值，因此整条移除而不是只剔 `Detectors*`。
fn strip_compat_layer(cmd: &mut tokio::process::Command) {
    if std::env::var_os("__COMPAT_LAYER").is_some() {
        cmd.env_remove("__COMPAT_LAYER");
    }
}

/// 先 `--dump-dom` 实测 `#share-image-root` 内容高，失败返回 `None`（调用方回退估算）。
async fn measure_content_height(
    edge_bin: &std::path::Path,
    html_url: &str,
    profile_dir: &std::path::Path,
) -> Option<u32> {
    let mut cmd = tokio::process::Command::new(edge_bin);
    cmd.arg("--headless=new")
        .arg("--disable-gpu")
        .arg("--hide-scrollbars")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg(format!("--user-data-dir={}", profile_dir.to_string_lossy()))
        .arg(format!(
            "--window-size={VIEWPORT_WIDTH},{MAX_CAPTURE_HEIGHT}"
        ))
        .arg("--virtual-time-budget=5000")
        .arg("--dump-dom")
        .arg(html_url)
        .kill_on_drop(true);
    strip_compat_layer(&mut cmd);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output()).await;
    let output = match output {
        Ok(Ok(output)) => output,
        _ => return None,
    };
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_measured_height(&stdout)
}

/// 截图兜底：裁掉 PNG 底部纯白行（视口估高偏大时的留白）。
/// 白判定按 `RGB>=250`（容忍抗锯齿/压缩噪点），保留 48px 底垫（DSF=2 下约 24css px，
/// 与 `.share-root` 下垫对齐）；任何解码/编码失败都原样返回，永不让 job 失败。
fn trim_bottom_whitespace_png(png_bytes: &[u8]) -> Vec<u8> {
    let decoded = (|| -> Option<(u32, u32, png::ColorType, png::BitDepth, Vec<u8>)> {
        let decoder = png::Decoder::new(png_bytes);
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).ok()?;
        let width = info.width;
        let height = info.height;
        let color = info.color_type;
        let depth = info.bit_depth;
        if depth != png::BitDepth::Eight {
            return None;
        }
        let bpp = match color {
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            _ => return None,
        };
        let stride = width as usize * bpp;
        if (height as usize) == 0 || buf.len() < stride * height as usize {
            return None;
        }
        buf.truncate(stride * height as usize);
        Some((width, height, color, depth, buf))
    })();
    let Some((width, height, color, depth, buf)) = decoded else {
        return png_bytes.to_vec();
    };
    let bpp = match color {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        _ => return png_bytes.to_vec(),
    };
    let stride = width as usize * bpp;
    let is_blank_pixel = |px: &[u8]| -> bool {
        match color {
            png::ColorType::Rgb => px[0] >= 250 && px[1] >= 250 && px[2] >= 250,
            png::ColorType::Rgba => {
                if px[3] < 128 {
                    return true;
                }
                px[0] >= 250 && px[1] >= 250 && px[2] >= 250
            }
            png::ColorType::Grayscale => px[0] >= 250,
            png::ColorType::GrayscaleAlpha => {
                if px[1] < 128 {
                    return true;
                }
                px[0] >= 250
            }
            _ => false,
        }
    };
    let mut last_kept: Option<usize> = None;
    for row in 0..height as usize {
        let base = row * stride;
        let mut blank = true;
        for x in 0..width as usize {
            if !is_blank_pixel(&buf[base + x * bpp..base + x * bpp + bpp]) {
                blank = false;
                break;
            }
        }
        if !blank {
            last_kept = Some(row);
        }
    }
    let Some(last) = last_kept else {
        return png_bytes.to_vec();
    };
    const KEEP_PAD_PX: usize = 48;
    let new_height = ((last + 1 + KEEP_PAD_PX).min(height as usize).max(1)) as u32;
    if new_height >= height {
        return png_bytes.to_vec();
    }
    let cropped = buf[..stride * new_height as usize].to_vec();
    let mut out = Vec::with_capacity(cropped.len() / 2 + 1024);
    let encode = (|| -> Option<()> {
        let mut enc = png::Encoder::new(&mut out, width, new_height);
        enc.set_color(color);
        enc.set_depth(depth);
        let mut writer = enc.write_header().ok()?;
        writer.write_image_data(&cropped).ok()?;
        Some(())
    })();
    if encode.is_none() || out.is_empty() {
        return png_bytes.to_vec();
    }
    tracing::info!(
        "share trim bottom whitespace: {}x{} -> {}x{} ({} -> {} bytes)",
        width,
        height,
        width,
        new_height,
        png_bytes.len(),
        out.len()
    );
    out
}

fn render_image_tag(src: &str) -> String {
    format!(
        "<img src=\"{}\" alt=\"分享图片\" loading=\"eager\" style=\"max-width:100%;height:auto;border-radius:8px;display:block;margin:8px 0;\" />",
        escape_attr(src.trim())
    )
}

fn render_round_html(round: &ShareRoundInput) -> String {
    let user_body = if round.user_text.trim().is_empty() {
        String::new()
    } else {
        render_user_html(&round.user_text)
    };
    let assistant_body = if round.assistant_text.trim().is_empty() {
        String::new()
    } else {
        markdown_to_html(&round.assistant_text)
    };
    let mut user_images_html = String::new();
    for src in &round.user_images {
        if !src.trim().is_empty() {
            user_images_html.push_str(&render_image_tag(src));
        }
    }
    let mut assistant_images_html = String::new();
    for src in &round.assistant_images {
        if !src.trim().is_empty() {
            assistant_images_html.push_str(&render_image_tag(src));
        }
    }
    format!(
        "<div class=\"share-round-user\"><div class=\"chat-msg chat-msg--user\"><div class=\"chat-group-messages\"><div class=\"chat-bubble user-chat-text fade-in\">{user_body}{user_images_html}</div></div></div></div>\
         <div class=\"share-round-assistant\"><div class=\"chat-msg chat-msg--agent\"><div class=\"chat-group-messages\"><div class=\"chat-bubble fade-in\"><div class=\"md-content\">{assistant_body}{assistant_images_html}</div></div></div></div></div>"
    )
}

/// 服务端直出分享长图 HTML（750px 定宽，供 Edge headless 截图）。
pub fn build_share_html(payload: &ShareCreateRequest) -> String {
    let title = if payload.assistant_name.trim().is_empty() {
        "分享对话".to_string()
    } else {
        format!("{} · 分享对话", payload.assistant_name.trim())
    };
    let date_text = format_share_date(payload.date_timestamp);
    let mut rounds_html = String::new();
    for round in &payload.rounds {
        rounds_html.push_str(&render_round_html(round));
    }
    // 头尾双图内嵌 data URL（单文件 HTML，供 Edge headless 直接截图，无外链）。
    let logo_data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(SHARE_LOGO_PNG)
    );
    let qr_data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(SHARE_QR_PNG)
    );
    format!(
        r#"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=860, initial-scale=1" />
<title>{title_esc}</title>
<style>
html,body{{margin:0;padding:0;background:#fff;color:#1e1f1f;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",PingFangSC,"Microsoft YaHei",sans-serif;font-size:14px;line-height:1.7;}}
.share-shell{{padding:32px;background:#fff;box-sizing:border-box;}}
.share-root{{width:750px;margin:0 auto;background:#fff;box-sizing:border-box;padding:28px 28px 32px;border-radius:12px;}}
.share-header{{border-bottom:1px solid #e8e8e8;padding-bottom:20px;margin-bottom:24px;}}
.share-title{{font-size:20px;font-weight:700;margin-bottom:8px;}}
.share-meta{{font-size:12px;color:#8e9091;line-height:1.6;}}
.share-round-user{{margin-bottom:20px;display:flex;justify-content:flex-end;}}
.share-round-assistant{{margin-bottom:28px;}}
.chat-msg--user .chat-group-messages{{display:flex;flex-direction:column;align-items:flex-end;width:100%;}}
.chat-bubble.user-chat-text{{width:fit-content;max-width:min(100%,680px);padding:10px 14px;border:none;border-radius:8px;background:#d6ebff;font-size:14px;line-height:1.7;box-sizing:border-box;overflow-wrap:anywhere;text-align:left;}}
.chat-msg--agent .chat-group-messages{{display:flex;flex-direction:column;width:100%;}}
.chat-msg--agent .chat-bubble.fade-in{{padding:2px 0 2px 1px;border:none;background:transparent;box-shadow:none;}}
.md-content{{font-size:14px;line-height:1.7;color:#1e1f1f;overflow-wrap:anywhere;}}
.md-content p{{margin:0 0 8px;}}
.md-content h1{{font-size:18px;margin:12px 0 8px;}}
.md-content h2{{font-size:16px;margin:12px 0 8px;}}
.md-content pre{{white-space:pre-wrap;word-break:break-word;background:#f5f7fa;border:1px solid #e5e7eb;border-radius:8px;padding:12px;overflow:visible;margin:8px 0;}}
.md-content code{{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:13px;}}
.md-content table{{border-collapse:collapse;width:100%;font-size:13px;}}
.md-content th,.md-content td{{border:1px solid #d9dde3;padding:6px 10px;text-align:left;}}
.md-content img,.chat-bubble img{{max-width:100%!important;height:auto!important;border-radius:8px;display:block;margin:8px 0;}}
.rich-segments{{white-space:pre-wrap;word-break:break-word;overflow-wrap:anywhere;}}
.rich-segments .ql-skill-chip-content{{display:inline-flex;align-items:center;padding:2px 8px;border-radius:6px;background:#f1e2fa;font-size:13px;line-height:20px;}}
.rich-segments .ql-expert-chip{{display:inline-flex;align-items:center;gap:4px;padding:2px 8px;border-radius:6px;background:#f7eddb;font-size:13px;line-height:20px;}}
.rich-segments .ql-file-card-content{{display:inline-flex;align-items:center;padding:2px 8px;border-radius:6px;border:1px solid #e6e8eb;font-size:13px;line-height:20px;}}
.share-footer{{border-top:1px solid #e8e8e8;padding-top:20px;margin-top:20px;display:flex;align-items:flex-end;justify-content:space-between;gap:16px;}}
</style>
</head>
<body>
<div class="share-shell"><div class="share-root" id="share-image-root">
<div class="share-header"><div class="share-title">分享对话</div><div class="share-meta"><span>日期: {date_esc}</span><br /><div>{disclaimer}</div></div></div>
<div class="share-body">{rounds}</div>
<div class="share-footer"><img class="share-image-logo" src="{logo_url}" alt="{assistant_esc}" style="width:290px;height:60px;" /><img class="share-image-qrcode" src="{qr_url}" alt="QR code" style="width:72px;height:72px;object-fit:contain;flex:0 0 72px;" /></div>
</div></div>
<script>(function(){{function report(){{try{{var el=document.getElementById('share-image-root');if(!el)return;var h=Math.ceil(el.getBoundingClientRect().height+64);document.documentElement.setAttribute('data-share-height',String(h));document.title='SHARE_HEIGHT:'+h;}}catch(e){{}}}}if(document.readyState==='complete'){{report();}}else{{window.addEventListener('load',report);}}setTimeout(report,800);}})();</script>
</body>
</html>"#,
        title_esc = escape_html(&title),
        date_esc = escape_html(&date_text),
        disclaimer = SHARE_DISCLAIMER_TEXT,
        assistant_esc = escape_html(payload.assistant_name.trim()),
        logo_url = logo_data_url,
        qr_url = qr_data_url,
        rounds = rounds_html,
    )
}

async fn render_job(store: Arc<ShareStore>, job_id: String) {
    let Some(job) = store.get_cloned(&job_id) else {
        return;
    };
    if now_ms() >= job.expires_at_ms {
        return;
    }
    store.set_rendering(&job_id);
    let payload = job.payload.clone();
    let html = build_share_html(&payload);
    let edge = resolve_edge_binary();
    let Some(edge_bin) = edge else {
        store.set_failed(
            &job_id,
            "当前系统不支持：未找到系统 Microsoft Edge".to_string(),
        );
        return;
    };
    let temp_dir = std::env::temp_dir().join(format!("codex-share-{job_id}"));
    // 仅用于失败日志取证：壳/安装器可能给本进程挂了兼容层（子进程侧会被 strip_compat_layer 剥掉）。
    let inherited_compat_layer = std::env::var("__COMPAT_LAYER").unwrap_or_default();
    if tokio::fs::create_dir_all(&temp_dir).await.is_err() {
        store.set_failed(&job_id, "写入临时渲染文件失败".to_string());
        return;
    }
    let html_path = temp_dir.join("render.html");
    let png_path = temp_dir.join("share.png");
    let profile_dir = temp_dir.join("profile");
    if tokio::fs::write(&html_path, html.as_bytes()).await.is_err() {
        store.set_failed(&job_id, "写入临时渲染文件失败".to_string());
        return;
    }
    // `html_path` 已含文件名，直接转 `file:///`，不要再拼 `/render.html`
    // （此前多拼一次导致 Edge 打开 `.../render.html/render.html`，exit 0 但无落盘）。
    let html_url = format!("file:///{}", html_path.to_string_lossy().replace('\\', "/"));
    // 先 `--dump-dom` 实测 `#share-image-root` 内容高，再按实高截图，消底部空白；
    // 测高失败回退估算（夹 MIN/MAX），截图逻辑不变。
    let estimated = estimate_capture_height(&payload);
    let measured = measure_content_height(&edge_bin, &html_url, &profile_dir).await;
    let height = measured
        .unwrap_or(estimated)
        .clamp(MIN_CAPTURE_HEIGHT, MAX_CAPTURE_HEIGHT);
    // 独立 `--user-data-dir`：避免本机已有 Edge/WebView2 占用默认 profile 导致
    // headless 静默无输出（exit 0 但不落盘）。
    // `--force-device-scale-factor=2`：截图 2x，文字清晰（DPR=1 放大看糊）。
    let mut cmd = tokio::process::Command::new(&edge_bin);
    cmd.arg("--headless=new")
        .arg("--disable-gpu")
        .arg("--hide-scrollbars")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--force-device-scale-factor=2")
        .arg(format!("--user-data-dir={}", profile_dir.to_string_lossy()))
        .arg(format!("--window-size={VIEWPORT_WIDTH},{height}"))
        .arg(format!("--screenshot={}", png_path.to_string_lossy()))
        .arg(&html_url)
        .kill_on_drop(true);
    // 兼容层必须剥：否则 Edge 自我重启丢掉 `--screenshot`，exit 0 但无落盘（见函数注释）。
    strip_compat_layer(&mut cmd);
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let run_result = tokio::time::timeout(
        std::time::Duration::from_secs(RENDER_TIMEOUT_SECS),
        cmd.output(),
    )
    .await;
    let output = match run_result {
        Ok(Ok(output)) => output,
        Ok(Err(e)) => {
            tracing::warn!("share edge spawn failed: {e}");
            store.set_failed(&job_id, "启动 Edge 后台渲染失败".to_string());
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return;
        }
        Err(_) => {
            store.set_failed(&job_id, "分享图片生成超时，请重试".to_string());
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return;
        }
    };
    // exit 0 但无落盘也要判失败（此前 `&&` 会漏过，落到读文件报笼统错）。
    if !output.status.success() || !png_path.exists() {
        let stdout_tail = String::from_utf8_lossy(&output.stdout);
        let stderr_tail = String::from_utf8_lossy(&output.stderr);
        let stdout_tail: String = stdout_tail
            .chars()
            .rev()
            .take(1000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let stderr_tail: String = stderr_tail
            .chars()
            .rev()
            .take(2000)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let entries = match std::fs::read_dir(&temp_dir) {
            Ok(rd) => rd
                .filter_map(|e| e.ok().map(|x| x.file_name().to_string_lossy().to_string()))
                .collect::<Vec<_>>()
                .join(","),
            Err(e) => format!("<list failed: {e}>"),
        };
        tracing::warn!(
            "share edge screenshot failed: status={} html_url={} png_exists={} temp_entries=[{}] inherited_compat_layer=[{}] stdout=[{}] stderr=[{}]",
            output.status,
            html_url,
            png_path.exists(),
            entries,
            inherited_compat_layer,
            stdout_tail,
            stderr_tail,
        );
        store.set_failed(&job_id, "Edge 后台截图失败，请重试".to_string());
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return;
    }
    let bytes = match tokio::fs::read(&png_path).await {
        Ok(bytes) => bytes,
        Err(e) => {
            let entries = match std::fs::read_dir(&temp_dir) {
                Ok(rd) => rd
                    .filter_map(|entry| {
                        entry
                            .ok()
                            .map(|x| x.file_name().to_string_lossy().to_string())
                    })
                    .collect::<Vec<_>>()
                    .join(","),
                Err(list_err) => format!("<list failed: {list_err}>"),
            };
            tracing::warn!(
                "share read png failed: {e} temp_entries=[{entries}] html_url={html_url}"
            );
            store.set_failed(&job_id, "读取分享图片失败，请重试".to_string());
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return;
        }
    };
    if bytes.len() < 8 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        store.set_failed(&job_id, "Edge 输出不是有效 PNG，请重试".to_string());
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return;
    }
    // 视口估高偏大时底部留白：解码裁掉纯白行再落库（失败回退原图）。
    let bytes = trim_bottom_whitespace_png(&bytes);
    if bytes.len() > 20 * 1024 * 1024 {
        store.set_failed(&job_id, "分享图片过大，请减少轮次后重试".to_string());
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return;
    }
    store.set_ready(&job_id, bytes);
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload() -> ShareCreateRequest {
        ShareCreateRequest {
            assistant_name: "小Q".to_string(),
            date_timestamp: 1_764_000_000_000,
            rounds: vec![ShareRoundInput {
                user_text: "你好".to_string(),
                assistant_text: "你好，有什么可以帮你？".to_string(),
                user_images: vec![],
                assistant_images: vec![],
            }],
        }
    }

    #[test]
    fn build_html_contains_round_text() {
        let html = build_share_html(&sample_payload());
        assert!(html.contains("share-image-root"));
        assert!(html.contains("你好"));
    }

    #[test]
    fn validation_rejects_empty_rounds() {
        let req = ShareCreateRequest {
            assistant_name: String::new(),
            date_timestamp: 0,
            rounds: vec![],
        };
        assert!(validate_create_request(&req).is_err());
    }

    #[test]
    fn estimate_height_clamps_bounds() {
        let payload = sample_payload();
        let height = estimate_capture_height(&payload);
        assert!(height >= MIN_CAPTURE_HEIGHT);
        assert!(height <= MAX_CAPTURE_HEIGHT);
    }

    #[test]
    fn token_compare_rejects_empty() {
        assert!(!tokens_equal("", "abc"));
        assert!(tokens_equal("abc", "abc"));
        assert!(!tokens_equal("abc", "abd"));
    }

    #[test]
    fn strip_composer_tags_keeps_name_only() {
        let raw = "[expert id=\"wq-macro-analyst\" slug=\"wq-macro-analyst\" name=\"宏观分析师\" description=\"x\" meta=\"{}\"/]\n中国下半年经济发展情况";
        let cleaned = clean_share_text(raw);
        assert!(!cleaned.contains("[expert"));
        assert!(!cleaned.contains("installPath"));
        assert!(cleaned.contains("宏观分析师"));
        assert!(cleaned.contains("中国下半年经济发展情况"));
    }

    #[test]
    fn clean_share_text_drops_internal_noise() {
        let raw = "We need answer\n[media attached: a.png]\nNO_REPLY\n正常结论";
        let cleaned = clean_share_text(raw);
        assert!(!cleaned.contains("[media attached"));
        assert!(!cleaned.contains("NO_REPLY"));
        assert!(cleaned.contains("正常结论"));
    }

    #[test]
    fn render_user_html_uses_chip_not_raw_tag() {
        let raw = "[expert id=\"wq-macro-analyst\" slug=\"wq-macro-analyst\" name=\"宏观分析师\" meta=\"{}\"/]\n你好";
        let html = render_user_html(raw);
        assert!(!html.contains("[expert"));
        assert!(html.contains("ql-expert-chip"));
        assert!(html.contains("宏观分析师"));
    }

    #[test]
    fn build_html_uses_unified_bubble_classes() {
        let html = build_share_html(&sample_payload());
        assert!(html.contains("chat-msg--user"));
        assert!(html.contains("user-chat-text"));
        assert!(html.contains("md-content"));
        assert!(!html.contains("share-bubble-assistant"));
    }

    #[test]
    fn build_html_matches_source_header_footer() {
        // 对标源 `ui/src/share-render.ts#renderShareCard`：头部免责 + 尾部双图。
        let html = build_share_html(&sample_payload());
        assert!(html.contains(SHARE_DISCLAIMER_TEXT));
        assert!(html.contains("share-image-logo"));
        assert!(html.contains("share-image-qrcode"));
        assert!(html.contains("data:image/png;base64,"));
        assert!(html.contains("width:290px;height:60px;"));
        assert!(html.contains("width:72px;height:72px;"));
        assert!(!html.contains("share-footer-name"));
        assert!(!html.contains("AI 对话分享"));
    }

    #[test]
    fn build_html_embeds_measured_height_marker() {
        let html = build_share_html(&sample_payload());
        assert!(html.contains("share-image-root"));
        assert!(html.contains("data-share-height"));
    }

    #[test]
    fn parse_measured_height_prefers_data_attr() {
        let dump = r#"<html data-share-height="2345"><title>SHARE_HEIGHT:2345</title></html>"#;
        assert_eq!(parse_measured_height(dump), Some(2345));
    }

    #[test]
    fn parse_measured_height_rejects_empty() {
        assert_eq!(parse_measured_height("<html></html>"), None);
    }

    fn encode_test_png(width: u32, height: u32, rows: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        // infallible 写法：失败留空让断言失败，不用 unwrap/expect（workspace clippy deny）。
        let _ = (|| -> Option<()> {
            let mut enc = png::Encoder::new(&mut out, width, height);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().ok()?;
            writer.write_image_data(rows).ok()?;
            Some(())
        })();
        out
    }

    fn decode_test_png_size(png_bytes: &[u8]) -> (u32, u32) {
        let decoded = (|| -> Option<(u32, u32)> {
            let decoder = png::Decoder::new(png_bytes);
            let mut reader = decoder.read_info().ok()?;
            let mut buf = vec![0; reader.output_buffer_size()];
            let info = reader.next_frame(&mut buf).ok()?;
            Some((info.width, info.height))
        })();
        decoded.unwrap_or((0, 0))
    }

    #[test]
    fn trim_bottom_whitespace_crops_white_tail() {
        // 4x1000：前 200 行黑底 + 后 800 行纯白 → 裁后应为内容行 + 48px 底垫。
        let width = 4;
        let content_rows = 200;
        let total_rows = 1000;
        let mut rows = Vec::new();
        for _ in 0..content_rows {
            for _ in 0..width {
                rows.extend_from_slice(&[10, 10, 10]);
            }
        }
        for _ in content_rows..total_rows {
            for _ in 0..width {
                rows.extend_from_slice(&[255, 255, 255]);
            }
        }
        let raw = encode_test_png(width, total_rows, &rows);
        let trimmed = trim_bottom_whitespace_png(&raw);
        let (w, h) = decode_test_png_size(&trimmed);
        assert_eq!(w, width);
        assert_eq!(h, content_rows + 48);
    }

    #[test]
    fn trim_bottom_whitespace_keeps_full_when_no_tail() {
        let width = 2;
        let height = 4;
        let mut rows = Vec::new();
        for r in 0..height {
            for _ in 0..width {
                if r == height - 1 {
                    rows.extend_from_slice(&[10, 10, 10]);
                } else {
                    rows.extend_from_slice(&[255, 255, 255]);
                }
            }
        }
        let raw = encode_test_png(width, height, &rows);
        let trimmed = trim_bottom_whitespace_png(&raw);
        let (w, h) = decode_test_png_size(&trimmed);
        assert_eq!((w, h), (width, height));
    }
}
