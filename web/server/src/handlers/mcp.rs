//! MCP 服务配置：`GET/POST /api/mcp/servers`、`GET/PUT/DELETE /api/mcp/servers/{name}` +
//! `GET /api/mcp/upstream-status`（真状态直查） + `POST /api/mcp/refresh`（真刷新）。
//!
//! 对标源 `src/gateway/server-methods/mcp-http.ts`（`~/.wqfaos/mcp.json` CRUD + bridge 通知）：
//! - 落盘 `web-mcp.json`（`CODEX_WEB_MCP_FILE`，默认 `web-mcp.json`），形状 `{mcpServers:{name:entry}}`，原子写 tmp+rename；
//! - 校验与源一致：name 必填、type 四值小写、stdio 要 command、其余要 url、409 已存在、404 不存在、合并后重校验；
//! - 完全可用：CRUD 同步写穿 `WQCODE_HOME/config.toml [mcp_servers.*]`（`toml_edit` 保格式，只动目标表）
//!   + 调上游 `config/mcpServer/reload` 热加载，不需重启即模型可用；写穿失败回滚本地并 502，reload 失败保留文件并在返回里警告；
//! - 真状态：`GET /api/mcp/servers` 合并上游 `mcpServerStatus/list`（同名回填 status/toolCount，不可达降级）；
//!   上游独有追加只读行（type 为空，标记上游自有）；
//! - 信封与源一致：成功 `{ok:true,data}`，失败 `{ok:false,error}` + 对应 HTTP 状态码，前端 `mcpApi` 原样复用。
//!   `data` 在源 `{name}/{success}` 基础上增 `synced/tomlPath/upstreamReload`（兼容老前端只读 name/success）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::{Deserialize, Serialize};

use crate::cron::mcp::CRON_MCP_NAME;
use crate::infra::config::read_seeded_json;
use crate::infra::state::AppState;

/// 存储条目（源 `McpServerEntry` 形状原样，camelCase 线形）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct McpServerEntry {
    #[serde(rename = "type", default)]
    pub server_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_restarts: Option<u32>,
}

/// 文件形状 `{mcpServers:{...}}`。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct McpServersConfig {
    #[serde(default)]
    pub mcp_servers: HashMap<String, McpServerEntry>,
}

/// 列表行（源 `MCPServer` 形状：name/type/url/command/enabled/toolCount/status）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct McpServerItem {
    pub name: String,
    #[serde(rename = "type")]
    pub server_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub enabled: bool,
    pub tool_count: usize,
    pub status: String,
}

/// 新增请求体（源 POST 口径：`{name,type,url/command,headers/args/env,enabled}`）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateMcpServer {
    pub name: Option<String>,
    #[serde(rename = "type")]
    pub server_type: Option<String>,
    pub url: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub enabled: Option<bool>,
}

/// 更新请求体（源 PUT 口径：部分字段，合并后重校验）。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMcpServer {
    #[serde(rename = "type")]
    pub server_type: Option<String>,
    pub url: Option<String>,
    pub headers: Option<HashMap<String, String>>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub enabled: Option<bool>,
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

fn is_valid_type(t: &str) -> bool {
    matches!(t, "http" | "streamable_http" | "sse" | "stdio")
}

/// 上游 runtime_status → 前端 status（`entities/mcp/types.ts::McpServerStatus`）。
/// Connected→connected；Starting→connecting；Failed/AuthenticationRequired/Cancelled→error；
/// Disabled→disabled；NotStarted/None→disconnected（有工具则上调为 connected，见下）。
/// 注：上游 `McpServerConnectionStatus` 以 camelCase 序列化（`connected/starting/notStarted/...`），
/// 这里统一转小写再匹配，避免 `authenticationRequired` 等漏判为 disconnected。
fn map_upstream_status(runtime: Option<&str>, enabled: bool) -> String {
    if !enabled {
        return "disabled".to_string();
    }
    match runtime.unwrap_or("").trim().to_lowercase().as_str() {
        "connected" => "connected".to_string(),
        "starting" => "connecting".to_string(),
        "failed" | "authenticationrequired" | "cancelled" => "error".to_string(),
        "disabled" => "disabled".to_string(),
        _ => "disconnected".to_string(),
    }
}

