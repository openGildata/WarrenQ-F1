//! 对话标题生成：首问超过阈值时用**该 thread 当前选中的模型**产出短标题并落库。
//!
//! 最简链路（不进 Agent 循环）：
//! 1. `thread/read` 取 `name`/`model`/`modelProvider`/`preview`；已有名字直接跳过（不覆盖手改名）。
//! 2. 用该 thread 的模型直连 provider 的 Responses 端点发**一次**非流式请求：
//!    `instructions` 就是标题指令、`input` 是首问原文、不带任何 `tools`、
//!    `reasoning.effort=minimal`、`stream=false`，不重试、不循环。
//! 3. 从响应 `output[]` 取 message 的 `output_text` → 归一化 → 复核仍未命名后 `thread/name/set`。
//!
//! 为什么不走 ephemeral 线程 + turn：那仍是一次完整 Agent turn，锁定配置稍有遗漏
//! （未枚举禁用 MCP、未关扩展工具）模型就会把首问当任务重执行——曾实际发生
//! （标题线程重跑整单并反复拉起有头浏览器）。直连从构造上就没有工具面，杜绝此类事故。
//!
//! provider 解析：`gildata` 走 AI 网关基址链（镜像 app-server `gildata_base_url_from_env`）
//! 加内存会话 token；自定义 provider 查 `web-model-providers.json`，缺失回退
//! `config.toml [model_providers.*]`；解析不到（如内置 openai/ollama）静默降级。
//!
//! 触发条件是**首问字符数 > [`TITLE_MIN_CHARS`]**，不是"有没有名字"。
//!
//! 失败一律静默降级（标题回落 `preview` 首问原文），不打断对话。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use serde_json::{json, Value};

use crate::gateway::upstream::UpstreamConn;
use crate::handlers::model_providers::load_config;
use crate::infra::model_provider::ModelRef;
use crate::infra::state::{AppState, GildataSession};

/// 首问短于等于该字符数时不调模型：原文本身已够读，省一次调用。
pub const TITLE_MIN_CHARS: usize = 30;
/// 生成标题的最大字符数（与 TUI `THREAD_TITLE_MAX_CHARS` 一致）。
pub const TITLE_MAX_CHARS: usize = 36;
/// 送进 `input` 的首问预算（按 UTF-8 字节，文本层原值 960）。
const TITLE_INPUT_MAX_BYTES: usize = 960;
/// 直连模型单次请求的超时（标题生成很小，不重试）。
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// gildata 缺省基址（与 `model-provider-info` 的 `GILDATA_DEFAULT_BASE_URL` 同值；
/// web-server 是独立 crate，用常量复刻，下方注释指向 SSOT 防漂移）。
const GILDATA_DEFAULT_BASE_URL: &str = "https://pure.warrenq.com/cloudtest/assistant/v2";
/// 同时进行的标题生成上限（防批量场景打爆上游）。
const MAX_INFLIGHT: usize = 4;

/// gildata 静态追踪头常量（与 `model-provider-info` 的
/// `GILDATA_DEFAULT_AGENT_ID` / `GILDATA_DEFAULT_MODULE_ID` /
/// `GILDATA_DEFAULT_MODEL_FLAG` 同值；web-server 是独立 crate，不能依赖 core）。
const GILDATA_TITLE_AGENT_ID: &str = "gildata-claw";
const GILDATA_TITLE_MODULE_ID: &str = "claw";
const GILDATA_TITLE_MODEL_FLAG: &str = "Manual";

/// 一次标题调用的追踪上下文（与主对话请求头同源）。
///
/// - `turn_id`：触发标题的那一轮 turn id（前端从 `turn/completed` 的 `turn.id` 透传，
///   定时链从 `turn/start` 响应透传）；缺省时不发 question/root 两头（core 同语义：
///   `metadata.turn_id` 为空则整组不注入）。
/// - `cron`：定时触发链置 true，对齐 core 仅 cron 轮注入 `x-chat-type=cron`。
#[derive(Debug, Clone, Default)]
pub struct TitleTrackingContext {
    pub turn_id: Option<String>,
    pub cron: bool,
}

/// 直连模型依赖（装配时由 `main.rs` 从 `ServerConfig` 注入；core 侧 SSOT 见
/// `model-provider-info::gildata_base_url_from_env` / `resolve_gildata_auth_style`）。
#[derive(Default)]
pub struct TitleDeps {
    /// 发直连 HTTP 用的客户端（与全局 `http_client` 同口径：test 自签证书放行由其构建决定）。
    pub http_client: reqwest::Client,
    /// 内存 Gildata 会话（登录即写；与 `AppState.gildata_session` 同一 Arc）。
    pub gildata_session: Arc<tokio::sync::RwLock<Option<GildataSession>>>,
    /// AI 网关基址覆写（`$GILDATA_AI_BASE_URL` > `$GILDATA_SHIM_BASE_URL`，已含服务前缀）。
    pub gildata_ai_base_url: Option<String>,
    /// AI 网关鉴权风格覆写（`$GILDATA_AI_AUTH_STYLE`）。
    pub gildata_ai_auth_style: Option<String>,
    /// 通用网关基址（缺 AI 基址时拼 `/assistant/v2`）。
    pub gildata_base_url: Option<String>,
    /// 自定义 provider 存储（`web-model-providers.json`）。
    pub model_providers_file: PathBuf,
    /// 上游家目录（回退解析 `config.toml [model_providers.*]` 用）。
    pub codex_home: PathBuf,
}

