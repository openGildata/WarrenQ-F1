//! 自定义模型 Provider：`GET/POST /api/model-providers`、`GET/PUT/DELETE /api/model-providers/{id}`。
//!
//! 对标源 `ui/.../personal-center/model-config.ts`（6家预设 + 自定义表单）：
//! - 落盘 `web-model-providers.json`（`CODEX_WEB_MODEL_PROVIDERS_FILE`，默认 `web-model-providers.json`），
//!   形状 `{providers:{id:entry}}`，原子 tmp+rename；
//! - 校验：id slug 小写（空按 name 自动 slug）、name/baseUrl/model 必填、baseUrl http(s)、
//!   apiKey 全放开（所有 provider 均不校验格式/类型/长度，随用户输入；自定义/Ollama 可留空）；
//! - 写穿 `{WQCODE_HOME}/config.toml [model_providers.<id>]`
//!   （`toml_edit` 保格式，只动目标表）：`name/base_url/wire_api="responses"/requires_openai_auth=false`，
//!   有 key 写 `experimental_bearer_token`（本地单用户网关，口径同 mcp env 明文落盘），并删 `env_key` 避冲突；
//!   无 key 则删 token 保留 env_key 不动；删空后保留 `[model_providers]` 空表；
//! - `wire_api` 卡死 `responses`（`model-provider-info` 仅支持 responses，chat 已移除），
//!   源 `openai-completions` 端点不直迁，不兼容的在前端提示走 Responses 兼容地址；
//! - 动态模型列表不迁（源 `models.dynamicStatus` 仅 gildata），自定义 provider 只做静态 `model` 手填；
//! - 信封与 mcp 一致：成功 `{ok:true,data}`，失败 `{ok:false,error}` + 对应 HTTP 状态；
//!   `data` 含 `tomlPath/requiresRestart`（改完需重启 app-server 生效，无热加载通道）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::infra::state::AppState;

/// 存储条目（secret 只存服务端，前端仅见脱敏）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StoredModelProvider {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
}

/// 文件形状 `{providers:{id:entry}}`。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ModelProvidersConfig {
    #[serde(default)]
    pub providers: HashMap<String, StoredModelProvider>,
}

/// 列表行（线形 camelCase，前端 `entities/config` 直接消费）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ModelProviderItem {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub model: String,
    pub has_api_key: bool,
    pub masked_key: String,
}

/// 新增请求体（源模型配置表单口径：id 可空则按 name slug）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateModelProvider {
    pub id: Option<String>,
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
}

/// 更新请求体（部分字段，合并后重校验）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateModelProvider {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
}

fn ok_data<T: Serialize>(status: StatusCode, data: T) -> Response {
    (
        status,
        Json(serde_json::json!({ "ok": true, "data": data })),
    )
        .into_response()
}

fn ok_error(status: StatusCode, message: String) -> Response {
    (
        status,
        Json(serde_json::json!({ "ok": false, "error": message })),
    )
        .into_response()
}

fn unauthorized() -> Response {
    ok_error(StatusCode::UNAUTHORIZED, "unauthorized".to_string())
}

fn is_valid_id(id: &str) -> bool {
    let t = id.trim();
    if t.is_empty() || t.len() > 64 {
        return false;
    }
    let mut chars = t.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => {}
        _ => return false,
    }
    for c in chars {
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
            return false;
        }
    }
    true
}

/// Reserved upstream provider IDs (`codex-rs/config/src/config_toml.rs:67`).
/// Writing them into `[model_providers.*]` invalidates the whole `config.toml`
/// and forces app-server back to defaults.
const RESERVED_MODEL_PROVIDER_IDS: [&str; 5] = [
    "openai",
    "ollama",
    "lmstudio",
    "amazon-bedrock",
    "amazon-bedrock-runtime",
];

fn is_reserved_provider_id(id: &str) -> bool {
    let normalized = id.trim().to_lowercase();
    RESERVED_MODEL_PROVIDER_IDS.contains(&normalized.as_str())
}

