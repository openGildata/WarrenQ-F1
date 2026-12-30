//! JY 单工具执行器（对齐源 `api.registerTool` 1297-1452 行）。
//!
//! - 入参 `query` 必填（空 → 报错文本，与源一致）；
//! - `JY-FinancedataAPI` 可选 `api_name`（有值则 `selected_apis=[{api_name}]`，无值直传 query）；
//! - `JY-StockMultipleFactorFilter` / `JY-FundMultipleFactorFilter` 带 `top_k:-1`（源 734/742 行全量语义）；
//! - 头与源一致：`x-module-id=claw` / `x-agent-id=gildata-claw` / `x-session-id` /
//!   `x-question-id=run_id(turn_id)` / `X-Root-Question-Id=root??run` / `X-Custom-Mcp`（非 gildata 为 1） /
//!   comp-agent 加 `AuthType: WarrenQ`；body 追加 `agent_id/session_id/query_id(run级)`；
//! - 超时 `clampToolTimeout` 只缩小不放大（源 1020-1028 行，缺省 48h-5s 上界）；
//! - 欠费 100019 强制提示；非 2xx / 网络 / 超时一律 `RespondToModel`（模型可感知的失败文本，
//!   附命中 endpoint 与上游原文），绝不用 `Fatal` 把整轮 turn 打断。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use codex_extension_api::ExtensionTurnItem;
use codex_extension_api::FunctionCallError;
use codex_extension_api::ToolCall;
use codex_extension_api::ToolExecutor;
use codex_extension_api::ToolName;
use codex_extension_api::ToolOutput;
use codex_extension_api::ToolSpec;
use codex_extension_items::ExtensionItem;
use codex_extension_items::jy_query::JyQueryItem;
use codex_tools::ResponsesApiTool;
use codex_tools::ToolExposure;
use codex_tools::parse_tool_input_schema;

use crate::auth::ResolvedAuth;
use crate::auth::authorization_for_path;
use crate::auth::resolve_auth;
use codex_utils_output_truncation::SpillBytesLookup;
use codex_utils_output_truncation::SpillExtraMeta;
use codex_utils_output_truncation::SpillKind;
use codex_utils_output_truncation::SpillLookup;
use codex_utils_output_truncation::SpillMeta;
use codex_utils_output_truncation::ToolOutputStore;

use crate::config::JyConfig;
use crate::defs::JyToolDef;
use crate::defs::JyToolKind;
use crate::defs::WEB_SEARCH_DEFAULT_AGENT_NAME;
use crate::defs::WEB_SEARCH_DEFAULT_COUNT;
use crate::defs::WEB_SEARCH_DEFAULT_REQUEST_TYPE;
use crate::defs::WEB_SEARCH_DEFAULT_TOOL_TYPE;
use crate::defs::WEB_SEARCH_USER_KEY;
use crate::output::JyOutput;
use crate::output::insufficient_balance_text;
use crate::output::is_insufficient_balance_response;
use crate::output::render_financial_response;
use crate::output::render_websearch_response;

#[derive(Clone, Default)]
pub(crate) struct JyRunState {
    /// `turn_id -> root_turn_id`（源 `capturedRootQuestionId`，`on_tool_start` 捕获；缺失回退 turn 本身）。
    roots: Arc<Mutex<HashMap<String, String>>>,
}

impl JyRunState {
    pub(crate) fn record_root(&self, turn_id: &str, root_turn_id: Option<&str>) {
        if turn_id.is_empty() {
            return;
        }
        if let Some(root) = root_turn_id.map(str::trim).filter(|v| !v.is_empty()) {
            let mut map = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
            map.insert(turn_id.to_string(), root.to_string());
        }
    }

    pub(crate) fn resolve_root(&self, turn_id: &str) -> String {
        let map = self.roots.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(turn_id)
            .cloned()
            .unwrap_or_else(|| turn_id.to_string())
    }
}

#[derive(Clone)]
pub(crate) struct JyTool {
    def: &'static JyToolDef,
    config: Arc<JyConfig>,
    session_id: String,
    run_state: Arc<JyRunState>,
    /// 当前线程模型 provider（源 `capturedModelProvider`，`gildata` 为主通道，其余 `X-Custom-Mcp:1`）。
    model_provider_id: String,
    /// 严格校验证书的 client（生产默认）。
    http: reqwest::Client,
    /// 跳过证书校验的 client（test 网关域名不覆盖，按实际基址动态选用）。
    http_insecure: reqwest::Client,
    /// 取数缓存（统一本地落盘 store；按对话隔离，`thread_id` 作 scope）。
    store: Arc<ToolOutputStore>,
    /// 当前对话（thread）id：缓存 scope。`ToolCall` 里没有 thread_id，
    /// 所以在这里由 `ToolContributor::tools` 传进来（`thread_store.level_id()`）。
    thread_id: String,
}

/// 一条已加载的 JY 表格缓存：索引 meta 加全量行列（Compute 执行面）。
struct JyTableEntry {
    meta: SpillMeta,
    header: Vec<String>,
    rows: Vec<Vec<String>>,
}

enum JyMetaLookup {
    Hit(SpillMeta),
    Expired(SpillMeta),
    Miss,
}

enum JyTableLookup {
    Hit(Box<JyTableEntry>),
    Expired,
    Miss,
}