#[derive(Default)]
pub struct TitleGenerator {
    inflight: Mutex<HashSet<String>>,
    deps: TitleDeps,
}

struct TitleRequest<'a> {
    inflight: &'a Mutex<HashSet<String>>,
    thread_id: &'a str,
}

impl Drop for TitleRequest<'_> {
    fn drop(&mut self) {
        self.inflight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(self.thread_id);
    }
}

impl TitleGenerator {
    pub fn new(deps: TitleDeps) -> Self {
        Self {
            inflight: Mutex::new(HashSet::new()),
            deps,
        }
    }

    pub async fn generate(
        &self,
        upstream_ws: &str,
        thread_id: &str,
        explicit_text: Option<&str>,
        min_chars: usize,
        model: Option<&ModelRef>,
        tracking: TitleTrackingContext,
    ) -> Result<TitleOutcome, String> {
        if explicit_text.is_some_and(|text| !needs_generated_title(text, min_chars)) {
            return Ok(TitleOutcome::SkippedShort);
        }
        {
            let mut inflight = self
                .inflight
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if inflight.contains(thread_id) {
                return Ok(TitleOutcome::SkippedInflight);
            }
            if inflight.len() >= MAX_INFLIGHT {
                return Ok(TitleOutcome::SkippedBusy);
            }
            inflight.insert(thread_id.to_string());
        }
        let _request = TitleRequest {
            inflight: &self.inflight,
            thread_id,
        };
        self.run_title_flow(
            upstream_ws,
            thread_id,
            explicit_text,
            min_chars,
            model,
            &tracking,
        )
        .await
    }

