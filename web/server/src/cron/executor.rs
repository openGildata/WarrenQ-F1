//! 定时任务执行器：把到期的 `CronJob` 真正跑起来。
//!
//! 执行类型分派（对旧项目 `executeJobCore` 两分支的映射）：
//! - `main + systemEvent`：复用任务会话或首次建会话 → `turn/start{text}` 注入；
//!   保持连接直到运行结束，以接收产物写入的授权请求。
//! - `isolated/current/session:* + agentTurn`：`thread/resume` 复用任务会话，
//!   首次或会话失效时用 `thread/start` → `turn/start{message, model}`
//!   → 等 `turn/completed` 通知 → 抽 `agentMessage` 文本。
//! - 错配（`main+agentTurn` / `isolated+systemEvent`）与旧项目一致记 `skipped`。
//!
//! 执行期间的文件写权限请求由 Web 用户决定，其他反向请求拒绝。
//!
//! 投递：`none` 不投；`webhook` 逐个 HTTP POST（10s 超时）；`announce/feishu/wecom/weixin/dingtalk/email`
//! 走 `ChannelManager::send_cron_content` 投递正文和单独的产物文件；
//! `targets[]` 非空时为唯一目标来源（对旧项目 `delivery-plan` 的移植），多目标逐个发聚合
//! `delivered/partial/not-delivered`。

use futures::{SinkExt, StreamExt};
use serde_json::Value;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::handlers::{
    cron_artifacts::delivery_files,
    thread_title::{TitleGenerator, TitleTrackingContext},
};
use crate::infra::model_provider::{
    is_stale_thread_error, is_stale_thread_provider, resolve_model_ref, ModelRef,
};

use super::approval::{
    deny_permissions, prepare_cron_output_root, CronApprovalContext, CronApprovalHub,
};
use super::schedule::now_ms;
use super::store::CronStore;
use super::types::{
    CronJob, DeliveryStatus, ExecutionOutcome, MonitorMode, MonitorStatus, Payload, RunStatus,
    Schedule, SessionTarget,
};

/// 默认超时：`systemEvent` 10 分钟；`agentTurn` 未配时 60 分钟（对旧项目 `timeout-policy`）。
pub const DEFAULT_JOB_TIMEOUT_MS: i64 = 10 * 60_000;
pub const AGENT_TURN_SAFETY_TIMEOUT_MS: i64 = 60 * 60_000;
const WEBHOOK_TIMEOUT_SECS: u64 = 10;
const RPC_TIMEOUT_SECS: u64 = 30;

/// 单轮执行超时（毫秒）：`Some(0)` 语义等同于「不限时」，此处统一折算成 `None`。
///
/// 公开给调度器做 stale 回收（执行轮被硬杀时要用同一个上限判多久算超时）。
pub fn job_timeout_ms(job: &CronJob) -> Option<u64> {
    match &job.payload {
        Payload::SystemEvent { .. } => Some(DEFAULT_JOB_TIMEOUT_MS as u64),
        Payload::AgentTurn {
            timeout_seconds, ..
        } => match timeout_seconds {
            Some(s) if *s <= 0.0 => None,
            Some(s) => Some((*s * 1000.0) as u64),
            None => Some(AGENT_TURN_SAFETY_TIMEOUT_MS as u64),
        },
    }
}

fn resolve_timeout_ms(job: &CronJob) -> Option<u64> {
    job_timeout_ms(job)
}

#[derive(Clone)]
pub struct ExecutorContext {
    pub upstream_ws: String,
    pub http_client: reqwest::Client,
    pub channels: Arc<crate::channels::ChannelManager>,
    /// `{CODEX_HOME}`：headless 建 thread 时解析默认 `modelProvider` 用。
    pub codex_home: std::path::PathBuf,
    pub titles: Arc<TitleGenerator>,
    pub approvals: Arc<CronApprovalHub>,
}

/// 单轮执行入口（含超时、投递）。
pub async fn execute_job(
    job: &CronJob,
    ctx: &ExecutorContext,
    store: &CronStore,
    existing_thread: Option<&str>,
    client_user_message_id: &str,
    run_id: &str,
) -> ExecutionOutcome {
    let mut session = RunSession::default();
    let run = run_payload(
        job,
        ctx,
        store,
        existing_thread,
        client_user_message_id,
        run_id,
        &mut session,
    );
    let mut outcome = match resolve_timeout_ms(job) {
        Some(ms) => match tokio::time::timeout(Duration::from_millis(ms), run).await {
            Ok(result) => result,
            Err(_) => {
                if let (Some(thread_id), Some(turn_id)) = (&session.id, &session.turn_id) {
                    let interrupted = tokio::time::timeout(Duration::from_secs(3), async {
                        let mut conn = connect_upstream(&ctx.upstream_ws).await?;
                        conn.request(
                            "turn/interrupt",
                            serde_json::json!({"threadId": thread_id, "turnId": turn_id}),
                        )
                        .await
                    })
                    .await;
                    if !matches!(interrupted, Ok(Ok(_))) {
                        tracing::warn!(%thread_id, %turn_id, "unable to interrupt timed-out cron turn");
                    }
                }
                Err("cron: job execution timed out".to_string())
            }
        },
        None => run.await,
    }
    .unwrap_or_else(|error| ExecutionOutcome {
        status: RunStatus::Error,
        error: Some(error),
        ..Default::default()
    });
    // 外层超时可以取消 turn 等待，仍保留已启动的轮次和目录。
    outcome.session_id = session.id;
    outcome.turn_id = session.turn_id;
    outcome.cwd = session.cwd;
    apply_delivery(job, outcome, ctx, &session.attachments).await
}

#[derive(Default)]
struct RunSession {
    id: Option<String>,
    turn_id: Option<String>,
    cwd: Option<String>,
    attachments: Vec<PathBuf>,
}

