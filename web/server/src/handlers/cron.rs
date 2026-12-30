//! 定时任务 REST：`GET/POST /api/cron/jobs`、`GET/PATCH/DELETE /api/cron/jobs/{id}`、
//! `POST /api/cron/jobs/{id}/run`（手动 force 跑一次）、`GET /api/cron/jobs/{id}/runs`
//!（运行日志）、`GET /api/cron/status`（调度器快照）。

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde::Deserialize;
use uuid::Uuid;

use crate::cron::approval::ApprovalDecision;
use crate::cron::store::DUPLICATE_JOB_NAME;
use crate::cron::types::{CreateJob, RunTrigger, UpdateJob};
use crate::infra::auth::subtle_equal;
use crate::infra::state::AppState;

use super::cron_artifacts::{load_artifacts, reveal_artifact};

fn unauthorized(s: &AppState, headers: &HeaderMap) -> bool {
    s.auth.check(headers).is_err()
}

fn err(status: StatusCode, msg: impl std::fmt::Display) -> axum::response::Response {
    (status, Json(serde_json::json!({"error": msg.to_string()}))).into_response()
}

/// `GET /api/cron/approvals`，列出本机已登录应用可处理的当前请求。
pub async fn list_approvals(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Err(status) = authorize_approval(&s, &headers, true).await {
        return err(status, "请在本机已登录的应用中处理定时任务授权");
    }
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(s.cron_approvals.pending()),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalAnswer {
    decision: ApprovalDecision,
}

/// `POST /api/cron/approvals/{run_id}/{request_id}`，授权本轮路径或拒绝。
pub async fn respond_approval(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((run_id, request_id)): Path<(String, String)>,
    Json(answer): Json<ApprovalAnswer>,
) -> impl IntoResponse {
    if let Err(status) = authorize_approval(&s, &headers, false).await {
        return err(status, "请在本机已登录的应用中处理定时任务授权");
    }
    if Uuid::parse_str(&request_id).is_ok_and(|request_id| {
        s.cron_approvals
            .decide(&run_id, request_id, answer.decision)
    }) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        err(StatusCode::NOT_FOUND, "授权请求已处理或已过期")
    }
}

async fn authorize_approval(
    s: &AppState,
    headers: &HeaderMap,
    allow_missing_origin: bool,
) -> Result<(), StatusCode> {
    if !is_local_approval_request(headers, &s.vite_url, allow_missing_origin) {
        return Err(StatusCode::FORBIDDEN);
    }
    if s.auth.token.is_some() {
        return s.auth.check(headers);
    }
    // 普通模式使用应用已同步的登录凭据。
    let provided = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.strip_prefix("Bearer ").unwrap_or(value));
    let session = s.gildata_session.read().await;
    if session.as_ref().is_some_and(|session| {
        !session.token.is_empty()
            && provided.is_some_and(|provided| subtle_equal(provided, &session.token))
    }) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

fn is_local_approval_request(
    headers: &HeaderMap,
    vite_url: &str,
    allow_missing_origin: bool,
) -> bool {
    if headers.contains_key(header::ORIGIN) || !allow_missing_origin {
        return is_local_browser_request(headers, vite_url);
    }
    // 同源 GET 通常没有 Origin，Fetch Metadata 仍标识同源浏览器请求。
    headers
        .get("sec-fetch-site")
        .is_some_and(|site| site == "same-origin")
        && headers
            .get(header::HOST)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<axum::http::uri::Authority>().ok())
            .is_some_and(|host| matches!(host.host(), "127.0.0.1" | "localhost" | "[::1]"))
}

/// `GET /api/cron/status`。
pub async fn cron_status(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.cron.status_snapshot().await).into_response()
}

/// `GET /api/cron/jobs`。
pub async fn list_jobs(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    Json(s.cron.store().list().await).into_response()
}

/// `POST /api/cron/jobs`。
pub async fn create_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreateJob>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match s.cron.create(req).await {
        Ok(job) => (StatusCode::CREATED, Json(job)).into_response(),
        Err(e) if e == DUPLICATE_JOB_NAME => err(StatusCode::CONFLICT, e),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// `GET /api/cron/jobs/{id}`。
pub async fn get_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match s.cron.store().get(&id).await {
        Some(job) => Json(job).into_response(),
        None => err(StatusCode::NOT_FOUND, "cron job not found"),
    }
}

/// `PATCH /api/cron/jobs/{id}`。
pub async fn update_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(patch): Json<UpdateJob>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match s.cron.update(&id, patch).await {
        Ok(job) => Json(job).into_response(),
        Err(e) if e == DUPLICATE_JOB_NAME => err(StatusCode::CONFLICT, e),
        Err(e) if e.contains("not found") => err(StatusCode::NOT_FOUND, e),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

/// `DELETE /api/cron/jobs/{id}`。
pub async fn delete_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if s.cron.store().remove(&id).await {
        StatusCode::NO_CONTENT.into_response()
    } else {
        err(StatusCode::NOT_FOUND, "cron job not found")
    }
}