fn json_string_vec(value: Option<&serde_json::Value>) -> Vec<String> {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn spill_trailer(meta: &SpillMeta) -> String {
    format!(
        "⟦已落盘 outputId={} kind={} bytes={} lines={}，用 view_tool_output(outputId) 分页看，命令收尾用 mode=tail ⟧",
        meta.output_id,
        meta.kind.as_str(),
        meta.bytes,
        meta.lines
    )
}

impl JyTool {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        def: &'static JyToolDef,
        config: Arc<JyConfig>,
        session_id: String,
        run_state: Arc<JyRunState>,
        model_provider_id: String,
        http: reqwest::Client,
        http_insecure: reqwest::Client,
        store: Arc<ToolOutputStore>,
        thread_id: String,
    ) -> Self {
        Self {
            def,
            config,
            session_id,
            run_state,
            model_provider_id,
            http,
            http_insecure,
            store,
            thread_id,
        }
    }

    /// 是否自定义模型（源 `capturedModelProvider !== 'gildata'`，缺失按主通道 false）。
    fn is_custom_model(&self) -> bool {
        let v = self.model_provider_id.trim();
        !v.is_empty() && v != "gildata"
    }

    /// 把一张结构化表写入统一 store（payload 内嵌自身 cacheId），并落 TSV 伴生件。
    fn put_jy_table(
        &self,
        tool: String,
        query: String,
        header: Vec<String>,
        rows: Vec<Vec<String>>,
        ttl_minutes: Option<u64>,
        parent_cache_id: Option<String>,
    ) -> Option<JyTableEntry> {
        let row_count = u64::try_from(rows.len()).unwrap_or(u64::MAX);
        let cols = u64::try_from(header.len()).unwrap_or(u64::MAX);
        let extra = SpillExtraMeta {
            parent_cache_id,
            query: Some(query.clone()),
            rows: Some(row_count),
            cols: Some(cols),
            columns: header.clone(),
        };
        let payload_header = header.clone();
        let payload_rows = rows.clone();
        let payload_tool = tool.clone();
        let payload_query = query;
        let payload_columns = header.clone();
        let meta = match self.store.put_generated_with_extra(
            &self.thread_id,
            SpillKind::JyTable,
            Some(tool),
            None,
            ttl_minutes,
            extra,
            |output_id| {
                serde_json::json!({
                    "header": payload_header,
                    "rows": payload_rows,
                    "meta": {
                        "cacheId": output_id,
                        "tool": payload_tool,
                        "query": payload_query,
                        "rowCount": row_count,
                        "columns": payload_columns,
                    },
                })
                .to_string()
                .into_bytes()
            },
        ) {
            Ok(meta) => meta,
            Err(err) => {
                tracing::warn!(error = %err, "failed to spill JY table cache");
                return None;
            }
        };
        if meta.truncated {
            // 表格 JSON 被单输出上限截断会损坏结构：宁可不建缓存（调用方走文本件兜底）。
            tracing::warn!("JY table payload exceeded spill cap; skipping table cache");
            let _ = self.store.delete(&self.thread_id, Some(&meta.output_id));
            return None;
        }
        let tsv_path = self.store.tsv_sidecar_path(&self.thread_id, &meta);
        if let Err(err) = std::fs::write(&tsv_path, crate::coderun::tsv(&header, &rows)) {
            tracing::warn!(error = %err, "failed to write JY table TSV sidecar");
        }
        Some(JyTableEntry { meta, header, rows })
    }

    /// 把一段完整渲染文本写入统一 store（无表文本 / Compute 完整 stdout）。
    fn put_jy_text(
        &self,
        tool: &str,
        query: &str,
        text: &str,
        ttl_minutes: Option<u64>,
    ) -> Option<SpillMeta> {
        match self.store.put_bytes_with_extra(
            &self.thread_id,
            SpillKind::Text,
            Some(tool.to_string()),
            None,
            text.as_bytes(),
            ttl_minutes,
            SpillExtraMeta {
                query: Some(query.to_string()),
                ..Default::default()
            },
        ) {
            Ok(meta) => Some(meta),
            Err(err) => {
                tracing::warn!(error = %err, "failed to spill JY text output");
                None
            }
        }
    }

    /// 当前对话的 JY 表格索引（新→旧；store.list 已排序，过滤到结构化表）。
    fn jy_table_metas(&self, include_expired: bool) -> Vec<SpillMeta> {
        self.store
            .list(&self.thread_id, include_expired)
            .unwrap_or_default()
            .into_iter()
            .filter(|meta| meta.kind == SpillKind::JyTable)
            .collect()
    }

    fn jy_meta_lookup(&self, cache_id: &str) -> Result<JyMetaLookup, String> {
        match self.store.get_meta(&self.thread_id, cache_id) {
            Ok(SpillLookup::Hit(meta)) if meta.kind == SpillKind::JyTable => {
                Ok(JyMetaLookup::Hit(meta))
            }
            Ok(SpillLookup::Expired(meta)) if meta.kind == SpillKind::JyTable => {
                Ok(JyMetaLookup::Expired(meta))
            }
            Ok(_) => Ok(JyMetaLookup::Miss),
            Err(err) => Err(err.to_string()),
        }
    }

    fn get_jy_table(&self, cache_id: &str) -> Result<JyTableLookup, String> {
        match self.store.lookup_bytes(&self.thread_id, cache_id) {
            Ok(SpillBytesLookup::Hit(spilled)) if spilled.meta.kind == SpillKind::JyTable => {
                let value: serde_json::Value = serde_json::from_slice(&spilled.bytes)
                    .map_err(|err| format!("缓存 {cache_id} 数据损坏：{err}"))?;
                let header = json_string_vec(value.get("header"));
                let header = if header.is_empty() {
                    spilled.meta.columns.clone()
                } else {
                    header
                };
                let rows = value
                    .get("rows")
                    .and_then(serde_json::Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .map(|row| {
                                row.as_array()
                                    .map(|cells| {
                                        cells
                                            .iter()
                                            .map(|cell| {
                                                cell.as_str()
                                                    .map(ToString::to_string)
                                                    .unwrap_or_else(|| cell.to_string())
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(JyTableLookup::Hit(Box::new(JyTableEntry {
                    meta: spilled.meta,
                    header,
                    rows,
                })))
            }
            Ok(SpillBytesLookup::Hit(_)) => Ok(JyTableLookup::Miss),
            Ok(SpillBytesLookup::Expired(_)) => Ok(JyTableLookup::Expired),
            Ok(SpillBytesLookup::Miss) => Ok(JyTableLookup::Miss),
            Err(err) => Err(err.to_string()),
        }
    }

    fn last_jy_cache_id(&self) -> Option<String> {
        self.jy_table_metas(false)
            .into_iter()
            .next()
            .map(|meta| meta.output_id)
    }

    fn delete_jy_cache(&self, cache_id: Option<&str>) -> usize {
        match cache_id {
            Some(cache_id) => match self.jy_meta_lookup(cache_id) {
                Ok(JyMetaLookup::Hit(_)) | Ok(JyMetaLookup::Expired(_)) => self
                    .store
                    .delete(&self.thread_id, Some(cache_id))
                    .unwrap_or(0),
                _ => 0,
            },
            None => {
                let now = codex_utils_output_truncation::now_ms();
                self.jy_table_metas(true)
                    .into_iter()
                    .filter(|meta| meta.is_expired(now))
                    .filter_map(|meta| {
                        self.store
                            .delete(&self.thread_id, Some(&meta.output_id))
                            .ok()
                    })
                    .sum()
            }
        }
    }

    fn parameters_for_def(def: &JyToolDef) -> serde_json::Value {
        if matches!(def.kind, JyToolKind::Compute) {
            return compute_parameters();
        }
        let mut schema = if def.name == "JY-FinancedataAPI" {
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string", "description": "Natural language query." },
                    "api_name": { "type": "string", "description": "Optional API name to target a specific endpoint." }
                },
                "required": ["query"]
            })
        } else if matches!(def.kind, JyToolKind::WebSearch) {
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string", "description": "Natural language query." },
                    "count": { "type": "number", "description": "Number of results to return (default: 5)." },
                    "tool_type": { "type": "string", "description": "Search tool type (default: \"aliyun\")." },
                    "agent_id": { "type": "string", "description": "Optional agent ID override." },
                    "agent_name": { "type": "string", "description": "Optional agent name override." },
                    "request_type": { "type": "string", "description": "Optional request type override." }
                },
                "required": ["query"]
            })
        } else {
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "query": { "type": "string", "description": "Natural language query." }
                },
                "required": ["query"]
            })
        };
        add_cache_params(&mut schema);
        schema
    }

    async fn handle_call(
        &self,
        call: ToolCall<'_>,
    ) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        // 本地计算工具：不 resolve_auth、不发上游，单独走一条分支。
        if matches!(self.def.kind, JyToolKind::Compute) {
            return self.handle_compute(call).await;
        }
        let args_text = call
            .function_arguments()
            .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?;
        let args: serde_json::Value = if args_text.trim().is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(args_text)
                .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?
        };
        let query = args
            .get("query")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let api_name = args
            .get("api_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        // 先发 started 再校验：无 query/无 url/无 token 也能在前端看到 inProgress→failed 气泡。
        let url_opt = self.config.url_for_path(self.def.path);
        let emit_url = url_opt.clone().unwrap_or_else(|| self.def.path.to_string());
        let started_at = std::time::Instant::now();
        self.emit_started_item(&call, &query, &emit_url).await;

        if query.is_empty() {
            return Err(self
                .fail(
                    &call,
                    &query,
                    &emit_url,
                    started_at,
                    "missing query",
                    "query is required for this tool.",
                )
                .await);
        }
        let Some(ResolvedAuth {
            token,
            base_url: bridge_base,
            ..
        }) = resolve_auth(&self.http, &self.config).await
        else {
            let base_url = self.config.base_url.as_str();
            let comp_agent = self.config.comp_agent_base_url.as_str();
            let hint = format!(
                "log in again to sync server memory (POST /api/gildata/session), or set GILDATA_AUTH_TOKEN / JY_CLIENT_ID+JY_CLIENT_SECRET; check PORT/CODEX_WEB_SERVER_URL and GET /internal/gildata/token. base_url={base_url} comp_agent={comp_agent}",
            );
            return Err(self
                .fail(
                    &call,
                    &query,
                    &emit_url,
                    started_at,
                    "no auth token found",
                    &hint,
                )
                .await);
        };

        // 基址与 token 同源：桥接带回 web-server 的上游基址，env 未显式配置时采纳它，
        // 避免 app-server 侧没配 GILDATA_BASE_URL 就回退生产、拿 test token 打生产 401。
        let effective = self.config.with_bridge_base(bridge_base.as_deref());
        let Some(url) = effective.url_for_path(self.def.path) else {
            return Err(self
                .fail(
                    &call,
                    &query,
                    &emit_url,
                    started_at,
                    "no upstream base url",
                    "no upstream base url configured for this path (check GILDATA_BASE_URL / GILDATA_COMP_AGENT_BASE_URL).",
                )
                .await);
        };
        // 按实际生效基址选 client：test 网关证书域名不覆盖，必须跳过校验。
        let http = if effective.insecure_tls {
            &self.http_insecure
        } else {
            &self.http
        };

        let is_comp_agent = JyConfig::is_comp_agent_path(self.def.path);
        let authorization = authorization_for_path(&token, self.def.path);
        // run 级：同轮并发共用 `turn_id`（源 `capturedRunId`），`root??run`（源 `capturedRoot??capturedRun`）。
        let run_id = call.turn_id.clone();
        let root_id = self.run_state.resolve_root(&run_id);
        let custom_mcp = if self.is_custom_model() { "1" } else { "0" };
        let body = build_request_body(
            self.def,
            &query,
            &api_name,
            &self.session_id,
            &run_id,
            &args,
            self.config.default_tool_type.as_str(),
        );

        // 请求按 attempt 重建（`RequestBuilder` 一次性），重试策略见 `JY_RETRY_ATTEMPTS`。
        let build_request = || {
            let mut request = http
                .post(url.clone())
                .header("Content-Type", "application/json")
                .header("Authorization", authorization.clone())
                .header("x-module-id", "claw")
                .header("x-agent-id", "gildata-claw")
                .header("x-session-id", self.session_id.clone())
                .header("x-question-id", run_id.clone())
                .header("X-Root-Question-Id", root_id.clone())
                .header("X-Custom-Mcp", custom_mcp)
                .timeout(effective.clamp_timeout());
            if is_comp_agent {
                request = request.header("AuthType", "WarrenQ");
            }
            request
        };

        // 统一 IO 日志（`log/io-requests-*.log`）：REQ 记录含完整 URL、请求头、请求体，
        // 与 web/model 三类请求同文件按时间交错。authorization 由 io-log 统一打码。
        let io_headers = [
            ("content-type", "application/json".to_string()),
            ("authorization", authorization.clone()),
            ("x-module-id", "claw".to_string()),
            ("x-agent-id", "gildata-claw".to_string()),
            ("x-session-id", self.session_id.clone()),
            ("x-question-id", run_id.clone()),
            ("x-root-question-id", root_id.clone()),
            ("x-custom-mcp", custom_mcp.to_string()),
            (
                "authtype",
                if is_comp_agent {
                    "WarrenQ".to_string()
                } else {
                    String::new()
                },
            ),
        ];
        let io_started = std::time::Instant::now();
        codex_utils_io_log::emit(
            codex_utils_io_log::IoLogRecord::new(
                codex_utils_io_log::Source::Jy,
                codex_utils_io_log::Phase::Req,
                "POST",
                url.as_str(),
            )
            .field("tool", self.def.name.to_string())
            .field("turn", run_id.clone())
            .field(
                "query",
                format!("\"{}\"", codex_utils_io_log::one_line(&query)),
            )
            .detail("url", url.as_str())
            .detail(
                "headers",
                codex_utils_io_log::redact_headers(
                    io_headers
                        .iter()
                        .map(|(name, value)| (*name, value.as_str())),
                ),
            )
            .detail("body", codex_utils_io_log::json_detail(&body)),
        );

        // P0-2：发送层重试（仅 transport / 5xx / 429；4xx 是确定性错误不重试）。
        // 失败文案带完整 source chain：reqwest 的 Display 只打 URL，真因（DNS/TLS/超时）在 source 里。
        let mut attempt: u32 = 0;
        let response = loop {
            attempt += 1;
            match build_request().json(&body).send().await {
                Ok(response)
                    if attempt <= JY_RETRY_ATTEMPTS && is_retryable_status(response.status()) =>
                {
                    tokio::time::sleep(retry_backoff(attempt)).await;
                }
                Ok(response) => break response,
                Err(err) if attempt <= JY_RETRY_ATTEMPTS && is_retryable_error(&err) => {
                    tokio::time::sleep(retry_backoff(attempt)).await;
                }
                Err(err) => {
                    let detail = truncate_err(&format_error_chain(&err));
                    emit_jy_io(
                        self.def.name,
                        &run_id,
                        &query,
                        &url,
                        codex_utils_io_log::Phase::Fail,
                        None,
                        io_started.elapsed().as_millis(),
                        Some(&detail),
                        None,
                        attempt,
                    );
                    return Err(self
                        .fail(&call, &query, &url, started_at, "request failed", &detail)
                        .await);
                }
            }
        };
        let status = response.status();
        let raw = match response.text().await {
            Ok(raw) => raw,
            Err(err) => {
                emit_jy_io(
                    self.def.name,
                    &run_id,
                    &query,
                    &url,
                    codex_utils_io_log::Phase::Fail,
                    Some(status.as_u16()),
                    io_started.elapsed().as_millis(),
                    Some(&truncate_err(&err.to_string())),
                    None,
                    attempt,
                );
                return Err(self
                    .fail(
                        &call,
                        &query,
                        &url,
                        started_at,
                        "response read failed",
                        &truncate_err(&err.to_string()),
                    )
                    .await);
            }
        };

        if is_insufficient_balance_response(&raw) {
            emit_jy_io(
                self.def.name,
                &run_id,
                &query,
                &url,
                codex_utils_io_log::Phase::Fail,
                Some(status.as_u16()),
                io_started.elapsed().as_millis(),
                Some("insufficient balance (100019)"),
                Some(&raw),
                attempt,
            );
            self.emit_completed_item(&call, &query, &url, started_at)
                .await;
            return Ok(Box::new(JyOutput::new(insufficient_balance_text(
                self.def.name,
            ))));
        }
        if !status.is_success() {
            let snippet: String = raw.chars().take(500).collect();
            let code = status.as_u16();
            // 401/403 多为 token 过期或 test token 打了生产网关，给模型可执行的重登指引。
            let detail = if code == 401 || code == 403 {
                format!(
                    "{snippet} | token invalid/expired or test token sent to prod gateway; re-login to sync server memory (POST /api/gildata/session); check GILDATA_BASE_URL vs login env"
                )
            } else {
                snippet
            };
            emit_jy_io(
                self.def.name,
                &run_id,
                &query,
                &url,
                codex_utils_io_log::Phase::Fail,
                Some(code),
                io_started.elapsed().as_millis(),
                Some(&detail),
                Some(&raw),
                attempt,
            );
            return Err(self
                .fail(
                    &call,
                    &query,
                    &url,
                    started_at,
                    &format!("HTTP {code}"),
                    &detail,
                )
                .await);
        }
        let parsed: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(parsed) => parsed,
            Err(err) => {
                emit_jy_io(
                    self.def.name,
                    &run_id,
                    &query,
                    &url,
                    codex_utils_io_log::Phase::Fail,
                    Some(status.as_u16()),
                    io_started.elapsed().as_millis(),
                    Some(&format!("returned non-JSON response: {err}")),
                    Some(&raw),
                    attempt,
                );
                return Err(self
                    .fail(
                        &call,
                        &query,
                        &url,
                        started_at,
                        "returned non-JSON response",
                        &truncate_err(&err.to_string()),
                    )
                    .await);
            }
        };
        emit_jy_io(
            self.def.name,
            &run_id,
            &query,
            &url,
            codex_utils_io_log::Phase::Done,
            Some(status.as_u16()),
            io_started.elapsed().as_millis(),
            None,
            Some(&raw),
            attempt,
        );
        // 源 `execute` 1407 行：整包 `parsed` 直传 `parseResponse`，由渲染函数自行找 `data/results`。
        // 此前提前解包 `data` 后再调金融渲染（其内部又找 `data`）必空，是 12 工具 `(无数据返回)` 主因。
        self.emit_completed_item(&call, &query, &url, started_at)
            .await;
        let table = crate::table::extract_tables(&parsed);
        let save_cache = !cache_disabled(&args);
        let is_web_search = matches!(self.def.kind, JyToolKind::WebSearch);
        let (mut text, preview) = render_query_body(
            &parsed,
            self.def.name,
            is_web_search,
            save_cache,
            table.as_ref(),
        );
        // 取数即缓存（默认开）：有表落结构化表并追加 cacheId 提示；预览/截断的
        // 全量渲染另存一份文本件，供 view_tool_output 分页直读。无表长文本只存文本件。
        let ttl_minutes = ttl_minutes_of(&args);
        let mut table_entry: Option<JyTableEntry> = None;
        if save_cache && let Some(table) = table.as_ref() {
            table_entry = self.put_jy_table(
                self.def.name.to_string(),
                query.clone(),
                table.header.clone(),
                table.rows.clone(),
                ttl_minutes,
                None,
            );
        }
        let mut text_spill: Option<SpillMeta> = None;
        if save_cache {
            let full_text = if is_web_search {
                render_websearch_response(&parsed)
            } else {
                render_financial_response(&parsed, self.def.name)
            };
            if preview.is_some() || full_text.len() > PREVIEW_BYTE_BUDGET {
                text_spill = self.put_jy_text(self.def.name, &query, &full_text, ttl_minutes);
            }
        }
        if let Some(entry) = table_entry.as_ref() {
            if let Some((shown, total)) = preview {
                text.push_str(&format!(
                    "\n\n（以上为预览：共 {total} 行，只显示前 {shown} 行。其余行与筛选/排序/聚合用 JY-Compute(cacheId=\"{id}\", code=\"...\") 取，别重查上游）",
                    id = entry.meta.output_id,
                ));
            }
            text.push_str(&cache_hint(&entry.meta));
            if let Some(spilled) = text_spill.as_ref() {
                text.push_str(&format!(
                    "\n\n完整渲染文本已落盘 {}，可用 view_tool_output 分页直接阅读。",
                    spill_trailer(spilled)
                ));
            }
        } else if save_cache && let Some(spilled) = text_spill.as_ref() {
            text = strip_cap_note(&text);
            text.push_str(&format!(
                "\n\n…（正文过长已截断；完整文本已落盘 {}，用 view_tool_output 分页看）",
                spill_trailer(spilled)
            ));
        }
        Ok(Box::new(JyOutput::new(text)))
    }

    /// `JY-Compute`：本地计算，不 resolve_auth、不发上游（`endpoint` 只用于前端气泡展示）。
    async fn handle_compute(
        &self,
        call: ToolCall<'_>,
    ) -> Result<Box<dyn ToolOutput>, FunctionCallError> {
        let args_text = call
            .function_arguments()
            .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?;
        let args: serde_json::Value = if args_text.trim().is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_str(args_text)
                .map_err(|err| FunctionCallError::RespondToModel(err.to_string()))?
        };
        let action = args
            .get("action")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("run")
            .to_ascii_lowercase();
        let label = format!("local:{action}");
        let started_at = std::time::Instant::now();
        self.emit_started_item(&call, &action, &label).await;

        let outcome = match action.as_str() {
            "cache_list" => Ok(self.compute_cache_list()),
            "cache_info" => self.compute_cache_info(&args),
            "cache_delete" => self.compute_cache_delete(&args),
            "run" => self.compute_run(&args).await,
            other => Err(format!(
                "unknown action \"{other}\"：可用 action=run | cache_list | cache_info | cache_delete"
            )),
        };
        match outcome {
            Ok(text) => {
                self.emit_completed_item(&call, &action, &label, started_at)
                    .await;
                Ok(Box::new(JyOutput::new(text)))
            }
            Err(detail) => {
                let reason = format!("compute failed: {detail}");
                self.emit_failed_item(&call, &action, &label, started_at, &reason)
                    .await;
                Err(FunctionCallError::RespondToModel(format!(
                    "JY-Compute(action={action}) failed: {detail}。可用 JY-Compute(action=\"cache_list\") 查看当前对话缓存；不要用编造数据代替真实结果。"
                )))
            }
        }
    }

    /// 当前对话缓存清单（含过期项，标 EXPIRED）。
    fn compute_cache_list(&self) -> String {
        let items = self.jy_table_metas(true);
        if items.is_empty() {
            return "当前对话暂无缓存。先调 JY-* 取数，结果会自动落缓存（30分钟有效）并把 cacheId 回给你。"
                .to_string();
        }
        let now = codex_utils_output_truncation::now_ms();
        let mut lines = vec![format!(
            "当前对话缓存 {} 条（写入时间倒序；30分钟 TTL、每对话最多 {} 条）：",
            items.len(),
            codex_utils_output_truncation::MAX_ENTRIES_PER_SCOPE
        )];
        for item in items {
            let state = if item.is_expired(now) {
                "EXPIRED".to_string()
            } else {
                format!("剩余{}分钟", item.remain_minutes(now))
            };
            let query: String = item
                .query
                .as_deref()
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect();
            lines.push(format!(
                "{id} | {tool} | {rows}行 | {cols}列 | {state} | query={query}",
                id = item.output_id,
                tool = item.tool.as_deref().unwrap_or_default(),
                rows = item.rows.unwrap_or(0),
                cols = item.cols.unwrap_or(item.columns.len() as u64),
            ));
        }
        lines.join("\n")
    }

    /// 单条缓存详情（列名 + 条数 + 剩余时间）。
    fn compute_cache_info(&self, args: &serde_json::Value) -> Result<String, String> {
        let cache_id = self.resolve_cache_id(args)?;
        let now = codex_utils_output_truncation::now_ms();
        match self.jy_meta_lookup(&cache_id)? {
            JyMetaLookup::Miss => Err(format!(
                "cacheId={cache_id} 不在当前对话（缓存按对话隔离；用 action=\"cache_list\" 看当前对话可用缓存，或重新调 JY-* 查询重建）"
            )),
            JyMetaLookup::Hit(entry) | JyMetaLookup::Expired(entry) => {
                let state = if entry.is_expired(now) {
                    "EXPIRED（已过期：请重新调 JY-* 查询）".to_string()
                } else {
                    format!("剩余{}分钟", entry.remain_minutes(now))
                };
                let query: String = entry
                    .query
                    .as_deref()
                    .unwrap_or_default()
                    .chars()
                    .take(200)
                    .collect();
                Ok(format!(
                    "cacheId={id} | tool={tool} | rows={rows} | cols={cols} | ttl={ttl}分钟 | {state} | query={query}\ncolumns: {columns}",
                    id = entry.output_id,
                    tool = entry.tool.as_deref().unwrap_or_default(),
                    rows = entry.rows.unwrap_or(0),
                    cols = entry.cols.unwrap_or(entry.columns.len() as u64),
                    ttl = entry.ttl_minutes,
                    columns = entry.columns.join(" | "),
                ))
            }
        }
    }

    /// 删缓存：带 `cacheId` 删单条（仅本对话），不带则清本对话过期项。
    fn compute_cache_delete(&self, args: &serde_json::Value) -> Result<String, String> {
        let explicit = args
            .get("cacheId")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match explicit {
            Some(cache_id) => {
                if self.delete_jy_cache(Some(cache_id)) == 1 {
                    Ok(format!("已删除当前对话的缓存 {cache_id}。"))
                } else {
                    Err(format!("cacheId={cache_id} 不在当前对话，未删除任何缓存"))
                }
            }
            None => {
                let removed = self.delete_jy_cache(None);
                Ok(format!(
                    "已清理当前对话的过期缓存 {removed} 条（未过期的不动；删指定条请带 cacheId）。"
                ))
            }
        }
    }

    /// `action=run`：读缓存 → 跑脚本 → 组装文本（stdout 即结果）。
    async fn compute_run(&self, args: &serde_json::Value) -> Result<String, String> {
        let cache_id = self.resolve_cache_id(args)?;
        let entry = match self.get_jy_table(&cache_id)? {
            JyTableLookup::Hit(entry) => entry,
            JyTableLookup::Expired => {
                return Err(format!(
                    "缓存 {cache_id} 已过期（30分钟 TTL）：请重新调 JY-* 查询，或用 action=\"cache_list\" 看当前对话还有哪些可用"
                ));
            }
            JyTableLookup::Miss => {
                return Err(format!(
                    "缓存 {cache_id} 不存在或不在当前对话（缓存按对话隔离）：用 action=\"cache_list\" 看当前对话的缓存"
                ));
            }
        };
        let code = args
            .get("code")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        if code.trim().is_empty() {
            return Err("action=run 需要 code（python/bash 脚本正文；python 里可直接用 HOT/ROWS/jy_col()/jy_num()）".to_string());
        }
        let lang = args
            .get("lang")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("python")
            .to_string();
        let timeout_secs = args
            .get("timeoutSec")
            .and_then(json_u64)
            .unwrap_or(crate::coderun::DEFAULT_TIMEOUT_SECS);
        let entry_tool = entry.meta.tool.clone().unwrap_or_default();
        let entry_query = entry.meta.query.clone().unwrap_or_default();
        let entry_row_count = entry.rows.len();
        let meta = serde_json::json!({
            "cacheId": entry.meta.output_id,
            "tool": entry_tool,
            "query": entry_query,
            "rowCount": entry_row_count,
            "columns": entry.header,
        });
        let source_json = self.store.data_path(&self.thread_id, &entry.meta);
        let source_tsv = self.store.tsv_sidecar_path(&self.thread_id, &entry.meta);
        if !source_tsv.exists() {
            let _ = std::fs::write(&source_tsv, crate::coderun::tsv(&entry.header, &entry.rows));
        }
        let source_tsv_ref = source_tsv.exists().then_some(source_tsv.as_path());
        let outcome = crate::coderun::run_code(crate::coderun::CodeInput {
            lang: &lang,
            code: &code,
            header: &entry.header,
            rows: &entry.rows,
            meta,
            timeout_secs,
            source_json: Some(&source_json),
            source_tsv: source_tsv_ref,
        })
        .await;

        let now = codex_utils_output_truncation::now_ms();
        let header_line = format!(
            "[JY-Compute:{lang}] cacheId={id} | source={tool} | rows={rows} | 剩余{remain}分钟 | 用时{ms}ms | query={query}",
            id = entry.meta.output_id,
            tool = entry_tool,
            rows = entry_row_count,
            remain = entry.meta.remain_minutes(now),
            ms = outcome.duration_ms,
            query = entry_query.chars().take(120).collect::<String>(),
        );

        if !outcome.ok {
            let detail = outcome
                .error
                .clone()
                .unwrap_or_else(|| "script failed".to_string());
            let mut msg = format!("{detail}\n退出码={:?}", outcome.exit_code);
            if !outcome.stderr.trim().is_empty() {
                msg.push_str(&format!("\n--- stderr ---\n{}", outcome.stderr));
            }
            if !outcome.stdout.trim().is_empty() {
                msg.push_str(&format!("\n--- stdout ---\n{}", outcome.stdout));
            }
            return Err(msg);
        }

        let mut text = header_line;
        if outcome.stdout.trim().is_empty() {
            text.push_str("\n--- stdout ---\n(空输出：脚本没有 print 任何内容)");
        } else {
            text.push_str("\n--- stdout ---\n");
            text.push_str(&outcome.stdout);
        }
        if outcome.truncated {
            match self.put_jy_text("JY-Compute", &entry_query, &outcome.full_stdout, None) {
                Some(spilled) => {
                    text.push_str(&format!(
                        "\n（stdout 超 20000 字节已截断；完整输出已落盘 {}，用 view_tool_output 分页看）",
                        spill_trailer(&spilled)
                    ));
                }
                None => {
                    text.push_str(
                        "\n（stdout 超 20000 字节已截断：请在脚本里先聚合、只 print 关键结果）",
                    );
                }
            }
        }
        // 可选：把 stdout 的 JSON 表再存一条新缓存（默认关，避免污染每对话 50 条配额）。
        if args.get("cacheSave").and_then(serde_json::Value::as_bool) == Some(true)
            && let Some(table) = crate::table::table_from_json(&outcome.stdout)
            && let Some(child) = self.put_jy_table(
                format!("{entry_tool}>compute"),
                entry_query.clone(),
                table.header,
                table.rows,
                ttl_minutes_of(args),
                Some(entry.meta.output_id.clone()),
            )
        {
            text.push_str(&format!(
                "\n新缓存 cacheId={id} | parent={parent} | rows={rows}（cacheSave=true）",
                id = child.meta.output_id,
                parent = entry.meta.output_id,
                rows = child.rows.len(),
            ));
        }
        Ok(text)
    }

    /// `cacheId` 显式传入优先；省略时回退到当前对话最近一条未过期缓存。
    fn resolve_cache_id(&self, args: &serde_json::Value) -> Result<String, String> {
        let explicit = args
            .get("cacheId")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        match explicit {
            Some(cache_id) => Ok(cache_id.to_string()),
            None => self.last_jy_cache_id().ok_or_else(|| {
                "缺 cacheId，且当前对话没有可用缓存（先调 JY-* 取数；用 action=\"cache_list\" 自查）"
                    .to_string()
            }),
        }
    }

    async fn emit_started_item(&self, call: &ToolCall<'_>, query: &str, url: &str) {
        let _ = call
            .turn_item_emitter
            .emit_started(self.turn_item(call, query, url, "inProgress", None, None))
            .await;
    }

    async fn emit_completed_item(
        &self,
        call: &ToolCall<'_>,
        query: &str,
        url: &str,
        started_at: std::time::Instant,
    ) {
        let duration_ms = u64::try_from(started_at.elapsed().as_millis()).ok();
        let _ = call
            .turn_item_emitter
            .emit_completed(self.turn_item(call, query, url, "completed", None, duration_ms))
            .await;
    }

    async fn emit_failed_item(
        &self,
        call: &ToolCall<'_>,
        query: &str,
        url: &str,
        started_at: std::time::Instant,
        reason: &str,
    ) {
        let duration_ms = u64::try_from(started_at.elapsed().as_millis()).ok();
        let _ = call
            .turn_item_emitter
            .emit_completed(self.turn_item(
                call,
                query,
                url,
                "failed",
                Some(reason.to_string()),
                duration_ms,
            ))
            .await;
    }

    fn turn_item(
        &self,
        call: &ToolCall<'_>,
        query: &str,
        url: &str,
        status: &str,
        error: Option<String>,
        duration_ms: Option<u64>,
    ) -> ExtensionTurnItem {
        ExtensionTurnItem {
            item: ExtensionItem::JyQuery(JyQueryItem {
                id: call.call_id.clone(),
                tool: self.def.name.to_string(),
                query: query.to_string(),
                status: status.to_string(),
                endpoint: Some(url.to_string()),
                error,
                duration_ms,
            }),
            legacy_events: Vec::new(),
        }
    }

    /// Emits the failed visible item and returns the model-visible error.
    async fn fail(
        &self,
        call: &ToolCall<'_>,
        query: &str,
        url: &str,
        started_at: std::time::Instant,
        kind: &str,
        detail: &str,
    ) -> FunctionCallError {
        let reason = format!("{kind}: {detail}");
        self.emit_failed_item(call, query, url, started_at, &reason)
            .await;
        FunctionCallError::RespondToModel(upstream_failure_to_model(
            self.def.name,
            url,
            kind,
            detail,
        ))
    }
}