async fn run_payload(
    job: &CronJob,
    ctx: &ExecutorContext,
    store: &CronStore,
    existing_thread: Option<&str>,
    client_user_message_id: &str,
    run_id: &str,
    session: &mut RunSession,
) -> Result<ExecutionOutcome, String> {
    let (text, model, system_event) = match (&job.session_target, &job.payload) {
        (SessionTarget::Main, Payload::SystemEvent { text }) => (text, None, true),
        (SessionTarget::Main, Payload::AgentTurn { .. }) => {
            return Ok(skipped("main job requires payload.kind=\"systemEvent\""));
        }
        (_, Payload::SystemEvent { .. }) => {
            return Ok(skipped("isolated job requires payload.kind=agentTurn"));
        }
        (_, Payload::AgentTurn { message, model, .. }) => (message, model.as_deref(), false),
    };
    if text.trim().is_empty() {
        return Ok(skipped(if system_event {
            "main job requires non-empty systemEvent text"
        } else {
            "agentTurn requires non-empty message"
        }));
    }

    let mut conn = connect_upstream(&ctx.upstream_ws).await?;
    let outcome = async {
        let thread = start_thread_for_job(&mut conn, job, existing_thread, model, ctx).await?;
        session.id = Some(thread.id.clone());
        session.cwd = job.cwd.clone().or_else(|| thread.cwd.clone());
        save_session_binding(store, job, &thread.id).await?;
        if !thread.created {
            let view = conn
                .request("thread/read", serde_json::json!({"threadId": thread.id}))
                .await?;
            if view.pointer("/thread/status/type").and_then(Value::as_str) == Some("active") {
                return Ok(skipped("任务对话正在处理另一轮请求，本次未执行"));
            }
        }

        let mut params = serde_json::json!({
            "threadId": thread.id,
            "input": [{"type": "text", "text": execution_prompt(&job.schedule, text)}],
            "clientUserMessageId": client_user_message_id,
            // 上游将 turnTrigger 透传为模型请求的 x-chat-type。
            "turnTrigger": "cron",
        });
        let cwd = session.cwd.as_deref().map(Path::new);
        params["additionalContext"] = serde_json::json!({
            "cron-output": {
                "kind": "application",
                "value": output_context(cwd, &job.name, run_id),
            },
        });
        if !system_event {
            params["model"] = Value::String(thread.model.model.clone());
        }
        if let Some(cwd) = &session.cwd {
            params["cwd"] = Value::String(cwd.clone());
        }
        let approval_turn = ctx.approvals.register_turn(&thread.id);
        let started = match conn.request("turn/start", params).await {
            Ok(started) => started,
            Err(error) if error.contains("cron thread already has an active turn") => {
                return Ok(skipped("任务对话正在处理另一轮请求，本次未执行"));
            }
            Err(error) => return Err(error),
        };
        let turn_id = started
            .pointer("/turn/id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| "turn/start: missing turn.id".to_string())?;
        session.turn_id = Some(turn_id.to_string());
        approval_turn.set_turn_id(turn_id);
        if thread.needs_title {
            spawn_title_generation(ctx, &thread, text, turn_id);
        }
        let wait = resolve_timeout_ms(job)
            .map(Duration::from_millis)
            .unwrap_or(Duration::from_millis(AGENT_TURN_SAFETY_TIMEOUT_MS as u64));
        let approval = cwd.map(|cwd| CronApprovalContext {
            job_id: &job.id,
            job_name: &job.name,
            run_id,
            thread_id: &thread.id,
            turn_id,
            cwd,
        });
        let turn = conn
            .wait_for_turn(&thread.id, turn_id, wait, &ctx.approvals, approval.as_ref())
            .await?;
        approval_turn.complete();
        if let Some(error) = turn_failed(&turn) {
            return Ok(ExecutionOutcome {
                status: RunStatus::Error,
                error: Some(error),
                summary: Some(summarize(text, 500)),
                ..Default::default()
            });
        }
        let (output_text, monitor_status) = if job.schedule.is_monitor() {
            let (status, output) = parse_monitor_reply(&turn);
            (output, Some(status))
        } else {
            let response = extract_agent_text(&turn);
            ((!response.is_empty()).then_some(response), None)
        };
        let summary = if monitor_status.is_some() {
            output_text
                .as_deref()
                .map(|body| summarize(body, 500))
                .unwrap_or_else(|| "本轮未返回可核验的监控结论".to_string())
        } else {
            summarize(output_text.as_deref().unwrap_or(text), 500)
        };
        if let Some(cwd) = cwd.filter(|_| {
            (!job.schedule.is_monitor() || monitor_status == Some(MonitorStatus::Hit))
                && resolve_targets(job)
                    .0
                    .iter()
                    .any(|target| matches!(target, SendTarget::Im { .. }))
        }) {
            let cwd = cwd.to_owned();
            let job_name = job.name.clone();
            let run_id = run_id.to_string();
            session.attachments = tokio::task::spawn_blocking(move || {
                delivery_files(&cwd, &job_name, &run_id, &turn)
            })
            .await
            .unwrap_or_default();
        }
        Ok(ExecutionOutcome {
            status: RunStatus::Ok,
            monitor_status,
            summary: Some(summary),
            output_text,
            ..Default::default()
        })
    }
    .await;
    conn.close().await;
    outcome
}

pub(crate) fn run_output_dir(cwd: &Path, job_name: &str, run_id: &str) -> PathBuf {
    let name: String = job_name
        .chars()
        .take(64)
        .map(|ch| match ch {
            ch if ch.is_alphanumeric() || matches!(ch, '-' | '_') => ch,
            _ => '_',
        })
        .collect();
    // The prefix also avoids reserved Windows names such as CON and NUL.
    cwd.join("cron").join(format!("任务_{name}")).join(run_id)
}

fn output_context(cwd: Option<&Path>, job_name: &str, run_id: &str) -> String {
    let unavailable =
        "本轮没有可安全使用的定时任务产物目录。请提供对话结果，并如实说明未保存文件。";
    let Some(cwd) = cwd else {
        return unavailable.to_string();
    };
    let directory = run_output_dir(cwd, job_name, run_id);
    if let Err(error) = prepare_cron_output_root(cwd, &directory) {
        tracing::warn!(%run_id, %error, "cron artifact root could not be prepared");
        return unavailable.to_string();
    }
    let cron_root = cwd.join("cron");
    let relative_dir = directory
        .strip_prefix(&cron_root)
        .unwrap_or(directory.as_path());
    format!(
        "本轮定时任务的默认正式产物目录是 `{}`。\
        有实际文件产物时，直接在工作空间的 `cron/` 下创建目录和写入文件，无需申请权限。\
        使用命令生成时，将命令的 workdir 设为 `{}`，以相对路径 `{}` 创建本轮目录并写入。\
        任务明确指定工作空间内的其他目录时，仍需按原有流程请求写入权限。\
        成功生成文件后，在回复中附上可点击的真实文件链接。",
        directory.display(),
        cron_root.display(),
        relative_dir.display(),
    )
}

/// 调度器决定何时触发。将本轮的实际配置附在原提示词后，保留用户填写的监控条件。
fn execution_prompt<'a>(schedule: &Schedule, text: &'a str) -> Cow<'a, str> {
    let configured_frequency = match schedule {
        Schedule::Every {
            mode: MonitorMode::Monitor,
            every_ms,
            ..
        } if *every_ms > 0 => {
            if every_ms % 3_600_000 == 0 {
                format!("每 {} 小时触发一次", every_ms / 3_600_000)
            } else if every_ms % 60_000 == 0 {
                format!("每 {} 分钟触发一次", every_ms / 60_000)
            } else {
                format!("每 {every_ms} 毫秒触发一次")
            }
        }
        Schedule::Cron {
            mode: MonitorMode::Monitor,
            expr,
            ..
        } => format!("按 Cron 表达式「{expr}」触发"),
        Schedule::At {
            mode: MonitorMode::Monitor,
            at,
            ..
        } => format!("在「{at}」单次触发"),
        _ => return Cow::Borrowed(text),
    };
    Cow::Owned(format!(
        "{text}\n\n【定时监控的调度配置】{configured_frequency}。\
         提示词中的监控频率如与此配置冲突，以调度配置为准。\
         本轮已触发，请立即执行一次监控检查，后续触发由调度器负责。\n\n\
         任务中关于「静默」「仅触发时通知」的要求只约束外部推送。\
         无论是否命中，最终回复都写明实际检查了什么、观察到的数据、阈值和核验结论。\
         涉及当日行情时，在本轮调用行情工具核对标的和交易日期，注明行情时间。\
         收市后使用工具在本轮返回的当日最后一笔有效行情，不能沿用历史运行中的报价或结论。\
         数据不足或检查未完成时说明具体原因，不编造数据或结论，不输出 NO_REPLY。\n\
         本轮未命中或无法确认时，只在最终回复中说明情况，不生成正式产出文件。\
         在最终回复最后一行单独附上一个标记，不要使用代码块或添加其他属性。\
         命中至少一项条件用 <monitor-result status=\"hit\"/>，\
         已完成检查且全部未命中用 <monitor-result status=\"miss\"/>，\
         无法确认是否命中用 <monitor-result status=\"unknown\"/>。"
    ))
}