    /// 读源线程 → 取首问 → 跳过判定 → 直连模型一次 → 复核未命名 → 落库。
    ///
    /// 全程只有两次上游 RPC（`thread/read` + `thread/name/set`）；标题本身来自一次直连 HTTP
    /// 调用，不起任何线程、没有 turn 可跑偏，从构造上杜绝工具/MCP 注入面。
    async fn run_title_flow(
        &self,
        upstream_ws: &str,
        thread_id: &str,
        explicit_text: Option<&str>,
        min_chars: usize,
        model: Option<&ModelRef>,
        tracking: &TitleTrackingContext,
    ) -> Result<TitleOutcome, String> {
        let mut conn = UpstreamConn::connect(
            upstream_ws,
            "xiaoq-web-title",
            /*experimental_api*/ true,
        )
        .await?;
        let target = read_target(&mut conn, thread_id).await;
        let mut target = match target {
            Ok(t) => t,
            Err(e) => {
                conn.close().await;
                return Err(e);
            }
        };
        if target.name.is_some() {
            conn.close().await;
            return Ok(TitleOutcome::SkippedNamed);
        }
        // 无显式文本时用 preview（= 首问原文），先剥 composer 标签（否则 meta JSON 吃掉
        // 大半 input 预算），再判一次阈值。
        let raw = match explicit_text {
            Some(t) => t.to_string(),
            None => target.preview.clone().unwrap_or_default(),
        };
        let user_message = strip_composer_tags(&raw);
        if !needs_generated_title(&user_message, min_chars) {
            conn.close().await;
            return Ok(TitleOutcome::SkippedShort);
        }
        if let Some(model) = model {
            target.model = Some(model.model.clone());
            target.model_provider = Some(model.provider.clone());
        }
        let Some(model_name) = target.model.clone().filter(|m| !m.trim().is_empty()) else {
            conn.close().await;
            return Err("thread has no model".to_string());
        };
        let provider = target
            .model_provider
            .clone()
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| "gildata".to_string());
        // `x-session-id` 对齐 core 的 `metadata.session_id`：优先 thread 的 `sessionId`
        // （会话树共享），缺失回退本 thread id（主线程下两者一致）。
        let session_id = target
            .session_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| target.id.clone());
        let title = match self
            .request_title_direct(&model_name, &provider, &user_message, &session_id, tracking)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                conn.close().await;
                return Err(e);
            }
        };
        // 落库前再读一次 name：生成期间用户可能已手动改名（生成较慢时是真实竞态）。
        let still_unnamed = read_target(&mut conn, thread_id)
            .await
            .map(|t| t.name.is_none())
            .unwrap_or(false);
        if !still_unnamed {
            conn.close().await;
            return Ok(TitleOutcome::SkippedNamed);
        }
        let written = conn
            .request(
                "thread/name/set",
                json!({ "threadId": target.id, "name": title }),
            )
            .await;
        conn.close().await;
        written?;
        Ok(TitleOutcome::Applied(title))
    }

    /// 一次直连：无工具、无循环、无重试；失败只回 `Err` 由调用方静默降级。
    ///
    /// gildata 时按 core `add_gildata_tracking_headers` + `build_header_map` 口径注入追踪头
    /// （同源同值）；自定义 provider 与主对话一样不带这些头。
    async fn request_title_direct(
        &self,
        model: &str,
        provider: &str,
        user_message: &str,
        session_id: &str,
        tracking: &TitleTrackingContext,
    ) -> Result<String, String> {
        let endpoint = if provider.eq_ignore_ascii_case("gildata") {
            let session = self
                .deps
                .gildata_session
                .read()
                .await
                .clone()
                .ok_or_else(|| "no gildata session for title".to_string())?;
            let base = self.gildata_responses_base();
            // tenant/user 与 core 同优先级：env 覆写 > 内存会话（`build_header_map`）。
            let tenant_id =
                env_header_value("GILDATA_TENANT_ID").unwrap_or_else(|| session.tenant_id.clone());
            let user_id =
                env_header_value("GILDATA_USER_ID").unwrap_or_else(|| session.user_id.clone());
            TitleEndpoint {
                url: responses_url(&base),
                authorization: Some(self.gildata_auth_header(&base, &session.token)),
                extra_headers: gildata_title_headers(session_id, tracking, &tenant_id, &user_id),
            }
        } else {
            self.custom_endpoint(provider)?
        };
        let body = build_title_body(model, &truncate_input(user_message, TITLE_INPUT_MAX_BYTES));
        let mut req = self
            .deps
            .http_client
            .post(&endpoint.url)
            .timeout(REQUEST_TIMEOUT)
            .json(&body);
        if let Some(auth) = endpoint.authorization {
            req = req.header(reqwest::header::AUTHORIZATION, auth);
        }
        for (name, value) in &endpoint.extra_headers {
            req = req.header(*name, value);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("title model request failed: {e}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("title model http {status}"));
        }
        let value: Value = resp
            .json()
            .await
            .map_err(|e| format!("title model decode failed: {e}"))?;
        let text = extract_response_text(&value)
            .ok_or_else(|| "title response has no message text".to_string())?;
        normalize_title(&text).ok_or_else(|| "title normalization produced empty title".to_string())
    }

    /// gildata 生效基址（镜像 `gildata_base_url_from_env`：AI env > SHIM env >
    /// `{BASE}/assistant/v2` > 生产默认；前两级已在 `config.rs` 解析进 `deps`）。
    fn gildata_responses_base(&self) -> String {
        if let Some(v) = self.deps.gildata_ai_base_url.as_deref() {
            let trimmed = v.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        if let Some(v) = self.deps.gildata_base_url.as_deref() {
            let trimmed = v.trim().trim_end_matches('/');
            if !trimmed.is_empty() {
                return format!("{trimmed}/assistant/v2");
            }
        }
        GILDATA_DEFAULT_BASE_URL.to_string()
    }

    /// gildata 鉴权头（镜像 `resolve_gildata_auth_style`：显式覆写 > 按基址判定，
    /// AI 网关只认裸 token，其余网关认 `Bearer`）。
    fn gildata_auth_header(&self, base: &str, token: &str) -> String {
        let raw = match self.deps.gildata_ai_auth_style.as_deref() {
            Some(s)
                if matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "raw" | "bare" | "token"
                ) =>
            {
                true
            }
            Some(s) if s.trim().eq_ignore_ascii_case("bearer") => false,
            _ => base.contains("aidata-assistant-srv") || base.contains("apigwtest"),
        };
        if raw {
            token.to_string()
        } else {
            format!("Bearer {token}")
        }
    }

    /// 自定义 provider 端点：优先 `web-model-providers.json`（web-server 自有存储），
    /// 缺失回退 `{codex_home}/config.toml [model_providers.<id>]`（写穿同一份配置）。
    fn custom_endpoint(&self, provider: &str) -> Result<TitleEndpoint, String> {
        let stored = load_config(&self.deps.model_providers_file);
        if let Some(entry) = stored.providers.get(provider) {
            let base = entry.base_url.trim().trim_end_matches('/');
            if !base.is_empty() {
                return Ok(TitleEndpoint {
                    url: responses_url(base),
                    authorization: bearer_header(&entry.api_key),
                    extra_headers: Vec::new(),
                });
            }
        }
        if let Some(found) = self.custom_from_codex_config(provider) {
            return Ok(found);
        }
        Err(format!(
            "model provider {provider} not resolvable for title"
        ))
    }

    fn custom_from_codex_config(&self, provider: &str) -> Option<TitleEndpoint> {
        let text = std::fs::read_to_string(self.deps.codex_home.join("config.toml")).ok()?;
        let doc: toml_edit::DocumentMut = text.parse().ok()?;
        let table = doc.get("model_providers")?.as_table_like()?.get(provider)?;
        let base = table
            .get("base_url")?
            .as_str()?
            .trim()
            .trim_end_matches('/');
        if base.is_empty() {
            return None;
        }
        let token = table
            .get("experimental_bearer_token")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| {
                table
                    .get("env_key")
                    .and_then(|v| v.as_str())
                    .and_then(|key| std::env::var(key).ok())
            })
            .unwrap_or_default();
        Some(TitleEndpoint {
            url: responses_url(base),
            authorization: bearer_header(&token),
            extra_headers: Vec::new(),
        })
    }
}