/// 统一 IO 日志收尾记录（JY 工具通用）：summary + url/error/body 明细。
///
/// - `phase=Done` 带状态码、耗时与上游响应体；
/// - `phase=Fail` 带状态码（可能为空）、耗时、错误文案与上游响应体（若有）。
#[allow(clippy::too_many_arguments)]
fn emit_jy_io(
    tool: &str,
    run_id: &str,
    query: &str,
    url: &str,
    phase: codex_utils_io_log::Phase,
    status: Option<u16>,
    latency_ms: u128,
    error: Option<&str>,
    response_body: Option<&str>,
    attempts: u32,
) {
    let mut record =
        codex_utils_io_log::IoLogRecord::new(codex_utils_io_log::Source::Jy, phase, "POST", url)
            .latency(latency_ms)
            .field("tool", tool.to_string())
            .field("turn", run_id.to_string())
            // 发送层尝试次数（1 = 首次即成功/失败；>1 = 重试过，见 `JY_RETRY_ATTEMPTS`）。
            .field("attempts", attempts.to_string())
            .field(
                "query",
                format!("\"{}\"", codex_utils_io_log::one_line(query)),
            )
            .detail("url", url);
    if let Some(status) = status {
        record = record.status(status);
    }
    if let Some(error) = error {
        record = record
            .field(
                "error",
                codex_utils_io_log::truncate_chars(&codex_utils_io_log::one_line(error), 300),
            )
            .detail("error", error);
    }
    if let Some(body) = response_body {
        // JSON 响应按 JSON 打码（token/password 类键），非 JSON 原文照打（已截断）。
        let detail = match serde_json::from_str::<serde_json::Value>(body) {
            Ok(parsed) => codex_utils_io_log::json_detail(&parsed),
            Err(_) => codex_utils_io_log::one_line(body),
        };
        record = record
            .field("bytes", body.len().to_string())
            .detail("body", detail);
    }
    codex_utils_io_log::emit(record);
}