fn skipped(reason: &str) -> ExecutionOutcome {
    ExecutionOutcome {
        status: RunStatus::Skipped,
        error: Some(reason.to_string()),
        ..Default::default()
    }
}

// ── 上游 WS RPC 小客户端 ─────────────────────────────────────

struct UpstreamConn {
    next_id: u64,
    early_turn_completion: Option<Value>,
    early_approvals: Vec<Value>,
    sink: futures::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::Message,
    >,
    stream: futures::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
}

async fn connect_upstream(url: &str) -> Result<UpstreamConn, String> {
    let (ws, _) = tokio_tungstenite::connect_async(url)
        .await
        .map_err(|e| format!("dial upstream {url} failed: {e}"))?;
    let (sink, stream) = ws.split();
    let mut conn = UpstreamConn {
        next_id: 1,
        early_turn_completion: None,
        early_approvals: Vec::new(),
        sink,
        stream,
    };
    // 握手：initialize → initialized（与 web/ui ws-client.ts 一致）。
    let _ = conn
        .request(
            "initialize",
            serde_json::json!({
                "clientInfo": {"name": "xiaoq-web-cron", "version": "0.1.0"},
                "capabilities": {"experimentalApi": true},
            }),
        )
        .await?;
    conn.notify("initialized", Value::Null).await?;
    Ok(conn)
}

impl UpstreamConn {
    async fn send(&mut self, v: Value) -> Result<(), String> {
        let text = serde_json::to_string(&v).map_err(|e| format!("encode rpc: {e}"))?;
        self.sink
            .send(tokio_tungstenite::tungstenite::Message::Text(text.into()))
            .await
            .map_err(|e| format!("upstream send: {e}"))
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        self.send(serde_json::json!({"method": method, "params": params}))
            .await
    }