/// Resolve a usable id: reserved `openai` -> `openai-custom`, collision -> `-2`/`-3`...
/// Caller must have already validated `base` with `is_valid_id`.
fn resolve_available_provider_id(
    base: &str,
    existing: &HashMap<String, StoredModelProvider>,
) -> String {
    if !is_reserved_provider_id(base) && !existing.contains_key(base) {
        return base.to_string();
    }
    let suffix_base = if is_reserved_provider_id(base) {
        format!("{base}-custom")
    } else {
        base.to_string()
    };
    if !existing.contains_key(&suffix_base) && suffix_base.len() <= 64 {
        return suffix_base;
    }
    let mut counter: u32 = 2;
    loop {
        let mut candidate = format!("{suffix_base}-{counter}");
        if candidate.len() > 64 {
            let excess = candidate.len() - 64;
            let head_len = suffix_base.len().saturating_sub(excess);
            let cut = head_len.max(1).min(suffix_base.len());
            candidate = format!("{}-{counter}", &suffix_base[..cut]);
        }
        if !existing.contains_key(&candidate) && is_valid_id(&candidate) {
            return candidate;
        }
        counter += 1;
        if counter > 999 {
            let fallback = format!("{suffix_base}-x{counter}");
            let cut = fallback.len().min(64);
            return fallback[..cut].to_string();
        }
    }
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if c == '-' || c == '_' || c == ' ' {
            out.push('-');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let t = out.trim_matches('-').to_string();
    if t.is_empty() {
        "custom".to_string()
    } else {
        t
    }
}

fn mask_key(key: &str) -> String {
    let t = key.trim();
    if t.is_empty() {
        return String::new();
    }
    if t.len() <= 4 {
        return "****".to_string();
    }
    let tail = &t[t.len() - 4..];
    format!("****{tail}")
}

fn normalize_base_url(raw: &str) -> Option<String> {
    let t = raw.trim().trim_end_matches('/').to_string();
    if t.is_empty() {
        return None;
    }
    if t.starts_with("http://") || t.starts_with("https://") {
        Some(t)
    } else {
        None
    }
}

fn providers_file(state: &AppState) -> PathBuf {
    state.model_providers_file.clone()
}

fn codex_home_of(state: &AppState) -> PathBuf {
    state.codex_home.clone()
}

/// 读 provider 存储（标题直连解析自定义 provider 时复用同一真相源）。
pub(crate) fn load_config(path: &Path) -> ModelProvidersConfig {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice::<ModelProvidersConfig>(&b).unwrap_or_default(),
        Err(_) => ModelProvidersConfig::default(),
    }
}

fn save_config(path: &Path, cfg: &ModelProvidersConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            match std::fs::create_dir_all(parent) {
                Ok(()) => {}
                Err(e) => return Err(format!("create dir failed: {e}")),
            }
        }
    }
    let bytes = match serde_json::to_vec_pretty(cfg) {
        Ok(b) => b,
        Err(e) => return Err(format!("encode failed: {e}")),
    };
    let tmp = path.with_extension("tmp");
    match std::fs::write(&tmp, &bytes) {
        Ok(()) => {}
        Err(e) => return Err(format!("write tmp failed: {e}")),
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("rename failed: {e}"))
        }
    }
}

fn to_item(id: &str, e: &StoredModelProvider) -> ModelProviderItem {
    ModelProviderItem {
        id: id.to_string(),
        name: e.name.clone(),
        base_url: e.base_url.clone(),
        model: e.model.clone(),
        has_api_key: !e.api_key.trim().is_empty(),
        masked_key: mask_key(&e.api_key),
    }
}

fn upstream_toml_path(codex_home: &Path) -> PathBuf {
    codex_home.join("config.toml")
}