fn build_request_body(
    def: &JyToolDef,
    query: &str,
    api_name: &str,
    session_id: &str,
    query_id: &str,
    args: &serde_json::Value,
    default_tool_type: &str,
) -> serde_json::Value {
    // WebSearch 独立分支：对齐源 `buildBody` 820-830 行（`q/count/text_*` 必填）。
    // 此处直接填 `gildata-claw`，与源 buildBody 先填 `1` 再被外层 execute 覆盖到 `gildata-claw` 的结果一致。
    if matches!(def.kind, JyToolKind::WebSearch) {
        let count = args
            .get("count")
            .and_then(serde_json::Value::as_i64)
            .or_else(|| args.get("count").and_then(|v| v.as_u64().map(|n| n as i64)))
            .unwrap_or(WEB_SEARCH_DEFAULT_COUNT);
        let default_tool_type = default_tool_type.trim();
        let default_tool_type = if default_tool_type.is_empty() {
            WEB_SEARCH_DEFAULT_TOOL_TYPE
        } else {
            default_tool_type
        };
        let tool_type = args
            .get("tool_type")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(default_tool_type);
        let agent_name = args
            .get("agent_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(WEB_SEARCH_DEFAULT_AGENT_NAME);
        let request_type = args
            .get("request_type")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(WEB_SEARCH_DEFAULT_REQUEST_TYPE);
        return serde_json::json!({
            "q": query,
            "count": count,
            "text_decorations": true,
            "text_format": "HTML",
            "tool_type": tool_type,
            "user_key": WEB_SEARCH_USER_KEY,
            "agent_id": "gildata-claw",
            "agent_name": agent_name,
            "request_type": request_type,
            "session_id": session_id,
            "query_id": query_id,
        });
    }
    let mut body = serde_json::Map::new();
    body.insert(
        "query".to_string(),
        serde_json::Value::String(query.to_string()),
    );
    match def.kind {
        JyToolKind::QueryOnly => {}
        JyToolKind::WebSearch => {
            // 已在函数顶部提前返回，此分支不可达，仅为穷尽匹配。
        }
        JyToolKind::Compute => {
            // JY-Compute 不走上游（`handle_call` 开头已分流），此分支仅为穷尽匹配。
        }
        JyToolKind::SelectedApi(fixed) => {
            if def.name == "JY-FinancedataAPI" {
                if !api_name.is_empty() {
                    body.insert(
                        "selected_apis".to_string(),
                        serde_json::json!([{ "api_name": api_name }]),
                    );
                }
            } else if !fixed.is_empty() {
                body.insert(
                    "selected_apis".to_string(),
                    serde_json::json!([{ "api_name": fixed }]),
                );
                // 源 734/742 行：选股/选基带 `top_k:-1` 全量返回，其余筛选工具不带。
                if def.name == "JY-StockMultipleFactorFilter"
                    || def.name == "JY-FundMultipleFactorFilter"
                {
                    body.insert("top_k".to_string(), serde_json::json!(-1));
                }
            }
        }
        JyToolKind::SelectedKb {
            kb_id,
            kb_name,
            metadata,
        } => {
            body.insert(
                "selected_kbs".to_string(),
                serde_json::json!([{ "kb_id": kb_id, "kb_name": kb_name, "metadata": metadata }]),
            );
        }
    }
    body.insert(
        "agent_id".to_string(),
        serde_json::Value::String("gildata-claw".to_string()),
    );
    body.insert(
        "session_id".to_string(),
        serde_json::Value::String(session_id.to_string()),
    );
    body.insert(
        "query_id".to_string(),
        serde_json::Value::String(query_id.to_string()),
    );
    serde_json::Value::Object(body)
}

/// 大表预览：最多显示多少行、最少留多少行、以及给预览留的字节预算。
///
/// 为什么要自己截：core 把工具输出写入历史时会按 `history_truncation_token_limit`
/// 砍中间（默认 `bytes(10_000)` ×1.2 ≈ 12000 字节，头尾各半），一张 2 万行的表会变成
/// 「表头 + 最后几行 + 一行 marker」，模型反而读不懂；这里先给「列名 + 前 N 行 + 总数声明」。
///
/// 字节预算与 [`crate::output::JY_OUTPUT_TOKEN_LIMIT`]（6,000 tokens = 24,000 字节）
/// 配套：正文 20,000 + cacheId 提示行（约 400）仍在天花板以内，不会被 core 从中截断。
const PREVIEW_ROWS_MAX: usize = 20;
const PREVIEW_ROWS_MIN: usize = 5;
pub(crate) const PREVIEW_BYTE_BUDGET: usize = 20_000;

/// 把上游 `parsed` 渲染成模型可见文本；返回 `(文本, 预览信息)`，预览信息为 `Some((显示行数, 总行数))`。
///
/// - WebSearch：走它自己的渲染，不涉及表格；
/// - 金融表且要建缓存，且**行数超 [`PREVIEW_ROWS_MAX`]、或整段渲染超 [`PREVIEW_BYTE_BUDGET`]**：
///   只渲染「列名 + 前 N 行」，全量进缓存。行数超上限按 [`PREVIEW_ROWS_MIN`] 保底；
///   只是字节超预算的（公告正文/研报片段这种单格超长）可以缩到 1 行——
///   光看行数会把 ≤20 行的长文本整段发出去，反被 core 从中间砍断；
/// - 不建缓存（`cacheSave:false`）：原样整表 —— 截了就没别处可取了；
/// - 最后统一过 [`cap_body`]：缩行救不回来的（一行本身就超预算）按字符裁尾并说明数据在哪。
fn render_query_body(
    parsed: &serde_json::Value,
    def_name: &str,
    is_web_search: bool,
    save_cache: bool,
    table: Option<&crate::table::Table>,
) -> (String, Option<(usize, usize)>) {
    if is_web_search {
        // 无结构化表 → 不建 cacheId 缓存；文本件指针由调用方在落盘后补真实 outputId。
        return (cap_body(render_websearch_response(parsed), false), None);
    }
    let Some(table) = table else {
        return (
            cap_body(render_financial_response(parsed, def_name), false),
            None,
        );
    };
    let over_rows = table.rows.len() > PREVIEW_ROWS_MAX;
    // 行数没超上限时先渲染一遍（≤20 行，耗时可忽略），拿真实字节数来判断。
    let full = (!over_rows).then(|| render_financial_response(parsed, def_name));
    let over_bytes = match &full {
        Some(text) => text.len() > PREVIEW_BYTE_BUDGET,
        None => true,
    };
    if save_cache && (over_rows || over_bytes) {
        let min_rows = if over_rows { PREVIEW_ROWS_MIN } else { 1 };
        let shown = crate::table::preview_row_budget(
            table,
            PREVIEW_BYTE_BUDGET,
            min_rows,
            PREVIEW_ROWS_MAX,
        );
        let (preview_parsed, kept) = crate::table::preview_parsed(parsed, shown);
        let text = cap_body(render_financial_response(&preview_parsed, def_name), true);
        // 一行都没少（单行就超预算）时不要报「只显示前 N 行」，那是假话。
        let preview = (kept < table.rows.len()).then_some((kept, table.rows.len()));
        return (text, preview);
    }
    let text = match full {
        Some(text) => text,
        None => render_financial_response(parsed, def_name),
    };
    (cap_body(text, save_cache), None)
}

/// 模型可见文本的字节硬上限兜底（收到 [`PREVIEW_BYTE_BUDGET`] 以内）。
///
/// 为什么必须自己做：core 写历史时按 `model_info.truncation_policy`（默认 `bytes(10_000)`，
/// 再乘 1.2 序列化余量 ≈ 12KB）从**中间**截断，超长表会变成「表头 + 最后几行 + 一行省略标记」，
/// 模型没法读数。缩行救不回来的（单格就是公告正文那种）在这里按字符裁尾，并明说数据在哪。
const CAP_NOTE_SAVED: &str = "\n\n…（正文过长已截断；完整数据在本次缓存里，用下方 cacheId 调 JY-Compute 取，先 print(HOT) 看列名）";
const CAP_NOTE_LOST: &str = "\n\n…（正文过长已截断；本次未建缓存，请缩小查询范围后重取）";

fn strip_cap_note(text: &str) -> String {
    for suffix in [CAP_NOTE_SAVED, CAP_NOTE_LOST] {
        if let Some(stripped) = text.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    text.to_string()
}

fn cap_body(text: String, saved_in_cache: bool) -> String {
    if text.len() <= PREVIEW_BYTE_BUDGET {
        return text;
    }
    let mut out = String::with_capacity(PREVIEW_BYTE_BUDGET + 128);
    let mut used = 0usize;
    for ch in text.chars() {
        let len = ch.len_utf8();
        if used + len > PREVIEW_BYTE_BUDGET {
            break;
        }
        used += len;
        out.push(ch);
    }
    out.push_str(if saved_in_cache {
        CAP_NOTE_SAVED
    } else {
        CAP_NOTE_LOST
    });
    out
}

/// 关缓存的三个别名（`cacheSave:false` / `cache:false` / `noCache:true`，任一生效）。
fn cache_disabled(args: &serde_json::Value) -> bool {
    let flag = |key: &str| args.get(key).and_then(serde_json::Value::as_bool);
    flag("cacheSave") == Some(false)
        || flag("cache") == Some(false)
        || flag("noCache") == Some(true)
}

fn ttl_minutes_of(args: &serde_json::Value) -> Option<u64> {
    args.get("ttlMinutes").and_then(json_u64)
}

/// JSON 里的数值取 u64（兼容 `30` 与 `30.0` 两种写法）。
fn json_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_f64().map(|n| n.max(0.0) as u64))
}