    /// 发请求并等 `{id, result|error}`，保留提前到达的本线程完成通知。
    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(serde_json::json!({"id": id, "method": method, "params": params}))
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(RPC_TIMEOUT_SECS);
        loop {
            let msg = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .map_err(|_| format!("rpc timeout: {method}"))?;
            let Some(msg) = msg else {
                return Err(format!("upstream closed during {method}"));
            };
            let msg = msg.map_err(|e| format!("upstream recv: {e}"))?;
            let text = match msg {
                tokio_tungstenite::tungstenite::Message::Text(t) => t.to_string(),
                tokio_tungstenite::tungstenite::Message::Close(_) => {
                    return Err(format!("upstream closed during {method}"));
                }
                _ => continue,
            };
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if v.get("id").is_some() && v.get("method").is_some() {
                if method == "turn/start"
                    && v.get("method").and_then(Value::as_str)
                        == Some("item/permissions/requestApproval")
                    && self.early_approvals.len() < 16
                {
                    self.early_approvals.push(v);
                } else {
                    self.respond_to_request(v, None).await?;
                }
                continue;
            }
            if v.get("id").and_then(|i| i.as_u64()) == Some(id) {
                if let Some(err) = v.get("error") {
                    return Err(format!("rpc {method} error: {err}"));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
            if method == "turn/start"
                && v.get("method").and_then(Value::as_str) == Some("turn/completed")
                && v.pointer("/params/threadId") == params.get("threadId")
            {
                self.early_turn_completion = v.pointer("/params/turn").cloned();
            }
        }
    }

    /// 等指定 thread 的 `turn/completed`（含 `turn` 全量，可抽文本/判错）。
    async fn wait_for_turn(
        &mut self,
        thread_id: &str,
        turn_id: &str,
        timeout: Duration,
        approvals: &CronApprovalHub,
        approval: Option<&CronApprovalContext<'_>>,
    ) -> Result<Value, String> {
        if let Some(turn) = self
            .early_turn_completion
            .take()
            .filter(|turn| turn.get("id").and_then(Value::as_str) == Some(turn_id))
        {
            return Ok(turn);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let approval = approval.map(|scope| (approvals, scope));
        for request in std::mem::take(&mut self.early_approvals) {
            self.respond_to_request(request, approval).await?;
        }
        loop {
            let msg = tokio::time::timeout_at(deadline, self.stream.next())
                .await
                .map_err(|_| "cron: wait turn/completed timed out".to_string())?;
            let Some(msg) = msg else {
                return Err("upstream closed while waiting turn".to_string());
            };
            let msg = msg.map_err(|e| format!("upstream recv: {e}"))?;
            let text = match msg {
                tokio_tungstenite::tungstenite::Message::Text(t) => t.to_string(),
                tokio_tungstenite::tungstenite::Message::Close(_) => {
                    return Err("upstream closed while waiting turn".to_string());
                }
                _ => continue,
            };
            let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if v.get("id").is_some() && v.get("method").is_some() {
                self.respond_to_request(v, approval).await?;
                continue;
            }
            let method = v.get("method").and_then(|m| m.as_str()).unwrap_or("");
            if method != "turn/completed" {
                continue;
            }
            let params = v.get("params").cloned().unwrap_or(Value::Null);
            let got_thread = params
                .get("threadId")
                .and_then(|t| t.as_str())
                .unwrap_or("");
            let turn = params.get("turn").cloned().unwrap_or(Value::Null);
            let got_turn = turn.get("id").and_then(Value::as_str);
            if got_thread == thread_id && got_turn == Some(turn_id) {
                return Ok(turn);
            }
        }
    }

    async fn respond_to_request(
        &mut self,
        request: Value,
        approval: Option<(&CronApprovalHub, &CronApprovalContext<'_>)>,
    ) -> Result<(), String> {
        let id = &request["id"];
        if request["method"].as_str() == Some("item/permissions/requestApproval") {
            let result = match approval {
                Some((hub, context)) => hub.request(context, &request["params"]).await,
                None => deny_permissions(),
            };
            return self
                .send(serde_json::json!({"id": id, "result": result}))
                .await;
        }
        self.send(serde_json::json!({
            "id": id,
            "error": {"code": -32000, "message": "cron: use request_permissions for file writes"}
        }))
        .await
    }

    async fn close(mut self) {
        let _ = self
            .sink
            .send(tokio_tungstenite::tungstenite::Message::Close(None))
            .await;
    }
}

fn extract_agent_text(turn: &Value) -> String {
    let mut out = String::new();
    if let Some(items) = turn.get("items").and_then(|i| i.as_array()) {
        for item in items {
            let t = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
            if t == "agentMessage" {
                if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text);
                }
            }
        }
    }
    if out.len() > 4000 {
        let mut end = 4000.min(out.len());
        while !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        out.push('…');
    }
    out
}

fn parse_monitor_reply(turn: &Value) -> (MonitorStatus, Option<String>) {
    let mut final_answer = None;
    let mut last_reply = None;
    for item in turn
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if item.get("type").and_then(Value::as_str) != Some("agentMessage") {
            continue;
        }
        let Some(text) = item.get("text").and_then(Value::as_str) else {
            continue;
        };
        match item.get("phase").and_then(Value::as_str) {
            Some("final_answer") => final_answer = Some(text),
            Some("commentary") => {}
            _ => last_reply = Some(text),
        }
    }
    // 没有 phase 的旧模型以最后一条回复为准。
    let final_text = final_answer.or(last_reply).unwrap_or_default().trim();
    let status = final_text
        .lines()
        .last()
        .and_then(|line| monitor_result_marker(line.trim()))
        .unwrap_or(MonitorStatus::Unknown);
    let body = final_text
        .lines()
        .filter(|line| {
            let line = line.trim();
            !line.eq_ignore_ascii_case("NO_REPLY") && monitor_result_marker(line).is_none()
        })
        .collect::<Vec<_>>()
        .join("\n");
    let body = body.trim();
    if body.is_empty() {
        return (MonitorStatus::Unknown, None);
    }
    (status, Some(summarize(body, 4000)))
}