/// 生成结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TitleOutcome {
    /// 已写入（`name` 为落库后的标题）。
    Applied(String),
    /// 首问不足阈值，未调用模型。
    SkippedShort,
    /// 已有自定义名字，不覆盖。
    SkippedNamed,
    /// 并发生成数达上限。
    SkippedBusy,
    /// 同一 thread 已有请求在跑。
    SkippedInflight,
}

impl TitleOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Applied(_) => "applied",
            Self::SkippedShort => "skipped_short",
            Self::SkippedNamed => "skipped_named",
            Self::SkippedBusy => "skipped_busy",
            Self::SkippedInflight => "skipped_inflight",
        }
    }
}

/// 标题指令（照抄 TUI `thread_title_instructions`，只保留与语言无关的纯约束）。
fn title_instructions() -> String {
    format!(
        "Generate a concise, single-line task title of at most {TITLE_MAX_CHARS} characters \
         and under five words where possible. Start with an imperative verb. \
         Capitalize only the first word unless the user's language, proper nouns, \
         acronyms, or code terms require otherwise. Preserve ticket references exactly. \
         Write in the user's language. Do not use quotes, markdown, or trailing punctuation. \
         Do not answer the request."
    )
}

/// 首问截断到字节预算内（按 UTF-8 字符边界，不切半个字符）。
fn truncate_input(user_message: &str, max_bytes: usize) -> String {
    let trimmed = user_message.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    trimmed
        .char_indices()
        .take_while(|(index, ch)| index + ch.len_utf8() <= max_bytes)
        .map(|(_, ch)| ch)
        .collect()
}

/// 直连请求体：一次非流式、不带任何 `tools`、不深度思考（`reasoning.effort=minimal`）。
/// `max_output_tokens` 给足余量：部分模型固有 reasoning 会先吃掉一部分预算（实测约 250 tokens），
/// 给小了会被 `incomplete_details=max_output_tokens` 截断而拿不到正文。
fn build_title_body(model: &str, user_message: &str) -> Value {
    json!({
        "model": model,
        "instructions": title_instructions(),
        "input": user_message,
        "stream": false,
        "reasoning": { "effort": "minimal" },
        "max_output_tokens": 1024,
    })
}

/// 从非流式 Responses 响应里取标题文本：只认 `output[]` 中 message 的 `output_text`，
/// reasoning 等其它 item 一律忽略；被截断时只有 reasoning、没有 message → `None`。
fn extract_response_text(value: &Value) -> Option<String> {
    let output = value.get("output")?.as_array()?;
    for item in output {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(content) = item.get("content").and_then(Value::as_array) else {
            continue;
        };
        let mut text = String::new();
        for part in content {
            if part.get("type").and_then(Value::as_str) == Some("output_text") {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    text.push_str(t);
                }
            }
        }
        if !text.trim().is_empty() {
            return Some(text);
        }
    }
    None
}

