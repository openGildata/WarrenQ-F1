//! JY 鉴权（统一从 web-server 内存拉取，不走文件）。
//!
//! 优先级：`web-auth桥接（前端登录态） > GILDATA_AUTH_TOKEN(env调试) > AKSK`；
//! - 桥接经 `GET 127.0.0.1:{PORT}/internal/gildata/token`，2s best-effort，
//!   失败回 `None` 不抛；跨机/未登录按缺 token 报错；
//! - 桥接同时带回 web-server 的上游基址（与 token 同源），调用方据此对齐网关，
//!   避免 app-server 侧 env 缺省回退生产 → test token 打生产必 `401 无效的token`；
//! - AKSK 仅 `use_aksk_auth && client_id && client_secret` 时启用；
//! - comp-agent 去 `Bearer ` 前缀，WebSearch 保留 Bearer（与源一致）。

use std::time::Duration;

use serde::Deserialize;

use crate::config::JyConfig;

/// 桥接/兜底解析结果：token + 签发该 token 的上游基址（`None` = 未提供）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAuth {
    pub token: String,
    /// web-server 侧 `GILDATA_BASE_URL`（含 `/cloudtest` 前缀）；仅桥接路径可能有值。
    pub base_url: Option<String>,
    /// web-server 侧上游前端 origin（terminalWQ / 日历族）。
    pub front_base_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AkskResponse {
    #[serde(default)]
    success: bool,
    data: Option<AkskData>,
}

#[derive(Debug, Deserialize)]
struct AkskData {
    access_token: Option<String>,
}

pub fn is_comp_agent_token_bearer_stripped(path: &str) -> bool {
    crate::config::JyConfig::is_comp_agent_path(path)
}

pub async fn resolve_auth(client: &reqwest::Client, config: &JyConfig) -> Option<ResolvedAuth> {
    if let Some(session) = tokio::task::spawn_blocking(codex_utils_web_auth::fetch_gildata_session)
        .await
        .ok()
        .flatten()
    {
        let token = session.token.trim().to_string();
        if !token.is_empty() {
            return Some(ResolvedAuth {
                token,
                base_url: session.base_url,
                front_base_url: session.front_base_url,
            });
        }
    }
    if let Some(env_token) = file_token_from_env() {
        return Some(ResolvedAuth {
            token: env_token,
            base_url: None,
            front_base_url: None,
        });
    }
    if config.use_aksk_auth
        && let (Some(client_id), Some(client_secret)) =
            (config.client_id.clone(), config.client_secret.clone())
        && let Some(token) =
            fetch_aksk_token(client, &config.token_endpoint, &client_id, &client_secret).await
    {
        return Some(ResolvedAuth {
            token,
            base_url: None,
            front_base_url: None,
        });
    }
    None
}

fn file_token_from_env() -> Option<String> {
    // 调试兜底：未登录/单测时可用环境变量直供，不走文件。
    std::env::var("GILDATA_AUTH_TOKEN")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(|v| {
            if v.starts_with("Bearer ") {
                v
            } else {
                format!("Bearer {v}")
            }
        })
}

async fn fetch_aksk_token(
    client: &reqwest::Client,
    endpoint: &str,
    client_id: &str,
    client_secret: &str,
) -> Option<String> {
    let body = serde_json::json!({
        "client_id": client_id,
        "client_secret": client_secret,
    });
    let response = client
        .post(endpoint)
        .header("Content-Type", "application/json")
        .json(&body)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let raw = response.text().await.ok()?;
    let parsed: AkskResponse = serde_json::from_str(&raw).ok()?;
    if !parsed.success {
        return None;
    }
    let token = parsed.data?.access_token?.trim().to_string();
    if token.is_empty() {
        return None;
    }
    if token.starts_with("Bearer ") {
        Some(token)
    } else {
        Some(format!("Bearer {token}"))
    }
}

/// comp-agent 请求头用裸 token，WebSearch 保留 Bearer（源 1342/1348 行）。
pub fn authorization_for_path(token: &str, path: &str) -> String {
    if is_comp_agent_token_bearer_stripped(path) {
        token.strip_prefix("Bearer ").unwrap_or(token).to_string()
    } else {
        token.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::authorization_for_path;
    use pretty_assertions::assert_eq;

    #[test]
    fn comp_agent_strips_bearer_web_search_keeps_it() {
        assert_eq!(
            authorization_for_path("Bearer abc", "/query_agent_chat"),
            "abc".to_string()
        );
        assert_eq!(
            authorization_for_path("Bearer abc", "/nlptranserserver/v2/transfer/search"),
            "Bearer abc".to_string()
        );
    }
}