fn monitor_result_marker(line: &str) -> Option<MonitorStatus> {
    match line {
        "<monitor-result status=\"hit\"/>" => Some(MonitorStatus::Hit),
        "<monitor-result status=\"miss\"/>" => Some(MonitorStatus::Miss),
        "<monitor-result status=\"unknown\"/>" => Some(MonitorStatus::Unknown),
        _ => None,
    }
}

fn turn_failed(turn: &Value) -> Option<String> {
    let status = turn.get("status").and_then(|s| s.as_str()).unwrap_or("");
    if status == "completed" {
        return None;
    }
    let err = turn
        .get("error")
        .map(|e| e.to_string())
        .filter(|e| e != "null" && !e.is_empty());
    Some(err.unwrap_or_else(|| format!("turn status: {status}")))
}

fn summarize(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut s = text[..end].to_string();
    s.push('…');
    s
}

struct JobThread {
    id: String,
    cwd: Option<String>,
    model: ModelRef,
    created: bool,
    needs_title: bool,
}

async fn start_thread_for_job(
    conn: &mut UpstreamConn,
    job: &CronJob,
    existing_thread: Option<&str>,
    explicit_model: Option<&str>,
    ctx: &ExecutorContext,
) -> Result<JobThread, String> {
    let mut model = resolve_model_ref(Some(&ctx.codex_home), explicit_model);
    if is_stale_thread_provider(&model.provider) {
        model.provider = "gildata".to_string();
    }
    let automatic_target = !matches!(job.session_target, SessionTarget::Session(_));

    if let Some(id) = existing_thread {
        let mut params = serde_json::json!({
            "threadId": id,
            "excludeTurns": true,
        });
        if let Some(cwd) = &job.cwd {
            params["cwd"] = Value::String(cwd.clone());
        }
        if automatic_target {
            // 复用历史的同时继续应用任务当前的模型与 provider。
            params["model"] = Value::String(model.model.clone());
            params["modelProvider"] = Value::String(model.provider.clone());
        }
        // resume 必须显式下发沙箱/审批：不带时上游回填 rollout 里的
        // `permission_profile`（历史上是 read-only），定时任务写产物永远失败。
        crate::infra::headless_permissions::apply(&mut params);
        match conn.request("thread/resume", params).await {
            Ok(res) => {
                let provider = res.get("modelProvider").and_then(Value::as_str);
                if provider.is_some_and(is_stale_thread_provider) {
                    tracing::warn!(
                        "cron job {} session {id} bound to a legacy provider, starting a new thread",
                        job.id
                    );
                } else {
                    if let Some(provider) = provider.filter(|value| !value.is_empty()) {
                        model.provider = provider.to_string();
                    }
                    let thread = res.get("thread");
                    let has_name = thread
                        .and_then(|value| value.get("name"))
                        .and_then(Value::as_str)
                        .is_some_and(|name| !name.trim().is_empty());
                    let is_cron_thread = thread
                        .and_then(|value| value.get("threadSource"))
                        .and_then(Value::as_str)
                        == Some("cron");
                    return Ok(JobThread {
                        id: id.to_string(),
                        cwd: res.get("cwd").and_then(Value::as_str).map(str::to_string),
                        model,
                        created: false,
                        needs_title: (automatic_target || is_cron_thread) && !has_name,
                    });
                }
            }
            Err(err) if is_stale_thread_error(&err) => {
                tracing::warn!(
                    "cron job {} session {id} is gone ({err}), starting a new thread",
                    job.id
                );
            }
            Err(err) => return Err(err),
        }
    }

    let mut params = serde_json::json!({
        "modelProvider": model.provider,
        "model": model.model,
        "threadSource": "cron",
    });
    if let Some(cwd) = &job.cwd {
        params["cwd"] = Value::String(cwd.clone());
    }
    // 沙箱/审批策略显式下发：不传时上游默认 read-only，产物目录写不进去。
    crate::infra::headless_permissions::apply(&mut params);
    let started = conn.request("thread/start", params).await?;
    let id = started
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| "thread/start: missing thread.id".to_string())?;
    Ok(JobThread {
        id: id.to_string(),
        cwd: started
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::to_string),
        model,
        created: true,
        needs_title: true,
    })
}

async fn save_session_binding(
    store: &CronStore,
    job: &CronJob,
    thread_id: &str,
) -> Result<(), String> {
    let updated = store
        .modify(&job.id, |current| {
            // 执行期间用户可能另选了会话。旧运行不能覆盖新的配置。
            if current.session_target != job.session_target {
                return false;
            }
            if let SessionTarget::Session(id) = &mut current.session_target {
                if id == thread_id {
                    return false;
                }
                *id = thread_id.to_string();
            } else {
                if current.state.session_id.as_deref() == Some(thread_id) {
                    return false;
                }
                current.state.session_id = Some(thread_id.to_string());
            }
            true
        })
        .await?;
    updated
        .map(|_| ())
        .ok_or_else(|| format!("cron job {} not found", job.id))
}

fn spawn_title_generation(ctx: &ExecutorContext, thread: &JobThread, text: &str, turn_id: &str) {
    let titles = Arc::clone(&ctx.titles);
    let upstream_ws = ctx.upstream_ws.clone();
    let thread_id = thread.id.clone();
    let model = thread.model.clone();
    let first_prompt = thread.created.then(|| text.to_string());
    // 追踪头对齐：本轮 turn id + cron 标记（与主对话 `x-question-id`/`x-chat-type` 同源）。
    let tracking = TitleTrackingContext {
        turn_id: Some(turn_id.to_string()),
        cron: true,
    };
    tokio::spawn(async move {
        if let Err(err) = titles
            .generate(
                &upstream_ws,
                &thread_id,
                first_prompt.as_deref(),
                0,
                Some(&model),
                tracking,
            )
            .await
        {
            tracing::warn!("cron thread title generation failed for {thread_id}: {err}");
        }
    });
}