/// 直连端点：完整 URL 与 `Authorization` 头值（`None` = 不带鉴权，本地模型用）；
/// `extra_headers` 只在 gildata 时填追踪/静态头，自定义 provider 为空（与主对话同口径）。
struct TitleEndpoint {
    url: String,
    authorization: Option<String>,
    extra_headers: Vec<(&'static str, String)>,
}

/// env 头值（空白视为未设）；对齐 core `build_header_map` 的 env 优先口径。
fn env_header_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// gildata 追踪头组装（镜像 core `add_gildata_tracking_headers` + `build_header_map`）：
/// - `x-session-id`：会话恒定（根 thread / sessionId）；
/// - `x-question-id` / `X-Root-Question-Id`：触发轮 turn id（无则整组不发，core 同语义；
///   标题只对主/定时根线程发，root 回退本轮，与 core `root??turn` 一致）；
/// - `x-query-id` / `x-batch-id`：本次调用一次性 uuid（两头同值）；
/// - `x-model-flag` / `x-agent-id` / `x-module-id`：常量；
/// - `x-tenant-id` / `x-user-id`：env 覆写 > 会话（调用方已按优先级传入）；
/// - `x-chat-type=cron`：仅定时触发链（core 仅 `turn_trigger=cron` 时注入）。
fn gildata_title_headers(
    session_id: &str,
    tracking: &TitleTrackingContext,
    tenant_id: &str,
    user_id: &str,
) -> Vec<(&'static str, String)> {
    let mut headers: Vec<(&'static str, String)> = Vec::new();
    let mut push = |name: &'static str, value: &str| {
        let value = value.trim();
        if !value.is_empty() {
            headers.push((name, value.to_string()));
        }
    };
    push("x-session-id", session_id);
    if let Some(turn_id) = tracking
        .turn_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        push("x-question-id", turn_id);
        push("X-Root-Question-Id", turn_id);
    }
    let query_id = uuid::Uuid::new_v4().to_string();
    push("x-query-id", &query_id);
    push("x-batch-id", &query_id);
    push("x-model-flag", GILDATA_TITLE_MODEL_FLAG);
    push("x-agent-id", GILDATA_TITLE_AGENT_ID);
    push("x-module-id", GILDATA_TITLE_MODULE_ID);
    push("x-tenant-id", tenant_id);
    push("x-user-id", user_id);
    if tracking.cron {
        push("x-chat-type", "cron");
    }
    headers
}

fn responses_url(base: &str) -> String {
    format!("{}/responses", base.trim_end_matches('/'))
}

fn bearer_header(token: &str) -> Option<String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(format!("Bearer {trimmed}"))
    }
}

/// 归一化模型返回：剥引号 → 压空白 → 去尾标点 → 截断。
///
/// 输入可以是结构化输出的 JSON（`{"title": "..."}`），也可以是裸文本（模型未遵守 schema 时）。
pub fn normalize_title(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let candidate = if trimmed.starts_with('{') {
        serde_json::from_str::<Value>(trimmed)
            .ok()
            .and_then(|v| v.get("title").and_then(Value::as_str).map(str::to_string))?
    } else {
        trimmed.to_string()
    };
    let normalized = candidate
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '“' | '”' | '‘' | '’'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', '?', '!', '。', '？', '！'])
        .trim()
        .to_string();
    if normalized.is_empty() {
        return None;
    }
    Some(normalized.chars().take(TITLE_MAX_CHARS).collect())
}

/// 首问是否值得调模型（按字符数，非字节数）。
pub fn needs_generated_title(user_message: &str, min_chars: usize) -> bool {
    user_message.trim().chars().count() > min_chars
}

/// 把 composer 结构化标签还原成人类可读文本（对 `composerTags.ts:stripComposerTags`）。
///
/// 输入框把技能/文件/专家序列化成 `[skill key=".." name=".." meta="{...}"/]`，
/// 这段文本会原样进 `preview`。不剥离的话，960 字节 prompt 预算大半被 meta JSON 吃掉，
/// 模型只看到一堆属性而不是用户真正问的话。
///
/// 只做一层：找到 `[skill|file|expert ... /]` 片段，取其中的 `name`（回退 `path`/`key`/`id`），
/// 替换为 `@name`；其余文本原样保留。
pub fn strip_composer_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // 只在遇到可能的标签起始时尝试匹配：[skill / [file / [expert
        let kind_len = if bytes[i] == b'[' {
            tag_kind_len(&text[i..])
        } else {
            None
        };
        if let Some(kind_len) = kind_len {
            let body_start = i + kind_len;
            if let Some(close_rel) = text[body_start..].find("/]") {
                let close = body_start + close_rel;
                let attrs = &text[body_start..close];
                let name = attr_value(attrs, "name")
                    .or_else(|| attr_value(attrs, "path"))
                    .or_else(|| attr_value(attrs, "key"))
                    .or_else(|| attr_value(attrs, "id"));
                if let Some(name) = name.filter(|n| !n.is_empty()) {
                    out.push('@');
                    out.push_str(&name);
                }
                i = close + 2;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or('\u{0}');
        out.push(if ch == '\u{00A0}' { ' ' } else { ch });
        i += ch.len_utf8();
    }
    out
}

/// 若 `s` 以 `[skill` / `[file` / `[expert` + 边界开头，返回该前缀长度。
fn tag_kind_len(s: &str) -> Option<usize> {
    for kind in ["[skill", "[file", "[expert"] {
        let Some(rest) = s.strip_prefix(kind) else {
            continue;
        };
        let mut chars = rest.chars();
        let boundary = match chars.next() {
            None => true,
            Some(ch) => ch.is_whitespace() || ch == '/',
        };
        if boundary {
            return Some(kind.len());
        }
    }
    None
}