/// 追加在 13 个 query 工具返回文本末尾的缓存提示（两行）。
fn cache_hint(entry: &SpillMeta) -> String {
    let query: String = entry
        .query
        .as_deref()
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect();
    format!(
        "\n\ncacheId={id} | tool={tool} | query={query} | 条数={rows} | 缓存{ttl}分钟（按对话隔离；二次筛选/聚合/脚本计算不要重查上游，直接 JY-Compute(cacheId=\"{id}\", code=\"...\")，查缓存清单用 JY-Compute(action=\"cache_list\")）",
        id = entry.output_id,
        tool = entry.tool.as_deref().unwrap_or_default(),
        rows = entry.rows.unwrap_or(0),
        ttl = entry.ttl_minutes,
    )
}

/// `JY-Compute` 的入参 schema。
fn compute_parameters() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "action": {
                "type": "string",
                "enum": ["run", "cache_list", "cache_info", "cache_delete"],
                "description": "run（默认）跑脚本；cache_list/cache_info/cache_delete 为当前对话缓存清单/详情/删除。"
            },
            "cacheId": {
                "type": "string",
                "description": "要计算的缓存 id（JY-* 返回的 cacheId；30分钟有效、按对话隔离）。省略时用当前对话最近一条缓存。"
            },
            "code": {
                "type": "string",
                "description": "action=run 的脚本正文（≤6000字）。python 预置 HOT/ROWS/jy_col('列名')/jy_num(单元格,单位)/jy_dicts()/jy_print(obj)；bash 预置 $JY_SRC/$JY_TSV/$JY_HOT/$JY_WORK。print 的内容即回给模型的结果（stdout ≤20000 字节）。"
            },
            "lang": {
                "type": "string",
                "enum": ["python", "bash"],
                "description": "脚本语言，默认 python。"
            },
            "timeoutSec": {
                "type": "number",
                "description": "脚本超时秒数，5-180，默认 60。"
            },
            "cacheSave": {
                "type": "boolean",
                "description": "true 时把 stdout 的 JSON 表（对象数组/二维数组）再存成一条新缓存并回新 cacheId；默认 false。"
            },
            "ttlMinutes": {
                "type": "number",
                "description": "cacheSave=true 时新缓存有效期（分钟），默认 30，最大 1440。"
            }
        },
        "required": []
    })
}