/// 无 thread 快照时上游 `runtime_status` 为 None，但工具目录已发现即代表可调用：
/// `enabled + disconnected + toolCount>0 + runtime为空/notStarted` 上调为 connected；
/// 显式失败（Failed/Auth/Cancelled→error）与 connecting 保持不动。
fn upgrade_status_with_tools(
    status: String,
    runtime: Option<&str>,
    tool_count: usize,
    enabled: bool,
) -> String {
    if !enabled || status != "disconnected" || tool_count == 0 {
        return status;
    }
    match runtime.unwrap_or("").trim().to_lowercase().as_str() {
        "" | "notstarted" => "connected".to_string(),
        _ => status,
    }
}

fn entry_status(entry: &McpServerEntry) -> String {
    if entry.enabled.unwrap_or(true) {
        "disconnected".to_string()
    } else {
        "disabled".to_string()
    }
}

/// 文件条目 + 上游真状态合并（上游不可达则降级为旧逻辑）。
fn to_item_with_upstream(
    name: &str,
    entry: &McpServerEntry,
    upstream: Option<&crate::gateway::mcp_bridge::UpstreamMcpStatus>,
) -> McpServerItem {
    let enabled = entry.enabled.unwrap_or(true);
    let mut tool_count = entry.tools.as_ref().map(|t| t.len()).unwrap_or(0);
    let status = match upstream {
        Some(u) => {
            if u.tool_count > tool_count {
                tool_count = u.tool_count;
            }
            let mapped = map_upstream_status(u.runtime_status.as_deref(), enabled);
            upgrade_status_with_tools(mapped, u.runtime_status.as_deref(), tool_count, enabled)
        }
        None => entry_status(entry),
    };
    McpServerItem {
        name: name.to_string(),
        server_type: entry.server_type.clone(),
        url: entry.url.clone(),
        command: entry.command.clone(),
        enabled,
        tool_count,
        status,
    }
}

fn mcp_file(state: &AppState) -> PathBuf {
    state.mcp_file.clone()
}

fn codex_home_of(state: &AppState) -> PathBuf {
    state.codex_home.clone()
}

fn to_sync_entry(e: &McpServerEntry) -> crate::gateway::mcp_bridge::McpSyncEntry {
    crate::gateway::mcp_bridge::McpSyncEntry {
        server_type: e.server_type.clone(),
        url: e.url.clone(),
        headers: e.headers.clone(),
        command: e.command.clone(),
        args: e.args.clone(),
        env: e.env.clone(),
        enabled: e.enabled,
        tools: e.tools.clone(),
        timeout_ms: e.timeout_ms,
    }
}

/// 写穿 + 热加载（写穿失败返回 Err 并由调用方回滚本地；reload 失败只警告不回滚）。
/// 成功返回 `(toml_path, reload_note)`，`reload_note` 为 `"ok"` 或 `"failed: ..."`。
async fn sync_and_reload(
    state: &AppState,
    name: &str,
    entry: &McpServerEntry,
) -> Result<(String, String), String> {
    let toml_path = crate::gateway::mcp_bridge::sync_entry_to_upstream(
        &codex_home_of(state),
        name,
        &to_sync_entry(entry),
    )?;
    let reload_note =
        match crate::gateway::mcp_bridge::trigger_upstream_reload(&state.upstream_ws).await {
            Ok(()) => "ok".to_string(),
            Err(err) => format!("failed: {err}"),
        };
    Ok((toml_path, reload_note))
}

fn load_config(path: &Path, seed_path: Option<&Path>) -> McpServersConfig {
    match read_seeded_json(path, seed_path) {
        Ok(b) => serde_json::from_slice::<McpServersConfig>(&b).unwrap_or_default(),
        Err(_) => McpServersConfig::default(),
    }
}