/// 写穿单条到 `{codex_home}/config.toml [model_providers.<id>]`（合并 + 原子 + `.bak`）。
fn sync_to_upstream(
    codex_home: &Path,
    id: &str,
    e: &StoredModelProvider,
) -> Result<String, String> {
    let id = id.trim();
    if !is_valid_id(id) {
        return Err("invalid provider id".to_string());
    }
    if is_reserved_provider_id(id) {
        return Err(format!(
            "provider id `{id}` is reserved by upstream (use `{id}-custom` instead)"
        ));
    }
    if e.name.trim().is_empty() {
        return Err("name is required".to_string());
    }
    if normalize_base_url(&e.base_url).is_none() {
        return Err("baseUrl must start with http:// or https://".to_string());
    }
    if e.model.trim().is_empty() {
        return Err("model is required".to_string());
    }
    if codex_home.as_os_str().is_empty() {
        return Err("codex home is empty".to_string());
    }
    match std::fs::metadata(codex_home) {
        Ok(m) => {
            if !m.is_dir() {
                return Err(format!(
                    "codex home is not a directory: {}",
                    codex_home.display()
                ));
            }
        }
        Err(err) => {
            return Err(format!(
                "codex home not accessible ({}): {err}",
                codex_home.display()
            ));
        }
    }
    let toml_path = upstream_toml_path(codex_home);
    let raw = match std::fs::read_to_string(&toml_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(err) => {
            return Err(format!(
                "read upstream config failed ({}): {err}",
                toml_path.display()
            ));
        }
    };
    let mut doc = if raw.trim().is_empty() {
        toml_edit::DocumentMut::new()
    } else {
        raw.parse::<toml_edit::DocumentMut>()
            .map_err(|err| format!("parse upstream config failed: {err}"))?
    };
    {
        let is_table = doc
            .get("model_providers")
            .map(|it| it.is_table())
            .unwrap_or(false);
        let is_none = doc.get("model_providers").is_none();
        if is_none {
            doc["model_providers"] = toml_edit::Item::Table(toml_edit::Table::new());
        } else if !is_table {
            return Err("[model_providers] is not a table".to_string());
        }
    }
    let item = &mut doc["model_providers"][id];
    if item.is_none() {
        *item = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let Some(tbl) = item.as_table_mut() else {
        return Err(format!("upstream provider {id} is not a table"));
    };
    tbl["name"] = toml_edit::value(e.name.trim().to_string());
    if let Some(url) = normalize_base_url(&e.base_url) {
        tbl["base_url"] = toml_edit::value(url);
    }
    tbl["wire_api"] = toml_edit::value("responses".to_string());
    tbl["requires_openai_auth"] = toml_edit::value(false);
    let key = e.api_key.trim().to_string();
    if key.is_empty() {
        tbl.remove("experimental_bearer_token");
    } else {
        // 本地单用户网关：明文写 token 供 app-server 直接读取（口径同 mcp env 明文落盘）。
        // `env_key` 与 token 不可共存（validate 拒绝），有 token 即删 env_key。
        tbl.remove("env_key");
        tbl.remove("auth");
        tbl["experimental_bearer_token"] = toml_edit::value(key);
    }
    let text = doc.to_string();
    if let Ok(old) = std::fs::read(&toml_path) {
        let bak = toml_path.with_extension("toml.bak");
        let _ = std::fs::write(&bak, old);
    }
    if let Some(parent) = toml_path.parent() {
        if let Err(err) = std::fs::create_dir_all(parent) {
            return Err(format!("create upstream dir failed: {err}"));
        }
    }
    let tmp = toml_path.with_extension("toml.tmp");
    if let Err(err) = std::fs::write(&tmp, text.as_bytes()) {
        return Err(format!("write upstream tmp failed: {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp, &toml_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename upstream config failed: {err}"));
    }
    Ok(toml_path.display().to_string())
}

fn delete_from_upstream(codex_home: &Path, id: &str) -> Result<String, String> {
    let id = id.trim();
    if !is_valid_id(id) {
        return Err("invalid provider id".to_string());
    }
    let toml_path = upstream_toml_path(codex_home);
    let raw = match std::fs::read_to_string(&toml_path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(toml_path.display().to_string());
        }
        Err(err) => {
            return Err(format!(
                "read upstream config failed ({}): {err}",
                toml_path.display()
            ));
        }
    };
    if raw.trim().is_empty() {
        return Ok(toml_path.display().to_string());
    }
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|err| format!("parse upstream config failed: {err}"))?;
    if let Some(tbl) = doc
        .get_mut("model_providers")
        .and_then(|it| it.as_table_mut())
    {
        tbl.remove(id);
    }
    let text = doc.to_string();
    if let Ok(old) = std::fs::read(&toml_path) {
        let bak = toml_path.with_extension("toml.bak");
        let _ = std::fs::write(&bak, old);
    }
    let tmp = toml_path.with_extension("toml.tmp");
    if let Err(err) = std::fs::write(&tmp, text.as_bytes()) {
        return Err(format!("write upstream tmp failed: {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp, &toml_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename upstream config failed: {err}"));
    }
    Ok(toml_path.display().to_string())
}