/// `POST /api/cron/jobs/{id}/run`：强制测试一次（跳过交易日和时段闸门）。
///
/// **异步语义**：立即回 `202 {accepted:true}`，执行在服务端独立任务里跑。
/// 原因：整轮 agent turn 常超过浏览器 io 默认超时（10s），同步等待会让前端
/// 断开 → handler future 被取消 → 执行器收尾代码不执行 → 该任务永久「已在运行」。
/// 调用方用 `GET .../runs?runId=…` 轮询本次运行结果。
pub async fn run_job(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    match s.cron.run_now_detached(&id, RunTrigger::Test).await {
        Ok(run_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "accepted": true,
                "jobId": id,
                "running": true,
                "runId": run_id,
            })),
        )
            .into_response(),
        Err(e) if e.contains("not found") => err(StatusCode::NOT_FOUND, e),
        Err(e) if e.contains("already running") => err(StatusCode::CONFLICT, e),
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunsQuery {
    #[serde(default = "default_runs_limit")]
    pub limit: usize,
    #[serde(default)]
    pub include_artifacts: bool,
    pub run_id: Option<String>,
}

/// `GET /api/cron/threads`：定时任务会话和历史运行会话的 threadId 去重集合。
///
/// 侧栏用它给对话打「定时」标记。为识别从未生成日志的静默监控任务，
/// 同时读取当前任务的持久会话绑定。
pub async fn list_thread_ids(State(s): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut ids = s.cron.runs().list_thread_ids().await;
    let mut seen: std::collections::HashSet<_> = ids.iter().cloned().collect();
    let mut jobs = s.cron.store().list().await;
    jobs.sort_by_key(|job| std::cmp::Reverse(job.state.last_run_at_ms));
    for id in jobs.into_iter().filter_map(|job| job.state.session_id) {
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    Json(ids).into_response()
}

fn default_runs_limit() -> usize {
    50
}

/// `GET /api/cron/jobs/{id}/runs?limit=50`，传 `runId` 时只返回该次的已结束记录。
pub async fn list_runs(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<RunsQuery>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let Some(job) = s.cron.store().get(&id).await else {
        return err(StatusCode::NOT_FOUND, "cron job not found");
    };
    let runs = match q.run_id {
        Some(run_id) => s
            .cron
            .runs()
            .get_run_by_id(&id, &run_id)
            .await
            .into_iter()
            .collect(),
        None => s.cron.runs().list_visible_for_job(&id, q.limit).await,
    };
    if q.include_artifacts {
        return Json(load_artifacts(&s.upstream_ws, runs, job.cwd).await).into_response();
    }
    Json(runs).into_response()
}

/// `POST /api/cron/jobs/{id}/runs/{run_at_ms}/artifacts/{artifact_id}/reveal`。
pub async fn reveal_run_artifact(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path((id, run_at_ms, artifact_id)): Path<(String, i64, String)>,
) -> impl IntoResponse {
    if unauthorized(&s, &headers) {
        return err(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if !is_local_browser_request(&headers, &s.vite_url) {
        return err(StatusCode::FORBIDDEN, "请在本机打开应用后定位产物");
    }
    let Some(job) = s.cron.store().get(&id).await else {
        return err(StatusCode::NOT_FOUND, "定时任务不存在");
    };
    let Some(run) = s.cron.runs().get_run(&id, run_at_ms).await else {
        return err(StatusCode::NOT_FOUND, "运行记录不存在");
    };
    let artifact = load_artifacts(&s.upstream_ws, vec![run], job.cwd)
        .await
        .into_iter()
        .flat_map(|entry| entry.artifacts)
        .find(|artifact| artifact.id == artifact_id);
    let Some(artifact) = artifact else {
        return err(
            StatusCode::NOT_FOUND,
            "找不到产物文件，文件可能已移动或删除",
        );
    };
    match tokio::task::spawn_blocking(move || reveal_artifact(&artifact.path)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(error)) => err(StatusCode::INTERNAL_SERVER_ERROR, error),
        Err(error) => {
            tracing::warn!(%error, "cron artifact reveal task failed");
            err(StatusCode::INTERNAL_SERVER_ERROR, "打开产物文件夹失败")
        }
    }
}

fn is_local_browser_request(headers: &HeaderMap, vite_url: &str) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    let Some(authority) = origin
        .strip_prefix("http://")
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok())
    else {
        return false;
    };
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok())
    else {
        return false;
    };
    let local = |hostname: &str| matches!(hostname, "127.0.0.1" | "localhost" | "[::1]");
    if !local(authority.host()) || !local(host.host()) {
        return false;
    }
    match headers.get("sec-fetch-site") {
        Some(site) if site == "same-origin" => {
            // Vite's direct dev proxy rewrites Host but preserves the browser's Origin.
            authority == host || origin == vite_url
        }
        Some(_) => false,
        None => authority == host,
    }
}