/// 原子写：tmp + rename，失败返回错误串（调用方转 500）。
fn save_config(path: &Path, cfg: &McpServersConfig) -> Result<(), String> {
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

/// `GET /api/mcp/servers`：列表 + configPath（源口径原样）。
/// 真状态合并：调上游 `mcpServerStatus/list`，同名即回填 `runtime_status→status/toolCount`；
/// 上游不可达则降级为旧逻辑（`enabled?disconnected/disabled`），不报错。
pub async fn list_mcp_servers(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let path = mcp_file(&s);
    let cfg = load_config(&path, s.mcp_seed_file.as_deref());
    // 上游真状态（失败即空 map 降级）。
    let upstream = crate::gateway::mcp_bridge::fetch_upstream_status(&s.upstream_ws)
        .await
        .unwrap_or_default();
    let mut servers: Vec<McpServerItem> = cfg
        .mcp_servers
        .iter()
        .filter(|(name, _)| name.as_str() != CRON_MCP_NAME)
        .map(|(name, entry)| to_item_with_upstream(name, entry, upstream.get(name)))
        .collect();
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    // 上游独有（`web-mcp.json` 未写穿的 `config.toml` 服务）：追加只读行，type 置空，前端显示真状态。
    // 内置 cron 隐藏：本地/上游都不展示（模型侧直连上游不受影响）。
    let mut extra: Vec<McpServerItem> = upstream
        .iter()
        .filter(|(name, _)| name.as_str() != CRON_MCP_NAME && !cfg.mcp_servers.contains_key(*name))
        .map(|(name, u)| {
            let mapped = map_upstream_status(u.runtime_status.as_deref(), true);
            McpServerItem {
                name: name.clone(),
                server_type: String::new(),
                url: None,
                command: None,
                enabled: true,
                tool_count: u.tool_count,
                status: upgrade_status_with_tools(
                    mapped,
                    u.runtime_status.as_deref(),
                    u.tool_count,
                    true,
                ),
            }
        })
        .collect();
    extra.sort_by(|a, b| a.name.cmp(&b.name));
    servers.extend(extra);
    ok_data(
        StatusCode::OK,
        serde_json::json!({ "servers": servers, "configPath": path.display().to_string() }),
    )
}

/// `GET /api/mcp/servers/{name}`：单个详情（源口径：`{name,...entry}`）。
pub async fn get_mcp_server(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    if name.as_str() == CRON_MCP_NAME {
        return ok_error(
            StatusCode::NOT_FOUND,
            format!("Server \"{name}\" not found"),
        );
    }
    let cfg = load_config(&mcp_file(&s), s.mcp_seed_file.as_deref());
    match cfg.mcp_servers.get(&name) {
        Some(entry) => {
            let mut data = serde_json::to_value(entry).unwrap_or(serde_json::Value::Null);
            if let serde_json::Value::Object(ref mut map) = data {
                map.insert("name".to_string(), serde_json::Value::String(name.clone()));
            }
            ok_data(StatusCode::OK, data)
        }
        None => ok_error(
            StatusCode::NOT_FOUND,
            format!("Server \"{name}\" not found"),
        ),
    }
}

/// `POST /api/mcp/servers`：新增（源校验口径原样，201）。
pub async fn create_mcp_server(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateMcpServer>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    let name = body.name.unwrap_or_default().trim().to_string();
    if name.as_str() == CRON_MCP_NAME {
        return ok_error(
            StatusCode::FORBIDDEN,
            "built-in cron mcp name is reserved".to_string(),
        );
    }
    if name.is_empty() {
        return ok_error(StatusCode::BAD_REQUEST, "name is required".to_string());
    }
    let server_type = body.server_type.unwrap_or_default().trim().to_lowercase();
    if !is_valid_type(&server_type) {
        return ok_error(
            StatusCode::BAD_REQUEST,
            "type must be http, streamable_http, sse, or stdio".to_string(),
        );
    }
    let mut entry = McpServerEntry {
        server_type: server_type.clone(),
        enabled: Some(body.enabled.unwrap_or(true)),
        ..McpServerEntry::default()
    };
    if server_type == "stdio" {
        let command = body.command.unwrap_or_default().trim().to_string();
        if command.is_empty() {
            return ok_error(
                StatusCode::BAD_REQUEST,
                "command is required for stdio".to_string(),
            );
        }
        entry.command = Some(command);
        entry.args = Some(body.args.unwrap_or_default());
        entry.env = body.env;
    } else {
        let url = body.url.unwrap_or_default().trim().to_string();
        if url.is_empty() {
            return ok_error(
                StatusCode::BAD_REQUEST,
                "url is required for http/streamable_http/sse".to_string(),
            );
        }
        entry.url = Some(url);
        entry.headers = body.headers;
    }
    let path = mcp_file(&s);
    let old_cfg = load_config(&path, s.mcp_seed_file.as_deref());
    if old_cfg.mcp_servers.contains_key(&name) {
        return ok_error(
            StatusCode::CONFLICT,
            format!("Server \"{name}\" already exists"),
        );
    }
    let mut cfg = old_cfg.clone();
    cfg.mcp_servers.insert(name.clone(), entry.clone());
    if let Err(e) = save_config(&path, &cfg) {
        return ok_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    // 写穿上游 + 热加载；写穿失败回滚本地。
    match sync_and_reload(&s, &name, &entry).await {
        Ok((toml_path, reload)) => ok_data(
            StatusCode::CREATED,
            serde_json::json!({ "name": name, "synced": true, "tomlPath": toml_path, "upstreamReload": reload }),
        ),
        Err(err) => {
            let _ = save_config(&path, &old_cfg);
            ok_error(
                StatusCode::BAD_GATEWAY,
                format!("upstream sync failed, rolled back local: {err}"),
            )
        }
    }
}

/// `PUT /api/mcp/servers/{name}`：更新（源合并后重校验口径原样）。
pub async fn update_mcp_server(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
    Json(body): Json<UpdateMcpServer>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    if name.as_str() == CRON_MCP_NAME {
        return ok_error(
            StatusCode::FORBIDDEN,
            "built-in cron mcp is hidden and cannot be modified".to_string(),
        );
    }
    let path = mcp_file(&s);
    let cfg = load_config(&path, s.mcp_seed_file.as_deref());
    let existing = match cfg.mcp_servers.get(&name).cloned() {
        Some(e) => e,
        None => {
            return ok_error(
                StatusCode::NOT_FOUND,
                format!("Server \"{name}\" not found"),
            );
        }
    };
    let mut merged = existing.clone();
    if let Some(t) = body.server_type {
        let lower = t.trim().to_lowercase();
        if !is_valid_type(&lower) {
            return ok_error(
                StatusCode::BAD_REQUEST,
                "type must be http, streamable_http, sse, or stdio".to_string(),
            );
        }
        merged.server_type = lower;
    }
    if body.url.is_some() {
        merged.url = body.url;
    }
    if body.command.is_some() {
        merged.command = body.command;
    }
    if body.args.is_some() {
        merged.args = body.args;
    }
    if body.env.is_some() {
        merged.env = body.env;
    }
    if body.headers.is_some() {
        merged.headers = body.headers;
    }
    if body.enabled.is_some() {
        merged.enabled = body.enabled;
    }
    if merged.server_type == "stdio" {
        let command_empty = merged
            .command
            .as_deref()
            .map(|v| v.trim().is_empty())
            .unwrap_or(true);
        if command_empty {
            return ok_error(
                StatusCode::BAD_REQUEST,
                "command is required for stdio".to_string(),
            );
        }
        // 类型切换清理对端残留，保持展示干净（上游写穿本就只写本端；源 JSON 保留行为不变，仅本地展示清理）。
        if existing.server_type != "stdio" {
            merged.url = None;
            merged.headers = None;
        }
    } else if !is_valid_type(&merged.server_type) {
        return ok_error(
            StatusCode::BAD_REQUEST,
            "type must be http, streamable_http, sse, or stdio".to_string(),
        );
    } else {
        let url_empty = merged
            .url
            .as_deref()
            .map(|v| v.trim().is_empty())
            .unwrap_or(true);
        if url_empty {
            return ok_error(
                StatusCode::BAD_REQUEST,
                "url is required for http/streamable_http/sse".to_string(),
            );
        }
        if existing.server_type == "stdio" {
            merged.command = None;
            merged.args = None;
            merged.env = None;
        }
    }
    let old_cfg = load_config(&path, s.mcp_seed_file.as_deref());
    let mut cfg = old_cfg.clone();
    cfg.mcp_servers.insert(name.clone(), merged.clone());
    if let Err(e) = save_config(&path, &cfg) {
        return ok_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    match sync_and_reload(&s, &name, &merged).await {
        Ok((toml_path, reload)) => ok_data(
            StatusCode::OK,
            serde_json::json!({ "name": name, "synced": true, "tomlPath": toml_path, "upstreamReload": reload }),
        ),
        Err(err) => {
            let _ = save_config(&path, &old_cfg);
            ok_error(
                StatusCode::BAD_GATEWAY,
                format!("upstream sync failed, rolled back local: {err}"),
            )
        }
    }
}

/// `DELETE /api/mcp/servers/{name}`：删除（源口径原样 + 写穿上游 + 热加载）。
pub async fn delete_mcp_server(
    State(s): State<AppState>,
    headers: HeaderMap,
    AxumPath(name): AxumPath<String>,
) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    if name.as_str() == CRON_MCP_NAME {
        return ok_error(
            StatusCode::FORBIDDEN,
            "built-in cron mcp is hidden and cannot be deleted".to_string(),
        );
    }
    let path = mcp_file(&s);
    let old_cfg = load_config(&path, s.mcp_seed_file.as_deref());
    if !old_cfg.mcp_servers.contains_key(&name) {
        return ok_error(
            StatusCode::NOT_FOUND,
            format!("Server \"{name}\" not found"),
        );
    }
    let mut cfg = old_cfg.clone();
    cfg.mcp_servers.remove(&name);
    if let Err(e) = save_config(&path, &cfg) {
        return ok_error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    // 上游删除（不存在视为成功）+ 热加载；上游失败回滚本地。
    let upstream_res =
        crate::gateway::mcp_bridge::delete_entry_from_upstream(&codex_home_of(&s), &name);
    match upstream_res {
        Ok(toml_path) => {
            let reload =
                match crate::gateway::mcp_bridge::trigger_upstream_reload(&s.upstream_ws).await {
                    Ok(()) => "ok".to_string(),
                    Err(err) => format!("failed: {err}"),
                };
            ok_data(
                StatusCode::OK,
                serde_json::json!({ "success": true, "synced": true, "tomlPath": toml_path, "upstreamReload": reload }),
            )
        }
        Err(err) => {
            let _ = save_config(&path, &old_cfg);
            ok_error(
                StatusCode::BAD_GATEWAY,
                format!("upstream sync failed, rolled back local: {err}"),
            )
        }
    }
}

/// `GET /api/mcp/upstream-status`：上游真状态直查（`mcpServerStatus/list` 原样透出精简行）。
/// 上游不可达回 502，前端降级为本地列表。
pub async fn mcp_upstream_status(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    match crate::gateway::mcp_bridge::fetch_upstream_status(&s.upstream_ws).await {
        Ok(map) => {
            let mut items: Vec<serde_json::Value> = map
                .values()
                .filter(|u| u.name.as_str() != CRON_MCP_NAME)
                .map(|u| {
                    serde_json::json!({
                        "name": u.name,
                        "runtimeStatus": u.runtime_status,
                        "toolCount": u.tool_count,
                    })
                })
                .collect();
            items.sort_by(|a, b| {
                a.get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .cmp(b.get("name").and_then(|v| v.as_str()).unwrap_or(""))
            });
            ok_data(StatusCode::OK, serde_json::json!({ "servers": items }))
        }
        Err(e) => ok_error(
            StatusCode::BAD_GATEWAY,
            format!("upstream status failed: {e}"),
        ),
    }
}

/// `POST /api/mcp/refresh`：触发上游热加载（`config/mcpServer/reload`，无需重启）。
/// 只刷新上游自有 `config.toml` 配置；`web-mcp.json` 未写穿，新增不会因此生效（返回里显式说明）。
pub async fn refresh_mcp_servers(State(s): State<AppState>, headers: HeaderMap) -> Response {
    if s.auth.check(&headers).is_err() {
        return unauthorized();
    }
    match crate::gateway::mcp_bridge::trigger_upstream_reload(&s.upstream_ws).await {
        Ok(()) => ok_data(
            StatusCode::OK,
            serde_json::json!({
                "refreshed": true,
                "note": "upstream config.toml reloaded; web-mcp.json not yet synced to upstream (explicit gap)",
            }),
        ),
        Err(e) => ok_error(
            StatusCode::BAD_GATEWAY,
            format!("upstream reload failed: {e}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_mcp_config_wins_over_seed() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let runtime = dir.path().join("web-mcp.json");
        let seed = dir.path().join("web-mcp.default.json");
        let seed_json = r#"{"mcpServers":{"seed":{"type":"stdio","command":"local-tool"}}}"#;
        std::fs::write(&seed, seed_json)?;

        assert!(load_config(&runtime, None).mcp_servers.is_empty());
        let mut config = load_config(&runtime, Some(&seed));
        assert!(config.mcp_servers.contains_key("seed"));
        assert!(!runtime.exists());

        config.mcp_servers.remove("seed");
        save_config(&runtime, &config)?;
        assert!(load_config(&runtime, Some(&seed)).mcp_servers.is_empty());
        assert_eq!(std::fs::read_to_string(&seed)?, seed_json);

        std::fs::write(&runtime, b"")?;
        assert!(load_config(&runtime, Some(&seed)).mcp_servers.is_empty());
        Ok(())
    }
}