// ── 投递 ─────────────────────────────────────────────────────

/// 待投递目标（对旧项目 `delivery-plan` 的移植：`targets[]` 非空为唯一来源）。
enum SendTarget {
    Webhook {
        url: String,
        label: String,
    },
    Im {
        channel: String,
        to: Option<String>,
        chat_id: Option<String>,
        account_id: Option<String>,
        label: String,
    },
}

fn is_http_url(s: &str) -> bool {
    let t = s.trim();
    t.starts_with("http://") || t.starts_with("https://")
}

fn opt_trim(v: Option<&String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 解析待投递目标；返回 `(有效目标, 即时错误)`，即时错误直接计入聚合（如缺 URL、不支持的通道）。
fn resolve_targets(job: &CronJob) -> (Vec<SendTarget>, Vec<String>) {
    use super::types::DeliveryMode;
    let mut targets = Vec::new();
    let mut errors = Vec::new();
    let Some(d) = job.delivery.as_ref() else {
        return (targets, errors);
    };
    // 多目标：`targets[]` 非空时为唯一来源，忽略顶层 channel/to。
    if let Some(list) = d.targets.as_ref() {
        let valid: Vec<&super::types::DeliveryTarget> = list
            .iter()
            .filter(|t| !t.channel.trim().is_empty())
            .collect();
        if !valid.is_empty() {
            for (i, t) in valid.iter().enumerate() {
                let ch = t.channel.trim().to_lowercase();
                let label = format!("targets[{i}].{ch}");
                match ch.as_str() {
                    "webhook" => match opt_trim(t.to.as_ref()).filter(|u| is_http_url(u)) {
                        Some(url) => targets.push(SendTarget::Webhook { url, label }),
                        None => errors.push(format!(
                            "{label}: webhook 目标缺失有效 http(s) URL（to={:?}）",
                            t.to
                        )),
                    },
                    "feishu" | "lark" | "wecom" | "wecom-app" | "wecom_app" | "qywx" | "weixin" | "wechat" | "wx" | "dingtalk" | "ding" | "dd" | "email" => {
                        targets.push(SendTarget::Im {
                            channel: ch,
                            to: opt_trim(t.to.as_ref()),
                            chat_id: None,
                            account_id: opt_trim(t.account_id.as_ref()),
                            label,
                        });
                    }
                    "announce" => errors.push(format!(
                        "{label}: targets[] 内 channel=announce 无意义，请写具体通道（feishu/wecom/weixin/dingtalk/email/webhook）"
                    )),
                    other => errors.push(format!(
                        "{label}: 不支持的推送通道：{other}（仅支持 feishu/wecom/weixin/dingtalk/email/webhook）"
                    )),
                }
            }
            return (targets, errors);
        }
    }
    // 单目标：由 mode/channel/to/chatId 拼一个目标。
    let mode = d.mode;
    match mode {
        DeliveryMode::None => {}
        DeliveryMode::Webhook => {
            let url = opt_trim(d.to.as_ref())
                .filter(|u| is_http_url(u))
                .or_else(|| opt_trim(d.channel.as_ref()).filter(|u| is_http_url(u)));
            match url {
                Some(url) => targets.push(SendTarget::Webhook {
                    url,
                    label: "delivery".to_string(),
                }),
                None => errors.push("webhook 目标缺失：delivery.to 需配 http(s) URL".to_string()),
            }
        }
        DeliveryMode::Feishu | DeliveryMode::Wecom | DeliveryMode::Weixin => {
            let want = match mode {
                DeliveryMode::Feishu => "feishu",
                DeliveryMode::Wecom => "wecom",
                _ => "weixin",
            };
            let ch_raw = d.channel.as_deref().unwrap_or("").trim().to_lowercase();
            let channel = match ch_raw.as_str() {
                "feishu" | "lark" | "wecom" | "wecom-app" | "wecom_app" | "qywx" | "weixin"
                | "wechat" | "wx" => ch_raw,
                "" => want.to_string(),
                _ => ch_raw,
            };
            targets.push(SendTarget::Im {
                channel,
                to: opt_trim(d.to.as_ref()),
                chat_id: opt_trim(d.chat_id.as_ref()),
                account_id: opt_trim(d.account_id.as_ref()),
                label: "delivery".to_string(),
            });
        }
        DeliveryMode::Unknown => errors.push(
            "未知投递模式：delivery.mode 取值无法识别（仅支持 announce/webhook/feishu/wecom/weixin），已跳过投递"
                .to_string(),
        ),
        DeliveryMode::Announce => {
            let ch = d.channel.as_deref().unwrap_or("").trim().to_lowercase();
            if ch.is_empty() {
                errors.push(
                    "announce 缺少 channel：请填 feishu/wecom/weixin/dingtalk/email 之一，并填 chatId/to"
                        .to_string(),
                );
            } else if ch == "webhook" {
                match opt_trim(d.to.as_ref()).filter(|u| is_http_url(u)) {
                    Some(url) => targets.push(SendTarget::Webhook {
                        url,
                        label: "delivery".to_string(),
                    }),
                    None => errors.push(
                        "announce(channel=webhook) 缺少有效 http(s) URL：请填 delivery.to"
                            .to_string(),
                    ),
                }
            } else if [
                "feishu",
                "lark",
                "wecom",
                "wecom-app",
                "wecom_app",
                "qywx",
                "weixin",
                "wechat",
                "wx",
                "dingtalk",
                "ding",
                "dd",
                "email",
            ]
            .contains(&ch.as_str())
            {
                targets.push(SendTarget::Im {
                    channel: ch,
                    to: opt_trim(d.to.as_ref()),
                    chat_id: opt_trim(d.chat_id.as_ref()),
                    account_id: opt_trim(d.account_id.as_ref()),
                    label: "delivery".to_string(),
                });
            } else {
                errors.push(format!(
                    "announce 不支持的通道：{ch}（仅支持 feishu/wecom/weixin/dingtalk/email/webhook）"
                ));
            }
        }
    }
    (targets, errors)
}

async fn post_webhook(client: &reqwest::Client, url: &str, body: &Value) -> Result<(), String> {
    // SSRF 兜底：只放行 http(s)，内网地址由部署网络策略控制（与 file_proxy 同口径）。
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("webhook url not http(s): {url}"));
    }
    let res = client
        .post(url)
        .json(body)
        .timeout(Duration::from_secs(WEBHOOK_TIMEOUT_SECS))
        .send()
        .await
        .map_err(|e| format!("webhook post failed: {e}"))?;
    let status = res.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("webhook post status: {status}"))
    }
}