/// 从属性串里取 `key="value"`（value 支持 `\"` 转义，够 composer 序列化用）。
fn attr_value(attrs: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let mut value = String::new();
    let mut chars = attrs[start..].chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(escaped) = chars.next() {
                    value.push(escaped);
                }
            }
            '"' => return Some(value),
            other => value.push(other),
        }
    }
    None
}

/// 生成标题所需的目标 thread 信息（`thread/read` 抽取）。
#[derive(Debug, Clone)]
pub struct TargetThread {
    pub id: String,
    /// 会话树共享 session id（`x-session-id` 取值，与 core `metadata.session_id` 同源）。
    pub session_id: Option<String>,
    pub name: Option<String>,
    /// 首问原文（不传显式文本时用它做阈值判断与 prompt 输入）。
    pub preview: Option<String>,
    pub model: Option<String>,
    pub model_provider: Option<String>,
}

impl TargetThread {
    /// 从 `thread/read` 的 `result.thread` 解析（camelCase 线形）。
    pub fn from_read_result(result: &Value) -> Option<Self> {
        let thread = result.get("thread")?;
        let id = thread.get("id").and_then(Value::as_str)?.to_string();
        let non_empty = |v: Option<&Value>| {
            v.and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            id,
            session_id: non_empty(thread.get("sessionId")),
            name: non_empty(thread.get("name")),
            preview: non_empty(thread.get("preview")),
            model: non_empty(thread.get("model")),
            model_provider: non_empty(thread.get("modelProvider")),
        })
    }
}

/// 读取目标 thread 的元信息（`thread/read` 薄封装，供 handler 复用连接）。
pub async fn read_target(conn: &mut UpstreamConn, thread_id: &str) -> Result<TargetThread, String> {
    let result = conn
        .request(
            "thread/read",
            json!({ "threadId": thread_id, "includeTurns": false }),
        )
        .await?;
    TargetThread::from_read_result(&result).ok_or_else(|| "thread/read: missing thread".to_string())
}