/// 给 query 型工具补上缓存开关（可不传）。
fn add_cache_params(schema: &mut serde_json::Value) {
    let Some(props) = schema
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return;
    };
    props.insert(
        "cacheSave".to_string(),
        serde_json::json!({
            "type": "boolean",
            "description": "是否把本次结果写入缓存（默认 true，30分钟）。实时行情等时效数据传 false。"
        }),
    );
    props.insert(
        "ttlMinutes".to_string(),
        serde_json::json!({
            "type": "number",
            "description": "缓存有效期（分钟），默认 30，最大 1440。"
        }),
    );
}

fn truncate_err(s: &str) -> String {
    s.chars().take(500).collect()
}

/// 发送层重试次数（总尝试 = 1 + 该值）。
///
/// 依据：2026-12 样本 16/436 次 JY 失败里 14 次是 transport 层
/// （`error sending request for url(...)`，无 HTTP 状态码），属瞬时类别。
const JY_RETRY_ATTEMPTS: u32 = 2;

/// 可重试的 HTTP 状态：5xx 与 429（限流）。4xx 是确定性错误，重试只会放大失败。
fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// 可重试的传输层错误：超时 / 连接失败 / 请求发送失败。
/// `builder` / `redirect` / `decode` 属确定性错误，重试无意义。
fn is_retryable_error(err: &reqwest::Error) -> bool {
    err.is_timeout() || err.is_connect() || err.is_request()
}

/// 指数退避 + 抖动（300ms / 900ms）。抖动取当前毫秒的低 200 位，避免同轮并发调用齐步重试。
fn retry_backoff(attempt: u32) -> std::time::Duration {
    let base_ms: u64 = match attempt {
        0 | 1 => 300,
        _ => 900,
    };
    let jitter_ms = codex_utils_output_truncation::now_ms() % 200;
    std::time::Duration::from_millis(base_ms + jitter_ms)
}

/// 把错误连同 source chain 拼成一行：reqwest 的 `Display` 只打 URL，
/// 真因（DNS / TLS / 连接重置 / 超时）在 `source()` 链上。
fn format_error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![err.to_string()];
    let mut source = err.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !parts.iter().any(|seen| seen == &text) {
            parts.push(text);
        }
        source = cause.source();
    }
    parts.join(" <- ")
}

/// 把上游失败渲染成模型可读的文本：模型据此决定重试/换口径/告知用户。
fn upstream_failure_to_model(tool: &str, url: &str, kind: &str, detail: &str) -> String {
    format!(
        "{tool} {kind}. endpoint={url}. detail={detail}. The tool call failed; report the failure to the user or retry with a different query instead of inventing data."
    )
}

impl ToolExecutor<ToolCall<'_>> for JyTool {
    fn tool_name(&self) -> ToolName {
        ToolName::new(None, self.def.name.to_string())
    }

    fn spec(&self) -> ToolSpec {
        let parameters_value = Self::parameters_for_def(self.def);
        let parameters = parse_tool_input_schema(&parameters_value).unwrap_or_else(|_| {
            parse_tool_input_schema(&serde_json::json!({
                "type": "object",
                "properties": { "query": { "type": "string" } }
            }))
            .unwrap_or_else(|_| {
                // 最后兜底：空对象 schema 不应失败；失败则用最小合法 schema。
                parse_tool_input_schema(&serde_json::json!({"type": "object"}))
                    .unwrap_or_else(|_| panic!("jy parameters schema should parse"))
            })
        });
        ToolSpec::Function(ResponsesApiTool {
            name: self.def.name.to_string(),
            description: format!("{} | {}", self.def.label, self.def.description),
            strict: false,
            parameters,
            output_schema: None,
            defer_loading: None,
        })
    }

    fn exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        true
    }

    fn handle<'a>(&'a self, call: ToolCall<'a>) -> codex_extension_api::ToolExecutorFuture<'a>
    where
        ToolCall<'a>: 'a,
    {
        Box::pin(self.handle_call(call))
    }
}

#[cfg(test)]
mod tests {
    use super::build_request_body;
    use crate::defs::JY_TOOL_DEFINITIONS;
    use pretty_assertions::assert_eq;

    #[test]
    fn retryable_status_covers_5xx_and_429_only() {
        for code in [500u16, 502, 503, 504, 429] {
            let status = reqwest::StatusCode::from_u16(code)
                .unwrap_or_else(|_| panic!("status {code} should parse"));
            assert!(
                super::is_retryable_status(status),
                "{code} should be retryable"
            );
        }
        for code in [200u16, 400, 401, 403, 404, 422] {
            let status = reqwest::StatusCode::from_u16(code)
                .unwrap_or_else(|_| panic!("status {code} should parse"));
            assert!(
                !super::is_retryable_status(status),
                "{code} must not be retryable"
            );
        }
    }

    /// 人造错误链：验证 `format_error_chain` 把 source 链都带出来（reqwest 的 Display
    /// 只打 URL，真因在 source 里），且重复文案不重复拼接。
    #[derive(Debug)]
    struct ChainErr {
        msg: &'static str,
        inner: Option<Box<ChainErr>>,
    }