/// `GET /api/model-providers`：列表 + configPath（脱敏，不返明文 key）。
pub async fn list_model_providers(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let path = providers_file(&s);
    let cfg = load_config(&path);
    let mut providers: Vec<ModelProviderItem> =
        cfg.providers.iter().map(|(id, e)| to_item(id, e)).collect();
    providers.sort_by(|a, b| a.id.cmp(&b.id));
    ok_data(
        StatusCode::OK,
        serde_json::json!({ "providers": providers, "configPath": path.display().to_string() }),
    )
}

/// `GET /api/model-providers/{id}`：单个详情（脱敏）。
pub async fn get_model_provider(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let id = id.trim().to_string();
    let cfg = load_config(&providers_file(&s));
    match cfg.providers.get(&id) {
        Some(e) => ok_data(
            StatusCode::OK,
            serde_json::to_value(to_item(&id, e)).unwrap_or(serde_json::Value::Null),
        ),
        None => ok_error(
            StatusCode::NOT_FOUND,
            format!("Provider \"{id}\" not found"),
        ),
    }
}

/// `POST /api/model-providers`：新增（201；写穿失败回滚本地）。
pub async fn create_model_provider(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateModelProvider>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let name = body.name.unwrap_or_default().trim().to_string();
    if name.is_empty() {
        return ok_error(StatusCode::BAD_REQUEST, "name is required".to_string());
    }
    let raw_id = body.id.unwrap_or_default().trim().to_string();
    let requested_id = if raw_id.is_empty() {
        slugify(&name)
    } else {
        raw_id.to_lowercase()
    };
    if !is_valid_id(&requested_id) {
        return ok_error(
            StatusCode::BAD_REQUEST,
            "id must match ^[a-z0-9][a-z0-9-_]{0,63}$".to_string(),
        );
    }
    let base_url_raw = body.base_url.unwrap_or_default();
    let Some(base_url) = normalize_base_url(&base_url_raw) else {
        return ok_error(
            StatusCode::BAD_REQUEST,
            "baseUrl must start with http:// or https://".to_string(),
        );
    };
    let model = body.model.unwrap_or_default().trim().to_string();
    if model.is_empty() {
        return ok_error(StatusCode::BAD_REQUEST, "model is required".to_string());
    }
    if model.contains(' ') {
        return ok_error(
            StatusCode::BAD_REQUEST,
            "model must not contain spaces".to_string(),
        );
    }
    let api_key = body.api_key.unwrap_or_default().trim().to_string();
    // apiKey 全放开：所有 provider 均不校验格式/类型/长度，随用户输入；自定义/Ollama 可留空。
    let entry = StoredModelProvider {
        name,
        base_url,
        model,
        api_key,
    };
    let path = providers_file(&s);
    let old_cfg = load_config(&path);
    let id = resolve_available_provider_id(&requested_id, &old_cfg.providers);
    let renamed_from = if id == requested_id {
        None
    } else {
        Some(requested_id.clone())
    };
    if old_cfg.providers.contains_key(&id) {
        return ok_error(
            StatusCode::CONFLICT,
            format!("Provider \"{id}\" already exists"),
        );
    }
    let mut cfg = old_cfg.clone();
    cfg.providers.insert(id.clone(), entry.clone());
    if let Err(e) = save_config(&path, &cfg) {
        return ok_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    match sync_to_upstream(&codex_home_of(&s), &id, &entry) {
        Ok(toml_path) => ok_data(
            StatusCode::CREATED,
            serde_json::json!({ "id": id, "synced": true, "tomlPath": toml_path, "requiresRestart": true, "renamed": renamed_from.is_some(), "renamedFrom": renamed_from }),
        ),
        Err(e) => {
            let _ = save_config(&path, &old_cfg);
            ok_error(
                StatusCode::BAD_GATEWAY,
                format!("write upstream config failed: {e}"),
            )
        }
    }
}

/// `PUT /api/model-providers/{id}`：更新（合并后重校验；写穿失败回滚）。
pub async fn update_model_provider(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<UpdateModelProvider>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let id = id.trim().to_string();
    if !is_valid_id(&id) {
        return ok_error(StatusCode::BAD_REQUEST, "invalid provider id".to_string());
    }
    if is_reserved_provider_id(&id) {
        return ok_error(
            StatusCode::BAD_REQUEST,
            format!(
                "provider id `{id}` is reserved by upstream; delete it and recreate (auto-renamed to `{id}-custom`)"
            ),
        );
    }
    let path = providers_file(&s);
    let old_cfg = load_config(&path);
    let Some(old) = old_cfg.providers.get(&id).cloned() else {
        return ok_error(
            StatusCode::NOT_FOUND,
            format!("Provider \"{id}\" not found"),
        );
    };
    let mut next = old.clone();
    if let Some(v) = body.name {
        next.name = v.trim().to_string();
    }
    if let Some(v) = body.base_url {
        let Some(u) = normalize_base_url(&v) else {
            return ok_error(
                StatusCode::BAD_REQUEST,
                "baseUrl must start with http:// or https://".to_string(),
            );
        };
        next.base_url = u;
    }
    if let Some(v) = body.model {
        next.model = v.trim().to_string();
    }
    if let Some(v) = body.api_key {
        next.api_key = v.trim().to_string();
    }
    if next.name.trim().is_empty() {
        return ok_error(StatusCode::BAD_REQUEST, "name is required".to_string());
    }
    if next.model.trim().is_empty() {
        return ok_error(StatusCode::BAD_REQUEST, "model is required".to_string());
    }
    if next.model.contains(' ') {
        return ok_error(
            StatusCode::BAD_REQUEST,
            "model must not contain spaces".to_string(),
        );
    }
    // apiKey 全放开：不校验格式/类型/长度，随用户输入。
    let mut cfg = old_cfg.clone();
    cfg.providers.insert(id.clone(), next.clone());
    if let Err(e) = save_config(&path, &cfg) {
        return ok_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    match sync_to_upstream(&codex_home_of(&s), &id, &next) {
        Ok(toml_path) => ok_data(
            StatusCode::OK,
            serde_json::json!({ "id": id, "synced": true, "tomlPath": toml_path, "requiresRestart": true }),
        ),
        Err(e) => {
            let _ = save_config(&path, &old_cfg);
            ok_error(
                StatusCode::BAD_GATEWAY,
                format!("write upstream config failed: {e}"),
            )
        }
    }
}

/// `DELETE /api/model-providers/{id}`：删除（含上游 toml 同删）。
pub async fn delete_model_provider(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let id = id.trim().to_string();
    if !is_valid_id(&id) {
        return ok_error(StatusCode::BAD_REQUEST, "invalid provider id".to_string());
    }
    let path = providers_file(&s);
    let old_cfg = load_config(&path);
    if !old_cfg.providers.contains_key(&id) {
        return ok_error(
            StatusCode::NOT_FOUND,
            format!("Provider \"{id}\" not found"),
        );
    }
    let mut cfg = old_cfg.clone();
    cfg.providers.remove(&id);
    if let Err(e) = save_config(&path, &cfg) {
        return ok_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    match delete_from_upstream(&codex_home_of(&s), &id) {
        Ok(toml_path) => ok_data(
            StatusCode::OK,
            serde_json::json!({ "success": true, "synced": true, "tomlPath": toml_path, "requiresRestart": true }),
        ),
        Err(e) => {
            let _ = save_config(&path, &old_cfg);
            ok_error(
                StatusCode::BAD_GATEWAY,
                format!("delete upstream config failed: {e}"),
            )
        }
    }
}