/// 从请求体里取触发轮 turn id（`{ "turnId": "..." }`，可缺省；仅供 gildata 追踪头对齐）。
pub fn turn_id_from_body(body: Option<&Value>) -> Option<String> {
    body?
        .get("turnId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 从请求体里取首问文本（`{ "text": "..." }`，可缺省）。
pub fn user_message_from_body(body: Option<&Value>) -> Option<String> {
    body?
        .get("text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `POST /api/threads/{id}/title`。
///
/// 请求体可选 `{ "text": "<首问原文>", "turnId": "<触发轮 id>" }`；`text` 不给则从
/// `thread/read` 的 `preview` 取（`preview` 就是首问原文，见
/// `thread-store/src/local/read_thread.rs`）；`turnId` 仅用于 gildata 追踪头
/// （`x-question-id`/`X-Root-Question-Id`）与主对话对齐，缺省整组不发。
/// 语义是**一次性尝试**：
/// - 200 `{"status":"applied","title":"..."}`：已落库；
/// - 200 `{"status":"skipped_short"|"skipped_named"|"skipped_busy"|"skipped_inflight"}`：按规则跳过；
/// - 502：上游不可用或生成失败（前端静默忽略，标题回落首问原文）。
///
/// 不阻塞用户：前端 fire-and-forget 调用，标题落库时靠 `thread/name/updated`（或下次列表拉取）刷新。
pub async fn generate_thread_title(
    State(s): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    body: Option<Json<Value>>,
) -> impl IntoResponse {
    if s.auth.check(&headers).is_err() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    let explicit_text = user_message_from_body(body.as_ref().map(|Json(v)| v));
    let tracking = TitleTrackingContext {
        turn_id: turn_id_from_body(body.as_ref().map(|Json(v)| v)),
        cron: false,
    };

    let result = s
        .titles
        .generate(
            &s.upstream_ws,
            &thread_id,
            explicit_text.as_deref(),
            TITLE_MIN_CHARS,
            None,
            tracking,
        )
        .await;
    match result {
        Ok(outcome) => {
            let mut payload = serde_json::json!({ "status": outcome.as_str() });
            if let TitleOutcome::Applied(title) = &outcome {
                payload["title"] = serde_json::json!(title);
            }
            Json(payload).into_response()
        }
        Err(err) => {
            tracing::warn!("thread title generation failed for {thread_id}: {err}");
            (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": err })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_question_skips_model() {
        assert!(!needs_generated_title("帮我看看这个", TITLE_MIN_CHARS));
        assert!(!needs_generated_title(
            &"字".repeat(TITLE_MIN_CHARS),
            TITLE_MIN_CHARS
        ));
    }

    #[test]
    fn long_question_triggers_model() {
        assert!(needs_generated_title(
            &"字".repeat(TITLE_MIN_CHARS + 1),
            TITLE_MIN_CHARS
        ));
    }

    #[test]
    fn char_count_not_byte_count() {
        // 30 个汉字 = 90 字节，但字符数只有 30 → 不触发（阈值按字数）。
        let msg = "字".repeat(TITLE_MIN_CHARS);
        assert_eq!(msg.len(), TITLE_MIN_CHARS * 3);
        assert!(!needs_generated_title(&msg, TITLE_MIN_CHARS));
    }

    #[test]
    fn normalize_strips_quotes_and_trailing_punctuation() {
        assert_eq!(
            normalize_title("  \"Fix the login form.\"  ").as_deref(),
            Some("Fix the login form")
        );
        assert_eq!(
            normalize_title("“修复登录表单？”").as_deref(),
            Some("修复登录表单")
        );
    }

    #[test]
    fn normalize_reads_structured_payload() {
        assert_eq!(
            normalize_title(r#"{"title":"Add retry to upload"}"#).as_deref(),
            Some("Add retry to upload")
        );
        assert_eq!(
            normalize_title(r#"{"other":"x"}"#).as_deref(),
            None,
            "缺少 title 字段应视为无效"
        );
    }

    #[test]
    fn normalize_caps_length() {
        let long = "a".repeat(TITLE_MAX_CHARS + 20);
        let out = normalize_title(&long).expect("title");
        assert_eq!(out.chars().count(), TITLE_MAX_CHARS);
    }

    #[test]
    fn normalize_rejects_empty() {
        assert_eq!(normalize_title("   ").as_deref(), None);
        assert_eq!(normalize_title("\"\"\"\"").as_deref(), None);
    }

    #[test]
    fn input_truncates_on_char_boundary() {
        let msg = "汉".repeat(2000);
        let out = truncate_input(&msg, TITLE_INPUT_MAX_BYTES);
        assert!(
            out.len() <= TITLE_INPUT_MAX_BYTES,
            "input 超预算: {}",
            out.len()
        );
        // 截断后仍是完整 UTF-8（String 天然保证），且没切半个汉字。
        assert!(out.chars().all(|c| c == '汉'));
    }

    #[test]
    fn parses_target_thread_camel_case() {
        let result = json!({
            "thread": {
                "id": "t1",
                "sessionId": "root-1",
                "name": "  ",
                "preview": "帮我分析一下这个季度的行业景气度",
                "model": "qwen3.8-flash",
                "modelProvider": "gildata",
                "cwd": "E:/ws",
            }
        });
        let t = TargetThread::from_read_result(&result).expect("thread");
        assert_eq!(t.id, "t1");
        assert_eq!(
            t.session_id.as_deref(),
            Some("root-1"),
            "x-session-id 同源取值"
        );
        assert_eq!(t.name, None, "空白名字应按未命名处理");
        assert_eq!(
            t.preview.as_deref(),
            Some("帮我分析一下这个季度的行业景气度"),
            "preview 是首问原文，缺省文本时作为标题输入"
        );
        assert_eq!(t.model.as_deref(), Some("qwen3.8-flash"));
        assert_eq!(t.model_provider.as_deref(), Some("gildata"));
    }

    #[test]
    fn title_body_is_one_shot_without_tools() {
        let body = build_title_body("some-model", "帮我分析一下这个季度的行业景气度");
        assert_eq!(body.get("stream"), Some(&json!(false)), "必须非流式");
        assert!(body.get("tools").is_none(), "标题请求绝不带工具面");
        assert_eq!(body["reasoning"]["effort"], json!("minimal"));
        assert_eq!(body["model"], json!("some-model"));
        assert_eq!(body["input"], json!("帮我分析一下这个季度的行业景气度"));
        assert!(body["instructions"]
            .as_str()
            .is_some_and(|s| s.contains("title")));
    }

    #[test]
    fn extract_response_text_skips_reasoning() {
        let value = json!({
            "output": [
                { "type": "reasoning", "content": [{ "type": "reasoning_text", "text": "思考过程" }] },
                { "type": "message", "content": [{ "type": "output_text", "text": "2025年光伏装机排名" }] }
            ]
        });
        assert_eq!(
            extract_response_text(&value).as_deref(),
            Some("2025年光伏装机排名")
        );
        // 截断响应只有 reasoning、没有 message → 无标题文本（走静默降级）。
        let truncated = json!({
            "incomplete_details": { "reason": "max_output_tokens" },
            "output": [{ "type": "reasoning", "content": [] }]
        });
        assert_eq!(extract_response_text(&truncated), None);
    }

    #[test]
    fn body_text_is_trimmed() {
        assert_eq!(
            user_message_from_body(Some(&json!({ "text": "  hi  " }))).as_deref(),
            Some("hi")
        );
        assert_eq!(
            user_message_from_body(Some(&json!({ "text": "   " }))),
            None
        );
        assert_eq!(user_message_from_body(Some(&json!({}))), None);
        assert_eq!(user_message_from_body(None), None, "缺省 body 不应报错");
    }

    #[test]
    fn gildata_headers_align_with_main_turn() {
        let tracking = TitleTrackingContext {
            turn_id: Some("turn-9".to_string()),
            cron: false,
        };
        let headers = gildata_title_headers("root-1", &tracking, "ten-1", "user-1");
        let get = |name: &str| {
            headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("x-session-id"), Some("root-1"));
        assert_eq!(get("x-question-id"), Some("turn-9"));
        assert_eq!(get("X-Root-Question-Id"), Some("turn-9"), "root 回退本轮");
        assert_eq!(get("x-query-id"), get("x-batch-id"), "query/batch 同值");
        assert!(get("x-query-id").is_some_and(|v| !v.is_empty()));
        assert_eq!(get("x-model-flag"), Some("Manual"));
        assert_eq!(get("x-agent-id"), Some("gildata-claw"));
        assert_eq!(get("x-module-id"), Some("claw"));
        assert_eq!(get("x-tenant-id"), Some("ten-1"));
        assert_eq!(get("x-user-id"), Some("user-1"));
        assert_eq!(get("x-chat-type"), None, "非 cron 不发 chat-type");

        // 无 turn_id：question/root 整组不发（core 同语义），其余头照常。
        let no_turn = gildata_title_headers("root-1", &TitleTrackingContext::default(), "", "");
        assert!(no_turn
            .iter()
            .all(|(n, _)| !n.eq_ignore_ascii_case("x-question-id")));
        assert!(no_turn
            .iter()
            .all(|(n, _)| !n.eq_ignore_ascii_case("X-Root-Question-Id")));
        assert!(no_turn
            .iter()
            .all(|(n, _)| !n.eq_ignore_ascii_case("x-tenant-id")));

        // cron 触发：带 x-chat-type=cron，且每次 query id 不同。
        let cron_tracking = TitleTrackingContext {
            turn_id: Some("turn-9".to_string()),
            cron: true,
        };
        let cron_headers = gildata_title_headers("root-1", &cron_tracking, "", "");
        assert!(cron_headers
            .iter()
            .any(|(n, v)| n.eq_ignore_ascii_case("x-chat-type") && v == "cron"));
        let q1 = headers
            .iter()
            .find(|(n, _)| *n == "x-query-id")
            .map(|(_, v)| v.clone());
        let q2 = cron_headers
            .iter()
            .find(|(n, _)| *n == "x-query-id")
            .map(|(_, v)| v.clone());
        assert_ne!(q1, q2, "每次调用一次性 uuid");
    }

    #[test]
    fn body_turn_id_is_trimmed() {
        assert_eq!(
            turn_id_from_body(Some(&json!({ "turnId": "  t-1 " }))).as_deref(),
            Some("t-1")
        );
        assert_eq!(turn_id_from_body(Some(&json!({ "turnId": "  " }))), None);
        assert_eq!(turn_id_from_body(Some(&json!({}))), None);
        assert_eq!(turn_id_from_body(None), None);
    }

    #[test]
    fn strips_expert_tag_to_at_name() {
        let raw = "[expert id=\"wq-stock\" slug=\"wq-stock\" name=\"股票投资顾问专家\" meta=\"{\\\"a\\\":1}\"/]帮我看看这个专家能不能用";
        assert_eq!(
            strip_composer_tags(raw),
            "@股票投资顾问专家帮我看看这个专家能不能用"
        );
    }

    #[test]
    fn strips_skill_and_file_tags() {
        let raw =
            "[skill key=\"wq-sector\" name=\"行业速报\" meta=\"{\\\"k\\\":\\\"v\\\"}\"/] 出个报告";
        assert_eq!(strip_composer_tags(raw), "@行业速报 出个报告");
        // file 标签没有 name 时回退 path。
        let raw = "[file path=\"E:/ws/a.md\" meta=\"{}\"/] 看下这个";
        assert_eq!(strip_composer_tags(raw), "@E:/ws/a.md 看下这个");
    }

    #[test]
    fn keeps_plain_text_untouched() {
        assert_eq!(
            strip_composer_tags("普通问题，没有标签"),
            "普通问题，没有标签"
        );
        // 不是 composer 标签的方括号原样保留。
        assert_eq!(strip_composer_tags("[1,2,3] 数组"), "[1,2,3] 数组");
        assert_eq!(strip_composer_tags("[todo] 待办"), "[todo] 待办");
    }

    #[test]
    fn strip_makes_short_tagged_message_short() {
        // 带标签时 preview 很长，剥离后只剩短问题 → 不应触发模型。
        let raw = "[skill key=\"very-long-key\" name=\"x\" meta=\"{\\\"padding\\\":\\\"0123456789012345678901234567890123456789\\\"}\"/] 好";
        let stripped = strip_composer_tags(raw);
        assert!(!needs_generated_title(&stripped, TITLE_MIN_CHARS));
        assert!(
            needs_generated_title(raw, TITLE_MIN_CHARS),
            "原串够长，剥离后才短"
        );
    }
}