    impl std::fmt::Display for ChainErr {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.msg)
        }
    }

    impl std::error::Error for ChainErr {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.inner
                .as_deref()
                .map(|err| err as &(dyn std::error::Error + 'static))
        }
    }

    #[test]
    fn error_chain_keeps_every_source_layer() {
        let chained = ChainErr {
            msg: "error sending request for url (http://x/)",
            inner: Some(Box::new(ChainErr {
                msg: "client error (Connect)",
                inner: Some(Box::new(ChainErr {
                    msg: "dns error: no such host",
                    inner: None,
                })),
            })),
        };
        assert_eq!(
            super::format_error_chain(&chained),
            "error sending request for url (http://x/) <- client error (Connect) <- dns error: no such host"
        );

        // 单个错误（无 source）原样返回；重复文案只留一份。
        let flat = ChainErr {
            msg: "connection refused",
            inner: None,
        };
        assert_eq!(super::format_error_chain(&flat), "connection refused");
        let dup = ChainErr {
            msg: "same",
            inner: Some(Box::new(ChainErr {
                msg: "same",
                inner: None,
            })),
        };
        assert_eq!(super::format_error_chain(&dup), "same");
    }

    #[test]
    fn retry_backoff_grows_and_stays_bounded() {
        let first = super::retry_backoff(1);
        let second = super::retry_backoff(2);
        assert!(first.as_millis() >= 300 && first.as_millis() < 500);
        assert!(second.as_millis() >= 900 && second.as_millis() < 1100);
        // 抖动不会让退避倒挂：第二次至少 900，第一次最多 499。
        assert!(second > first);
    }

    /// 真的造一次 transport 层失败（本地「连上就断」的监听器），确认分类器认它
    /// —— 这正是样本里 14/16 次 JY 失败的形态（`error sending request for url(...)`）。
    #[tokio::test]
    async fn real_transport_error_is_classified_retryable() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap_or_else(|err| panic!("bind failed: {err}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|err| panic!("local_addr failed: {err}"));
        std::thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap_or_else(|err| panic!("build client failed: {err}"));
        let err = client
            .post(format!("http://{addr}/comp-agent/kb_agent_chat"))
            .body("{}")
            .send()
            .await
            .err()
            .unwrap_or_else(|| panic!("expected a transport error from a closed listener"));
        assert!(
            super::is_retryable_error(&err),
            "transport error must be retryable: {err}"
        );
        // source chain 至少要把最外层带上（reqwest 的 Display 只有 URL）。
        let chain = super::format_error_chain(&err);
        assert!(chain.contains("http://127.0.0.1"), "chain={chain}");
    }

    /// End-to-end: the JY rows really land in the log file with url/headers/body details,
    /// and the upstream token never reaches the file.
    #[test]
    fn jy_rows_land_on_disk_masked() {
        let dir = std::env::temp_dir().join(format!("jy-io-log-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("io-requests-2026-11-24.log");

        let headers = [
            ("content-type", "application/json".to_string()),
            ("authorization", "Bearer jy-secret-token".to_string()),
            ("x-module-id", "claw".to_string()),
        ];
        let body = serde_json::json!({"query": "茅台的营收", "agent_id": "gildata-claw"});
        let req = codex_utils_io_log::IoLogRecord::new(
            codex_utils_io_log::Source::Jy,
            codex_utils_io_log::Phase::Req,
            "POST",
            "https://test.webhome.in.gildata.com/cloudtest/assistant/v2/query_agent_chat",
        )
        .field("tool", "JY-FinancedataAPI")
        .field("turn", "turn-1")
        .field("query", "\"茅台的营收\"")
        .detail(
            "url",
            "https://test.webhome.in.gildata.com/cloudtest/assistant/v2/query_agent_chat",
        )
        .detail(
            "headers",
            codex_utils_io_log::redact_headers(
                headers.iter().map(|(name, value)| (*name, value.as_str())),
            ),
        )
        .detail("body", codex_utils_io_log::json_detail(&body));
        codex_utils_io_log::append_block_to(&path, &req.render());

        let done = codex_utils_io_log::IoLogRecord::new(
            codex_utils_io_log::Source::Jy,
            codex_utils_io_log::Phase::Done,
            "POST",
            "https://test.webhome.in.gildata.com/cloudtest/assistant/v2/query_agent_chat",
        )
        .status(200)
        .latency(812)
        .field("tool", "JY-FinancedataAPI")
        .field("bytes", "42")
        .detail("body", "{\"code\":0,\"data\":{\"revenue\":123}}");
        codex_utils_io_log::append_block_to(&path, &done.render());

        let raw = std::fs::read(&path).expect("log written");
        let text = String::from_utf8(raw[3..].to_vec()).expect("utf-8");
        assert!(!text.contains("jy-secret-token"), "token leaked: {text}");
        assert!(text.contains("authorization=***"), "text={text}");
        assert!(text.contains("| jy    | REQ  POST "), "text={text}");
        assert!(text.contains("tool=JY-FinancedataAPI"), "text={text}");
        assert!(
            text.contains("url: https://test.webhome.in.gildata.com"),
            "text={text}"
        );
        assert!(text.contains("茅台的营收"), "text={text}");
        assert!(text.contains("| jy    | DONE POST "), "text={text}");
        assert!(text.contains("-> 200 |"), "text={text}");
        assert!(text.contains("812ms"), "text={text}");
        assert!(text.contains("\"revenue\":123"), "text={text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn empty_args() -> serde_json::Value {
        serde_json::Value::Null
    }

    #[test]
    fn fin_filter_includes_selected_api() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-StockMultipleFactorFilter")
            .unwrap_or_else(|| panic!("missing stock filter"));
        let body = build_request_body(def, "市盈率小于20", "", "s1", "q1", &empty_args(), "aliyun");
        assert_eq!(
            body.get("selected_apis"),
            Some(&serde_json::json!([{ "api_name": "StockMultipleFactorFilter" }]))
        );
        // 源 742 行：选股全量 `top_k:-1`。
        assert_eq!(body.get("top_k"), Some(&serde_json::json!(-1)));
    }

    #[test]
    fn fund_filter_includes_top_k() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-FundMultipleFactorFilter")
            .unwrap_or_else(|| panic!("missing fund filter"));
        let body = build_request_body(
            def,
            "近一年收益前十",
            "",
            "s1",
            "q1",
            &empty_args(),
            "aliyun",
        );
        assert_eq!(body.get("top_k"), Some(&serde_json::json!(-1)));
    }

    #[test]
    fn bond_filter_omits_top_k() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-BondMultipleFactorFilter")
            .unwrap_or_else(|| panic!("missing bond filter"));
        let body = build_request_body(def, "AAA城投", "", "s1", "q1", &empty_args(), "aliyun");
        assert_eq!(body.get("top_k"), None);
    }

    #[test]
    fn fin_api_without_name_omits_selected_apis() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-FinancedataAPI")
            .unwrap_or_else(|| panic!("missing fin api"));
        let body = build_request_body(
            def,
            "哪些板块涨幅居前",
            "",
            "s1",
            "q1",
            &empty_args(),
            "aliyun",
        );
        assert_eq!(body.get("selected_apis"), None);
    }

    #[test]
    fn web_search_body_has_required_contract_fields() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-WebSearch")
            .unwrap_or_else(|| panic!("missing web search"));
        let body = build_request_body(
            def,
            "今日A股市场行情",
            "",
            "s1",
            "q1",
            &empty_args(),
            "aliyun",
        );
        assert_eq!(
            body.get("q"),
            Some(&serde_json::Value::String("今日A股市场行情".to_string()))
        );
        assert!(body.get("user_key").is_some());
        assert!(body.get("request_type").is_some());
        assert_eq!(body.get("query"), None);
    }

    #[test]
    fn web_search_uses_config_default_tool_type() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-WebSearch")
            .unwrap_or_else(|| panic!("missing web search"));
        let body = build_request_body(def, "q", "", "s1", "q1", &empty_args(), "custom-type");
        assert_eq!(
            body.get("tool_type"),
            Some(&serde_json::Value::String("custom-type".to_string()))
        );
    }

    #[test]
    fn financial_body_keeps_query_and_upstream_ids() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-FinQuery")
            .unwrap_or_else(|| panic!("missing fin query"));
        let body = build_request_body(
            def,
            "贵州茅台最新总市值",
            "",
            "s1",
            "q1",
            &empty_args(),
            "aliyun",
        );
        assert_eq!(
            body.get("query"),
            Some(&serde_json::Value::String("贵州茅台最新总市值".to_string()))
        );
        assert_eq!(
            body.get("session_id"),
            Some(&serde_json::Value::String("s1".to_string()))
        );
        assert_eq!(
            body.get("query_id"),
            Some(&serde_json::Value::String("q1".to_string()))
        );
    }

    #[test]
    fn query_tools_accept_cache_switches() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-FinQuery")
            .unwrap_or_else(|| panic!("missing fin query"));
        let schema = crate::tool::JyTool::parameters_for_def(def);
        let props = schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .unwrap_or_else(|| panic!("properties"));
        assert_eq!(
            props.get("cacheSave").and_then(|v| v.get("type")),
            Some(&serde_json::json!("boolean"))
        );
        assert_eq!(
            props.get("ttlMinutes").and_then(|v| v.get("type")),
            Some(&serde_json::json!("number"))
        );
        // query 仍是必填。
        assert_eq!(schema.get("required"), Some(&serde_json::json!(["query"])));
    }

    #[test]
    fn compute_schema_exposes_action_cache_and_code() {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-Compute")
            .unwrap_or_else(|| panic!("missing JY-Compute"));
        let schema = crate::tool::JyTool::parameters_for_def(def);
        let props = schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .unwrap_or_else(|| panic!("properties"));
        for key in ["action", "cacheId", "code", "lang", "timeoutSec"] {
            assert!(props.contains_key(key), "missing schema key: {key}");
        }
        assert_eq!(
            props.get("lang").and_then(|v| v.get("enum")).cloned(),
            Some(serde_json::json!(["python", "bash"]))
        );
        // 本地计算无必填项（action 缺省 run、cacheId 缺省取最近一条）。
        assert_eq!(schema.get("required"), Some(&serde_json::json!([])));
    }

    #[test]
    fn cache_hint_line_carries_cache_id_and_reuse_tip() {
        let entry = codex_utils_output_truncation::SpillMeta {
            output_id: "jy-test1234".to_string(),
            thread_id: "thread-x".to_string(),
            kind: codex_utils_output_truncation::SpillKind::JyTable,
            tool: Some("JY-FinQuery".to_string()),
            call_id: None,
            created_ms: 0,
            expires_ms: u64::MAX,
            ttl_minutes: 30,
            bytes: 0,
            lines: 0,
            last_used_ms: 0,
            truncated: false,
            parent_cache_id: None,
            query: Some("贵州茅台 近8季度 营收净利".to_string()),
            rows: Some(1),
            cols: Some(1),
            columns: vec!["证券简称".to_string()],
        };
        let hint = super::cache_hint(&entry);
        assert!(hint.contains(&entry.output_id), "hint={hint}");
        assert!(hint.contains("JY-Compute(cacheId="), "hint={hint}");
        assert!(hint.contains("缓存30分钟"), "hint={hint}");
        assert!(hint.contains("action=\"cache_list\""), "hint={hint}");
    }

    #[test]
    fn cache_switches_disable_saving() {
        assert!(super::cache_disabled(
            &serde_json::json!({"cacheSave": false})
        ));
        assert!(super::cache_disabled(&serde_json::json!({"cache": false})));
        assert!(super::cache_disabled(&serde_json::json!({"noCache": true})));
        assert!(!super::cache_disabled(
            &serde_json::json!({"cacheSave": true})
        ));
        assert!(!super::cache_disabled(&serde_json::Value::Null));
        assert_eq!(
            super::ttl_minutes_of(&serde_json::json!({"ttlMinutes": 45.0})),
            Some(45)
        );
        assert_eq!(super::ttl_minutes_of(&serde_json::json!({})), None);
    }

    #[test]
    fn compute_schema_parses_into_a_tool_spec() {
        // `spec()` 在 schema 解析失败时会静默回退成最小 schema——这里守住不静默回退。
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-Compute")
            .unwrap_or_else(|| panic!("missing JY-Compute"));
        let value = crate::tool::JyTool::parameters_for_def(def);
        let parsed = codex_tools::parse_tool_input_schema(&value);
        assert!(parsed.is_ok(), "compute schema must parse: {parsed:?}");
        let schema = parsed.unwrap_or_else(|err| panic!("schema: {err}"));
        let props = schema
            .properties
            .unwrap_or_else(|| panic!("compute schema lost its properties"));
        for key in ["action", "cacheId", "code", "lang", "timeoutSec"] {
            assert!(props.contains_key(key), "missing parsed key: {key}");
        }
    }

    #[test]
    fn big_table_is_previewed_only_when_cache_is_saved() {
        let rows: String = (0..60)
            .map(|i| format!("| 标的{i} | {i}.00 |"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = serde_json::json!({
            "data": [{
                "table_markdown": format!("| 证券简称 | 净利润 |\n| --- | --- |\n{rows}"),
                "url_object": [{ "title": "智能选基", "en_api_name": "FundMultipleFactorFilter" }]
            }]
        });
        let table = crate::table::extract_tables(&parsed).unwrap_or_else(|| panic!("table"));

        // 建缓存 → 只给预览，并报出 (显示行数, 总行数)。
        let (text, preview) = super::render_query_body(
            &parsed,
            "JY-FundMultipleFactorFilter",
            false,
            true,
            Some(&table),
        );
        let (shown, total) = preview.unwrap_or_else(|| panic!("expected preview"));
        assert_eq!(total, 60);
        assert!(shown <= super::PREVIEW_ROWS_MAX, "shown={shown}");
        assert!(text.contains("标的0"), "text={text}");
        assert!(!text.contains("标的59"), "tail row leaked into preview");
        // 标题/ref 信息不能因为预览而丢。
        assert!(text.contains("智能选基"), "text={text}");

        // 不建缓存 → 整表（否则数据没别处可取）。
        let (full, preview) = super::render_query_body(
            &parsed,
            "JY-FundMultipleFactorFilter",
            false,
            false,
            Some(&table),
        );
        assert!(preview.is_none());
        assert!(full.contains("标的59"), "full render should keep every row");
    }

    #[test]
    fn small_table_is_not_previewed() {
        let parsed = serde_json::json!({
            "data": [{ "table_markdown": "| 证券简称 | 净利润 |\n| --- | --- |\n| 贵州茅台 | 862.28亿 |" }]
        });
        let table = crate::table::extract_tables(&parsed).unwrap_or_else(|| panic!("table"));
        let (text, preview) =
            super::render_query_body(&parsed, "JY-FinQuery", false, true, Some(&table));
        assert!(preview.is_none());
        assert!(text.contains("862.28亿"), "text={text}");
    }

    #[test]
    fn few_but_wide_rows_are_previewed_by_bytes() {
        // 3 行、每格 3000 汉字(9000 字节)：行数没超 PREVIEW_ROWS_MAX，
        // 但整段渲染（27,000 字节）远超字节预算 —— 旧逻辑会整段发出去，被 core 从中间砍断。
        let cell = "公".repeat(3000);
        let rows: String = (0..3)
            .map(|i| format!("| 公告{i} | {cell} |"))
            .collect::<Vec<_>>()
            .join("\n");
        let parsed = serde_json::json!({
            "data": [{
                "table_markdown": format!("| 标题 | 正文 |\n| --- | --- |\n{rows}"),
                "url_object": [{ "title": "公告数据", "en_api_name": "AnnouncementData" }]
            }]
        });
        let table = crate::table::extract_tables(&parsed).unwrap_or_else(|| panic!("table"));
        let (text, preview) =
            super::render_query_body(&parsed, "JY-AnnouncementData", false, true, Some(&table));
        let (shown, total) = preview.unwrap_or_else(|| panic!("expected byte-driven preview"));
        assert_eq!(total, 3);
        assert!(shown < total, "shown={shown}");
        assert!(
            text.len() <= super::PREVIEW_BYTE_BUDGET + 300,
            "body must stay inside the byte budget, len={}",
            text.len()
        );
        assert!(text.contains("公告0"), "kept row should be rendered");
        assert!(text.contains("公告数据"), "title must survive the preview");
    }

    #[test]
    fn oversized_single_row_is_capped_with_cache_pointer() {
        // 一行就 18000 字节：缩行也救不回来，只能按字符裁尾并说明数据在哪。
        let cell = "公".repeat(8000);
        let parsed = serde_json::json!({
            "data": [{
                "table_markdown": format!("| 标题 | 正文 |\n| --- | --- |\n| 巨无霸公告 | {cell} |")
            }]
        });
        let table = crate::table::extract_tables(&parsed).unwrap_or_else(|| panic!("table"));
        let (text, preview) =
            super::render_query_body(&parsed, "JY-AnnouncementData", false, true, Some(&table));
        // 一行都没少 → 不能报「只显示前 N 行」。
        assert!(preview.is_none());
        assert!(
            text.len() <= super::PREVIEW_BYTE_BUDGET + 300,
            "capped body slipped: len={}",
            text.len()
        );
        assert!(
            text.contains("JY-Compute"),
            "cap note must point at the cache"
        );
        let tail: String = text
            .chars()
            .rev()
            .take(120)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        assert!(tail.contains("已截断"), "tail={tail}");
    }

    #[test]
    fn oversized_row_without_cache_says_data_is_lost() {
        let cell = "公".repeat(8000);
        let parsed = serde_json::json!({
            "data": [{
                "table_markdown": format!("| 标题 | 正文 |\n| --- | --- |\n| 巨无霸公告 | {cell} |")
            }]
        });
        let table = crate::table::extract_tables(&parsed).unwrap_or_else(|| panic!("table"));
        let (text, preview) =
            super::render_query_body(&parsed, "JY-AnnouncementData", false, false, Some(&table));
        assert!(preview.is_none());
        assert!(text.len() <= super::PREVIEW_BYTE_BUDGET + 300);
        assert!(
            !text.contains("JY-Compute 取"),
            "no cache → must not promise JY-Compute"
        );
    }

    fn test_store(
        label: &str,
    ) -> (
        std::sync::Arc<codex_utils_output_truncation::ToolOutputStore>,
        std::path::PathBuf,
    ) {
        let root = std::env::temp_dir().join(format!(
            "jy-cache-test-{label}-{}-{}",
            std::process::id(),
            codex_utils_output_truncation::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&root);
        (
            std::sync::Arc::new(codex_utils_output_truncation::ToolOutputStore::new(&root)),
            root,
        )
    }

    /// 造一个 JY-Compute 执行器（只用于跑本地计算，不触网）。
    fn compute_tool(
        store: std::sync::Arc<codex_utils_output_truncation::ToolOutputStore>,
        thread_id: &str,
    ) -> crate::tool::JyTool {
        let def = JY_TOOL_DEFINITIONS
            .iter()
            .find(|d| d.name == "JY-Compute")
            .unwrap_or_else(|| panic!("missing JY-Compute"));
        crate::tool::JyTool::new(
            def,
            std::sync::Arc::new(crate::config::JyConfig::from_env()),
            "session-1".to_string(),
            std::sync::Arc::new(crate::tool::JyRunState::default()),
            "gildata".to_string(),
            reqwest::Client::new(),
            reqwest::Client::new(),
            store,
            thread_id.to_string(),
        )
    }

    fn put_cache(
        store: &codex_utils_output_truncation::ToolOutputStore,
        scope: &str,
    ) -> codex_utils_output_truncation::SpillMeta {
        let header = vec!["证券简称".to_string(), "净利润".to_string()];
        let rows = vec![
            vec!["贵州茅台".to_string(), "862.28亿".to_string()],
            vec!["五粮液".to_string(), "318.53亿".to_string()],
        ];
        store
            .put_generated_with_extra(
                scope,
                codex_utils_output_truncation::SpillKind::JyTable,
                Some("JY-FinQuery".to_string()),
                None,
                None,
                codex_utils_output_truncation::SpillExtraMeta {
                    parent_cache_id: None,
                    query: Some("贵州茅台 近8季度 营收净利".to_string()),
                    rows: Some(2),
                    cols: Some(2),
                    columns: header.clone(),
                },
                |output_id| {
                    serde_json::json!({
                        "header": header,
                        "rows": rows,
                        "meta": {
                            "cacheId": output_id,
                            "tool": "JY-FinQuery",
                            "query": "贵州茅台 近8季度 营收净利",
                            "rowCount": 2,
                            "columns": ["证券简称", "净利润"],
                        },
                    })
                    .to_string()
                    .into_bytes()
                },
            )
            .unwrap_or_else(|err| panic!("put cache: {err}"))
    }

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap_or_else(|err| panic!("runtime: {err}"))
            .block_on(future)
    }

    #[test]
    fn compute_list_and_info_only_see_own_conversation() {
        let (store, root) = test_store("scope");
        let mine = put_cache(&store, "thread-a");
        let theirs = put_cache(&store, "thread-b");
        let tool = compute_tool(std::sync::Arc::clone(&store), "thread-a");

        let list = tool.compute_cache_list();
        assert!(list.contains(&mine.output_id), "list={list}");
        assert!(!list.contains(&theirs.output_id), "leaked: {list}");
        assert!(list.contains("剩余"), "list={list}");

        let info = tool
            .compute_cache_info(&serde_json::json!({"cacheId": mine.output_id}))
            .unwrap_or_else(|err| panic!("info failed: {err}"));
        assert!(info.contains("证券简称 | 净利润"), "info={info}");
        assert!(info.contains("rows=2"), "info={info}");

        // 别人的 cacheId：看不到，也不泄露它是谁。
        let err = tool
            .compute_cache_info(&serde_json::json!({"cacheId": theirs.output_id}))
            .err()
            .unwrap_or_else(|| panic!("expected scope error"));
        assert!(err.contains("不在当前对话"), "err={err}");
        assert!(!err.contains("贵州茅台"), "err={err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn jy_table_survives_store_restart() {
        let (store, root) = test_store("restart");
        let entry = put_cache(&store, "thread-a");
        drop(store);
        // 模拟 app-server 重启：新 store 实例指向同一根目录。
        let store2 =
            std::sync::Arc::new(codex_utils_output_truncation::ToolOutputStore::new(&root));
        let tool = compute_tool(store2, "thread-a");
        let info = tool
            .compute_cache_info(&serde_json::json!({"cacheId": entry.output_id}))
            .unwrap_or_else(|err| panic!("info after restart failed: {err}"));
        assert!(info.contains("rows=2"), "info={info}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compute_run_rejects_foreign_cache_id() {
        let (store, root) = test_store("foreign");
        let theirs = put_cache(&store, "thread-b");
        let tool = compute_tool(std::sync::Arc::clone(&store), "thread-a");
        let err = block_on(
            tool.compute_run(&serde_json::json!({"cacheId": theirs.output_id, "code": "print(1)"})),
        )
        .err()
        .unwrap_or_else(|| panic!("expected scope error"));
        assert!(err.contains("不存在或不在当前对话"), "err={err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compute_run_uses_latest_cache_and_reports_cache_meta() {
        let (store, root) = test_store("latest");
        let entry = put_cache(&store, "thread-a");
        let tool = compute_tool(std::sync::Arc::clone(&store), "thread-a");
        // 不传 cacheId：应回退到本对话最近一条。
        let outcome = block_on(tool.compute_run(&serde_json::json!({"code": "print(len(ROWS))"})));
        match outcome {
            Ok(text) => {
                assert!(text.contains("[JY-Compute:python]"), "text={text}");
                assert!(text.contains(&entry.output_id), "text={text}");
                assert!(text.contains("source=JY-FinQuery"), "text={text}");
                assert!(text.contains("rows=2"), "text={text}");
                assert!(text.contains("剩余"), "text={text}");
            }
            // 本机没有 python：只校验范围隔离（另一条测试），这里跳过。
            Err(err) if err.contains("PYTHON_NOT_FOUND") => {}
            Err(err) => panic!("unexpected error: {err}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compute_delete_clears_only_expired_in_scope() {
        let (store, root) = test_store("delete");
        let mine = put_cache(&store, "thread-a");
        let tool = compute_tool(std::sync::Arc::clone(&store), "thread-a");
        // 未过期：批量清不删任何东西。
        let text = tool
            .compute_cache_delete(&serde_json::json!({}))
            .unwrap_or_else(|err| panic!("delete failed: {err}"));
        assert!(text.contains("0 条"), "text={text}");
        assert!(matches!(
            store.get_meta("thread-a", &mine.output_id),
            Ok(codex_utils_output_truncation::SpillLookup::Hit(_))
        ));
        // 指定 cacheId 删本对话那条。
        let text = tool
            .compute_cache_delete(&serde_json::json!({"cacheId": mine.output_id}))
            .unwrap_or_else(|err| panic!("delete failed: {err}"));
        assert!(text.contains("已删除"), "text={text}");
        assert!(matches!(
            store.get_meta("thread-a", &mine.output_id),
            Ok(codex_utils_output_truncation::SpillLookup::Miss)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }
}