async fn apply_delivery(
    job: &CronJob,
    mut outcome: ExecutionOutcome,
    ctx: &ExecutorContext,
    attachments: &[PathBuf],
) -> ExecutionOutcome {
    use super::types::DeliveryMode;
    if outcome.status != RunStatus::Ok
        || (job.schedule.is_monitor() && outcome.monitor_status != Some(MonitorStatus::Hit))
    {
        // 未命中、无法判定和未执行的监控轮次不投递。失败告警由 scheduler 处理。
        outcome.delivery_status = DeliveryStatus::NotRequested;
        return outcome;
    }
    let mode = job
        .delivery
        .as_ref()
        .map(|d| d.mode)
        .unwrap_or(DeliveryMode::None);
    if matches!(mode, DeliveryMode::None) {
        outcome.delivery_status = DeliveryStatus::NotRequested;
        return outcome;
    }
    let (targets, mut errors) = resolve_targets(job);
    if targets.is_empty() && errors.is_empty() {
        errors.push("无有效投递目标".to_string());
    }
    let text = outcome
        .output_text
        .clone()
        .or_else(|| outcome.summary.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("定时任务 {} 执行完成（无文本输出）", job.name));
    let body = serde_json::json!({
        "jobId": job.id,
        "jobName": job.name,
        "status": "ok",
        "summary": outcome.summary,
        "outputText": outcome.output_text,
        "sessionId": outcome.session_id,
        "atMs": now_ms(),
    });
    let mut sent = 0usize;
    for target in &targets {
        match target {
            SendTarget::Webhook { url, label } => {
                match post_webhook(&ctx.http_client, url, &body).await {
                    Ok(()) => sent += 1,
                    Err(error) => errors.push(format!("{label} webhook {url}: {error}")),
                }
            }
            SendTarget::Im {
                channel,
                to,
                chat_id,
                account_id,
                label,
            } => {
                // 邮件主题：源 `delivery-dispatch` 口径「定时任务「job.name」执行完成」（IM 通道忽略）。
                let subject = format!("定时任务「{}」执行完成", job.name);
                match ctx
                    .channels
                    .send_cron_content(
                        channel,
                        to.as_deref(),
                        chat_id.as_deref(),
                        account_id.as_deref(),
                        &text,
                        attachments,
                        Some(&subject),
                    )
                    .await
                {
                    Ok(result) => {
                        sent += result.sent;
                        errors.extend(
                            result
                                .errors
                                .into_iter()
                                .map(|error| format!("{label} {channel}: {error}")),
                        );
                    }
                    Err(error) => errors.push(format!("{label} {channel}: {error}")),
                }
            }
        }
    }
    if sent > 0 && errors.is_empty() {
        outcome.delivered = true;
        outcome.delivery_status = DeliveryStatus::Delivered;
        outcome.delivery_error = None;
    } else if sent > 0 {
        outcome.delivered = true;
        outcome.delivery_status = DeliveryStatus::Partial;
        outcome.delivery_error = Some(errors.join("; "));
    } else {
        outcome.delivered = false;
        outcome.delivery_status = DeliveryStatus::NotDelivered;
        outcome.delivery_error = Some(errors.join("; "));
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::super::types::{Delivery, DeliveryMode, DeliveryTarget};
    use super::*;

    fn job_with(delivery: Option<Delivery>) -> CronJob {
        CronJob {
            id: "j1".to_string(),
            name: "t".to_string(),
            description: None,
            enabled: true,
            delete_after_run: false,
            created_at_ms: 1,
            updated_at_ms: 1,
            schedule: super::super::types::Schedule::Every {
                every_ms: 60_000,
                anchor_ms: None,
                weekdays: None,
                mode: Default::default(),
                trading_day_only: false,
                market: None,
                active_hours: None,
            },
            session_target: Default::default(),
            wake_mode: Default::default(),
            payload: Payload::SystemEvent {
                text: "hi".to_string(),
            },
            delivery,
            failure_alert: None,
            valid_from: None,
            valid_to: None,
            cwd: None,
            state: Default::default(),
        }
    }

    fn check(ok: bool, msg: &str) {
        if !ok {
            panic!("assertion failed: {msg}");
        }
    }

    #[test]
    fn monitor_prompt_specifies_configured_frequency_when_text_conflicts() {
        let schedule = Schedule::Every {
            every_ms: 15 * 60_000,
            anchor_ms: None,
            weekdays: None,
            mode: MonitorMode::Monitor,
            trading_day_only: false,
            market: None,
            active_hours: None,
        };
        let text = "监控频率：每 5 分钟执行一次\n监控规则：跌幅超过 3% 时告警";
        let input = execution_prompt(&schedule, text);
        assert!(input.starts_with(text));
        assert!(input.contains("每 15 分钟触发一次"));
        assert!(input.contains("以调度配置为准"));
        assert!(input.contains("立即执行一次监控检查"));
        assert!(input.contains("在本轮调用行情工具核对标的和交易日期，注明行情时间"));
    }

    #[test]
    fn regular_task_prompt_is_used_as_written() {
        let job = job_with(None);
        let text = "分析过去 5 分钟的数据";
        assert_eq!(execution_prompt(&job.schedule, text), text);
    }

    #[test]
    fn monitor_verdict_uses_final_reply_and_removes_result_marker() {
        let turn = serde_json::json!({
            "items": [
                {"type":"agentMessage","phase":"commentary","text":"<monitor-result status=\"hit\"/>"},
                {"type":"agentMessage","phase":"final_answer","text":"当前涨幅 2.1%，低于 3% 阈值。\n<monitor-result status=\"miss\"/>"}
            ]
        });
        assert_eq!(
            parse_monitor_reply(&turn),
            (
                MonitorStatus::Miss,
                Some("当前涨幅 2.1%，低于 3% 阈值。".to_string())
            )
        );
    }

    #[test]
    fn monitor_verdict_without_evidence_or_final_marker_is_unknown() {
        for text in [" NO_REPLY\n", "", "<monitor-result status=\"hit\"/>"] {
            let turn = serde_json::json!({"items":[{"type":"agentMessage","text":text}]});
            assert_eq!(parse_monitor_reply(&turn), (MonitorStatus::Unknown, None));
        }
        let text = "<monitor-result status=\"hit\"/>\n数据源暂时不可用。";
        let turn = serde_json::json!({"items":[{"type":"agentMessage","text":text}]});
        assert_eq!(
            parse_monitor_reply(&turn),
            (
                MonitorStatus::Unknown,
                Some("数据源暂时不可用。".to_string())
            )
        );
    }

    #[test]
    fn targets_are_sole_source() {
        let job = job_with(Some(Delivery {
            mode: DeliveryMode::Announce,
            channel: Some("http://top.example.com/hook".to_string()),
            to: Some("http://top.example.com/hook".to_string()),
            thread_id: None,
            chat_id: None,
            account_id: None,
            targets: Some(vec![
                DeliveryTarget {
                    channel: "feishu".to_string(),
                    to: Some("chat-1".to_string()),
                    account_id: None,
                },
                DeliveryTarget {
                    channel: "webhook".to_string(),
                    to: Some("https://w.example.com/h".to_string()),
                    account_id: None,
                },
            ]),
        }));
        let (targets, errors) = resolve_targets(&job);
        check(errors.is_empty(), "no instant errors");
        check(targets.len() == 2, "two targets");
        check(matches!(targets[0], SendTarget::Im { .. }), "first is im");
        check(
            matches!(targets[1], SendTarget::Webhook { .. }),
            "second is webhook",
        );
    }

    #[test]
    fn announce_needs_channel() {
        let job = job_with(Some(Delivery {
            mode: DeliveryMode::Announce,
            ..Default::default()
        }));
        let (targets, errors) = resolve_targets(&job);
        check(targets.is_empty(), "no targets");
        check(
            errors.iter().any(|e| e.contains("缺少 channel")),
            "missing channel error",
        );
    }

    #[test]
    fn announce_weixin_single_target() {
        let job = job_with(Some(Delivery {
            mode: DeliveryMode::Announce,
            channel: Some("weixin".to_string()),
            to: Some("user-1".to_string()),
            thread_id: None,
            chat_id: None,
            account_id: Some("acc-1".to_string()),
            targets: None,
        }));
        let (targets, errors) = resolve_targets(&job);
        check(errors.is_empty(), "no errors");
        check(targets.len() == 1, "one target");
        match &targets[0] {
            SendTarget::Im {
                channel,
                to,
                account_id,
                ..
            } => {
                check(channel == "weixin", "channel");
                check(to.as_deref() == Some("user-1"), "to");
                check(account_id.as_deref() == Some("acc-1"), "account");
            }
            _ => panic!("wrong target kind"),
        }
    }

    #[test]
    fn webhook_missing_url_errors() {
        let job = job_with(Some(Delivery {
            mode: DeliveryMode::Webhook,
            ..Default::default()
        }));
        let (targets, errors) = resolve_targets(&job);
        check(targets.is_empty(), "no targets");
        check(
            errors.iter().any(|e| e.contains("webhook")),
            "webhook error",
        );
    }

    #[test]
    fn unsupported_target_channel_errors() {
        let job = job_with(Some(Delivery {
            mode: DeliveryMode::Announce,
            channel: None,
            to: None,
            thread_id: None,
            chat_id: None,
            account_id: None,
            targets: Some(vec![DeliveryTarget {
                channel: "sms".to_string(),
                to: Some("x".to_string()),
                account_id: None,
            }]),
        }));
        let (targets, errors) = resolve_targets(&job);
        check(targets.is_empty(), "no targets");
        check(
            errors.iter().any(|e| e.contains("不支持")),
            "unsupported error",
        );
    }

    #[test]
    fn summarize_chinese_boundary_safe() {
        // 中文 3 字节：按字节切 500 必 panic，字符边界切不应 panic。
        let text = "喝".repeat(300);
        let s = summarize(&text, 500);
        check(!s.is_empty(), "non-empty");
        check(s.len() > 500, "has ellipsis");
        check(text.starts_with(s.trim_end_matches('…')), "prefix");
        let mut out = text.clone();
        if out.len() > 4000 {
            let mut end = 4000.min(out.len());
            while !out.is_char_boundary(end) {
                end -= 1;
            }
            out.truncate(end);
        }
        check(out.len() <= 4000, "bounded");
    }
}
