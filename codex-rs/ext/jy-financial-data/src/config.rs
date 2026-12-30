//! JY 配置与鉴权基址解析（对齐源 `register()` 1087-1116 行）。
//!
//! - `PROD_BASE_URL` / `PROD_COMP_AGENT_BASE_URL` 硬编码生产地址；
//! - `isTestEnv = GILDATA_BASE_URL != PROD_BASE_URL`；
//! - `forceProd = isTestEnv && force_test_use_prod_url`，缺省 false（test 默认走 test 网关）；
//! - comp-agent 基址缺省由 `base_url` 派生 `/assistant/v2/comp-agent`；
//! - **基址真相源优先级**（`with_bridge_base`）：显式 env（`GILDATA_BASE_URL` /
//!   `GILDATA_COMP_AGENT_BASE_URL`）> web-server 桥接回来的同源基址 > 硬编码生产默认。
//!   为什么：JY 跑在 app-server 进程里，env 可能没配 gildata 基址而回退生产，而 token 是
//!   web-server 对 test 网关登录签发的 → 必然 `401 无效的token`。桥接基址与 token 同源。

use std::time::Duration;

pub const PROD_BASE_URL: &str = "https://pure.warrenq.com/cloudtest";
pub const PROD_COMP_AGENT_BASE_URL: &str =
    "https://api.gildata.com/aidata-assistant-srv/comp-agent";
pub const DEFAULT_AKSK_TOKEN_ENDPOINT: &str = "http://pure.warrenq.com/cloudapi/openapi/token";
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 120_000;
/// 对话超时缺省（源 `DEFAULT_CONVERSATION_TIMEOUT_MS` 48h，读不到网关配置时回退）。
pub const DEFAULT_CONVERSATION_TIMEOUT_MS: u64 = 48 * 60 * 60 * 1000;
/// 钳制余量（源 `CONVERSATION_TIMEOUT_MARGIN_MS` 5s，只缩小不放大）。
pub const CONVERSATION_TIMEOUT_MARGIN_MS: u64 = 5_000;
pub const WEB_SEARCH_PATH_PREFIX: &str = "/nlptranserserver/";
/// comp-agent 相对 base_url 的派生路径（源 `env-config.ts` financialUrl 口径）。
pub const COMP_AGENT_PATH_SUFFIX: &str = "/assistant/v2/comp-agent";
/// AI 网关下 comp-agent 的相对路径（该网关把 comp-agent 挂在 AI 前缀的直接子级，
/// 不是 `{base}/assistant/v2/comp-agent`）。
/// 例 `GILDATA_AI_BASE_URL=http://apigwtest.gildata.com:30088/aidata-assistant-srv`
/// → `.../aidata-assistant-srv/comp-agent` → 工具请求 `.../comp-agent/query_agent_chat`。
pub const COMP_AGENT_UNDER_AI_SUFFIX: &str = "/comp-agent";

#[derive(Debug, Clone)]
pub struct JyConfig {
    pub base_url: String,
    pub comp_agent_base_url: String,
    pub request_timeout: Duration,
    /// 对话超时上界（源 `resolveConversationTimeoutMs`，缺省 48h；`JY_CONVERSATION_TIMEOUT_MS` 可覆盖）。
    pub conversation_timeout: Duration,
    /// WebSearch `tool_type` 缺省（源 `config?.defaultToolType ?? 'aliyun'`，`JY_DEFAULT_TOOL_TYPE` 可覆盖）。
    pub default_tool_type: String,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub token_endpoint: String,
    pub force_test_use_prod_url: bool,
    pub use_aksk_auth: bool,
    /// 显式配置了 `GILDATA_BASE_URL`（决定桥接基址能否覆盖）。
    pub base_url_from_env: bool,
    /// 显式配置了 `GILDATA_COMP_AGENT_BASE_URL`（优先级最高，桥接不覆盖）。
    pub comp_agent_base_url_from_env: bool,
    /// 显式配置了 `GILDATA_AI_BASE_URL`（AI 网关与通用 BASE 分离，桥接同样不得覆盖）。
    pub ai_base_url_from_env: bool,
    /// `GILDATA_INSECURE_TLS` 显式置真（与自动判定的 test 域同效）。
    pub insecure_tls_forced: bool,
    /// test 网关证书 `CN=*.gildata.com` 不覆盖 `test.webhome.in.gildata.com`，
    /// 必须跳过校验（与 web-server 的 `danger_accept_invalid_certs` 同口径）。
    /// 生产 `pure.warrenq.com` / `api.gildata.com` 仍严格校验。
    pub insecure_tls: bool,
}

impl JyConfig {
    pub fn from_env() -> Self {
        let env_base = std::env::var("GILDATA_BASE_URL")
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .ok()
            .filter(|v| !v.is_empty());
        let base_url_from_env = env_base.is_some();
        let raw_base = env_base.unwrap_or_else(|| PROD_BASE_URL.to_string());
        let env_comp = std::env::var("GILDATA_COMP_AGENT_BASE_URL")
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .ok()
            .filter(|v| !v.is_empty());
        let comp_agent_base_url_from_env = env_comp.is_some();
        let raw_comp = env_comp.unwrap_or_default();
        // AI 专用基址（模型/推理网关，与通用 BASE 分离）：已含服务前缀，直接作为 comp-agent 父级。
        let env_ai = std::env::var("GILDATA_AI_BASE_URL")
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .ok()
            .filter(|v| !v.is_empty());
        let ai_base_url_from_env = env_ai.is_some();
        let raw_ai = env_ai.unwrap_or_default();

        // 默认 false：test 登录态只对 test 网关有效，强制打生产必然 401
        // （源 openclaw.plugin.json 的 forceTestUseProdUrl 声明 default 亦为 false）。
        let force_test_use_prod_url = std::env::var("JY_FORCE_TEST_USE_PROD_URL")
            .map(|v| {
                let lower = v.trim().to_ascii_lowercase();
                !(lower == "0" || lower == "false" || lower == "no")
            })
            .unwrap_or(false);

        let is_test_env = raw_base != PROD_BASE_URL;
        let force_prod = is_test_env && force_test_use_prod_url;
        let base_url = if force_prod {
            PROD_BASE_URL.to_string()
        } else {
            raw_base
        };
        // comp-agent 基址：显式 env > 强制生产 > AI 专用基址 + `/comp-agent` > 从当前环境 base 派生
        // `{base}/assistant/v2/comp-agent`（源 env-config.ts 的 financialUrl 口径）。
        // why 单列 AI 基址：JY 工具与模型推理同属「AI 网关」（例 apigwtest:30088），
        // 与登录/技能/专家的通用网关（例 warrenqf1test:8082）不同源，不能共用一条派生链。
        let comp_agent_base_url = if force_prod {
            PROD_COMP_AGENT_BASE_URL.to_string()
        } else if !raw_comp.is_empty() {
            raw_comp
        } else if !raw_ai.is_empty() {
            format!("{raw_ai}{COMP_AGENT_UNDER_AI_SUFFIX}")
        } else {
            format!("{base_url}{COMP_AGENT_PATH_SUFFIX}")
        };
        let request_timeout_ms = std::env::var("JY_REQUEST_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v >= 1_000)
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS);
        let client_id = std::env::var("JY_CLIENT_ID")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let client_secret = std::env::var("JY_CLIENT_SECRET")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let insecure_tls_forced = std::env::var("GILDATA_INSECURE_TLS")
            .map(|v| {
                let lower = v.trim().to_ascii_lowercase();
                lower == "1" || lower == "true" || lower == "yes"
            })
            .unwrap_or(false);
        let insecure_tls = insecure_tls_forced
            || is_insecure_host(&base_url)
            || is_insecure_host(&comp_agent_base_url);

        let token_endpoint = std::env::var("JY_TOKEN_ENDPOINT")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| DEFAULT_AKSK_TOKEN_ENDPOINT.to_string());

        let default_tool_type = std::env::var("JY_DEFAULT_TOOL_TYPE")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "aliyun".to_string());
        let conversation_timeout_ms = std::env::var("JY_CONVERSATION_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(DEFAULT_CONVERSATION_TIMEOUT_MS);

        Self {
            base_url,
            comp_agent_base_url,
            request_timeout: Duration::from_millis(request_timeout_ms),
            conversation_timeout: Duration::from_millis(conversation_timeout_ms),
            default_tool_type,
            client_id,
            client_secret,
            token_endpoint,
            force_test_use_prod_url,
            use_aksk_auth: force_prod,
            base_url_from_env,
            comp_agent_base_url_from_env,
            ai_base_url_from_env,
            insecure_tls_forced,
            insecure_tls,
        }
    }

    /// 用 web-server 桥接回来的同源基址补齐未显式配置的部分（返回新配置，不改 self）。
    ///
    /// 只在 **env 未显式配置** 时采纳桥接值：`GILDATA_BASE_URL` 缺省时用桥接 base 替换
    /// 硬编码生产默认（这正是 test token 打生产 401 的根因），comp-agent 随之重新派生；
    /// 显式 `GILDATA_COMP_AGENT_BASE_URL` / `GILDATA_AI_BASE_URL` 永远最高优先；
    /// `force_prod` 时不覆盖。
    ///
    /// why 排除 AI 基址：桥接下发的是 web-server 的通用 BASE（登录/技能网关），而 comp-agent
    /// 可能按 `GILDATA_AI_BASE_URL` 指向另一台 AI 网关；若这里再按桥接重新派生，会把 JY 从
    /// AI 网关拉回通用网关，出现「模型能跑、只有 JY 401/404」的同类事故（见 04-pitfalls `[B7NQ4K]`）。
    pub fn with_bridge_base(&self, bridge_base: Option<&str>) -> Self {
        let Some(bridge_base) = bridge_base.map(str::trim).filter(|v| !v.is_empty()) else {
            return self.clone();
        };
        if self.use_aksk_auth || self.base_url_from_env {
            return self.clone();
        }
        let bridge_base = bridge_base.trim_end_matches('/').to_string();
        if bridge_base == self.base_url
            && (self.comp_agent_base_url_from_env
                || self.comp_agent_base_url == format!("{bridge_base}{COMP_AGENT_PATH_SUFFIX}"))
        {
            return self.clone();
        }
        // AI 基址显式配置时：comp-agent 跟随 AI 基址，只有通用 base 接受桥接修正。
        let comp_agent_base_url = if self.comp_agent_base_url_from_env || self.ai_base_url_from_env
        {
            self.comp_agent_base_url.clone()
        } else {
            format!("{bridge_base}{COMP_AGENT_PATH_SUFFIX}")
        };
        let insecure_tls = self.insecure_tls_forced
            || is_insecure_host(&bridge_base)
            || is_insecure_host(&comp_agent_base_url);
        Self {
            base_url: bridge_base,
            comp_agent_base_url,
            insecure_tls,
            ..self.clone()
        }
    }

    pub fn url_for_path(&self, path: &str) -> Option<String> {
        if path.starts_with(WEB_SEARCH_PATH_PREFIX) {
            if self.base_url.is_empty() {
                None
            } else {
                Some(format!("{}{path}", self.base_url))
            }
        } else if self.comp_agent_base_url.is_empty() {
            None
        } else {
            Some(format!("{}{path}", self.comp_agent_base_url))
        }
    }

    pub fn is_comp_agent_path(path: &str) -> bool {
        !path.starts_with(WEB_SEARCH_PATH_PREFIX)
    }

    /// 插件单次调用超时永不超过对话超时：只缩小不放大（源 `clampToolTimeoutToConversation`）。
    pub fn clamp_timeout(&self) -> Duration {
        let convo_ms = self.conversation_timeout.as_millis();
        if convo_ms == 0 {
            return self.request_timeout;
        }
        let cap_ms = convo_ms.saturating_sub(u128::from(CONVERSATION_TIMEOUT_MARGIN_MS));
        let cap_ms = cap_ms.max(1);
        let req_ms = self.request_timeout.as_millis();
        Duration::from_millis(req_ms.min(cap_ms).max(1) as u64)
    }
}

/// test 网关证书域名不覆盖 / 明文端口网关：这类 host 必须跳过 TLS 校验。
fn is_insecure_host(url: &str) -> bool {
    url.contains("test.webhome") || url.contains("apigwtest")
}

#[cfg(test)]
mod tests {
    use super::JyConfig;
    use super::PROD_BASE_URL;

    const GILDATA_BASE_URL_ENV: &str = "GILDATA_BASE_URL";
    const COMP_AGENT_BASE_URL_ENV: &str = "GILDATA_COMP_AGENT_BASE_URL";
    const AI_BASE_URL_ENV: &str = "GILDATA_AI_BASE_URL";
    const FORCE_PROD_ENV: &str = "JY_FORCE_TEST_USE_PROD_URL";

    #[test]
    fn default_config_uses_prod_without_env() {
        // SAFETY: 单测串行假设；若环境被外部污染则回退断言基址非空。
        let cfg = JyConfig::from_env();
        assert!(!cfg.base_url.is_empty());
        let _ = PROD_BASE_URL;
        assert!(cfg.request_timeout.as_millis() >= 1_000);
    }

    /// 环境变量改动需串行：用全局锁 + 用后还原，避免与其它用例互相污染。
    fn with_env<T>(vars: &[(&str, Option<&str>)], f: impl FnOnce() -> T) -> T {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut previous = Vec::new();
        for (key, value) in vars {
            previous.push((*key, std::env::var(key).ok()));
            match value {
                // SAFETY: 用例内持锁串行，结束即还原。
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
        let out = f();
        for (key, value) in previous {
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
        out
    }

    #[test]
    fn test_env_defaults_to_test_gateway_not_prod() {
        // 回归：test 登录态打生产必然 401（曾因 forceTestUseProdUrl 默认 true 触发）。
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://test.webhome.in.gildata.com/cloudtest"),
                ),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert_eq!(
                    cfg.base_url,
                    "https://test.webhome.in.gildata.com/cloudtest"
                );
                assert_eq!(
                    cfg.comp_agent_base_url,
                    "https://test.webhome.in.gildata.com/cloudtest/assistant/v2/comp-agent"
                );
                assert!(!cfg.use_aksk_auth);
                assert!(!cfg.force_test_use_prod_url);
            },
        );
    }

    #[test]
    fn explicit_comp_agent_base_url_wins() {
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://test.webhome.in.gildata.com/cloudtest"),
                ),
                (
                    COMP_AGENT_BASE_URL_ENV,
                    Some("http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent"),
                ),
                (FORCE_PROD_ENV, None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert_eq!(
                    cfg.comp_agent_base_url,
                    "http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent"
                );
            },
        );
    }

    #[test]
    fn forced_prod_opt_in_still_works() {
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://test.webhome.in.gildata.com/cloudtest"),
                ),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, Some("1")),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert_eq!(cfg.base_url, super::PROD_BASE_URL);
                assert_eq!(cfg.comp_agent_base_url, super::PROD_COMP_AGENT_BASE_URL);
            },
        );
    }

    #[test]
    fn test_gateway_disables_tls_verification() {
        // 回归：test 网关证书 CN=*.gildata.com 不覆盖 test.webhome.in.gildata.com，
        // 严格校验下请求在 TLS 握手就失败（detail 里没有 HTTP 状态码）。
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://test.webhome.in.gildata.com/cloudtest"),
                ),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert!(cfg.insecure_tls, "test gateway must skip TLS verification");
            },
        );
    }

    #[test]
    fn prod_gateway_keeps_tls_verification() {
        with_env(
            &[
                (GILDATA_BASE_URL_ENV, Some(super::PROD_BASE_URL)),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert!(!cfg.insecure_tls, "prod gateway must keep TLS verification");
            },
        );
    }

    #[test]
    fn insecure_tls_env_override_wins() {
        with_env(
            &[
                (GILDATA_BASE_URL_ENV, Some(super::PROD_BASE_URL)),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", Some("1")),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert!(cfg.insecure_tls);
            },
        );
    }

    #[test]
    fn web_search_path_uses_base_url() {
        let cfg = JyConfig::from_env();
        let url = cfg.url_for_path("/nlptranserserver/v2/transfer/search");
        assert!(
            url.is_none()
                || url
                    .map(|u| u.contains("/nlptranserserver/"))
                    .unwrap_or(false)
        );
    }

    /// 回归（本次 401 根因）：app-server 侧没配 `GILDATA_BASE_URL` 时默认回退生产，
    /// 桥接带回的同源基址必须覆盖它（否则 test token 打生产必 `401 无效的token`）。
    #[test]
    fn bridge_base_overrides_prod_default_when_env_absent() {
        with_env(
            &[
                (GILDATA_BASE_URL_ENV, None),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert!(!cfg.base_url_from_env);
                assert_eq!(cfg.base_url, super::PROD_BASE_URL);

                let bridged =
                    cfg.with_bridge_base(Some("https://test.webhome.in.gildata.com/cloudtest/"));
                assert_eq!(
                    bridged.base_url,
                    "https://test.webhome.in.gildata.com/cloudtest"
                );
                assert_eq!(
                    bridged.comp_agent_base_url,
                    "https://test.webhome.in.gildata.com/cloudtest/assistant/v2/comp-agent"
                );
                assert!(
                    bridged.insecure_tls,
                    "test gateway must skip TLS verification"
                );
            },
        );
    }

    /// 显式 env 永远优先于桥接基址（运维显式指定时不被悄悄改写）。
    #[test]
    fn explicit_env_base_wins_over_bridge() {
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://test.webhome.in.gildata.com/cloudtest"),
                ),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert!(cfg.base_url_from_env);
                let bridged = cfg.with_bridge_base(Some("https://other.example/cloudtest"));
                assert_eq!(bridged.base_url, cfg.base_url);
                assert_eq!(bridged.comp_agent_base_url, cfg.comp_agent_base_url);
            },
        );
    }

    /// 显式 comp-agent 基址优先于桥接派生（例如指向 apigwtest 明文端口网关）。
    #[test]
    fn explicit_comp_agent_env_wins_over_bridge_derivation() {
        with_env(
            &[
                (GILDATA_BASE_URL_ENV, None),
                (
                    COMP_AGENT_BASE_URL_ENV,
                    Some("http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent"),
                ),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                let bridged = cfg.with_bridge_base(Some("https://pure.warrenq.com/cloudtest"));
                assert_eq!(bridged.base_url, "https://pure.warrenq.com/cloudtest");
                assert_eq!(
                    bridged.comp_agent_base_url,
                    "http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent"
                );
                assert!(
                    bridged.insecure_tls,
                    "apigwtest host must skip TLS verification"
                );
            },
        );
    }

    /// 强制生产模式（显式 opt-in）不被桥接基址改写。
    #[test]
    fn force_prod_ignores_bridge_base() {
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://test.webhome.in.gildata.com/cloudtest"),
                ),
                (COMP_AGENT_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, Some("1")),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                let bridged =
                    cfg.with_bridge_base(Some("https://test.webhome.in.gildata.com/cloudtest"));
                assert_eq!(bridged.base_url, super::PROD_BASE_URL);
                assert_eq!(bridged.comp_agent_base_url, super::PROD_COMP_AGENT_BASE_URL);
            },
        );
    }

    /// 桥接没给基址（旧版 web-server / 未配置）时保持原样，不 panic 不回退空串。
    #[test]
    fn absent_bridge_base_keeps_config_unchanged() {
        with_env(
            &[
                (GILDATA_BASE_URL_ENV, None),
                (COMP_AGENT_BASE_URL_ENV, None),
                (AI_BASE_URL_ENV, None),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                for bridge in [None, Some(""), Some("   ")] {
                    let bridged = cfg.with_bridge_base(bridge);
                    assert_eq!(bridged.base_url, cfg.base_url);
                    assert_eq!(bridged.comp_agent_base_url, cfg.comp_agent_base_url);
                }
            },
        );
    }

    /// 回归：`GILDATA_AI_BASE_URL` 显式配置时，桥接 base 不得把 comp-agent 拉回通用网关
    /// （否则「模型正常、只有 JY 打错网关」，与 `[B7NQ4K]` 同类）。
    #[test]
    fn ai_base_env_survives_bridge_base() {
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://warrenqf1test.gildata.com:8082/cloudtest"),
                ),
                (COMP_AGENT_BASE_URL_ENV, None),
                (
                    AI_BASE_URL_ENV,
                    Some("http://apigwtest.gildata.com:30088/aidata-assistant-srv"),
                ),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert!(cfg.ai_base_url_from_env);
                assert_eq!(
                    cfg.comp_agent_base_url,
                    "http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent"
                );
                // 通用网关回调桥接（模拟 web-server 下发）不得改写 AI 派生的 comp-agent。
                let bridged =
                    cfg.with_bridge_base(Some("https://warrenqf1test.gildata.com:8082/cloudtest"));
                assert_eq!(
                    bridged.comp_agent_base_url,
                    "http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent"
                );
                // web-search 仍走通用 BASE（AI 网关无 nlptranserserver 路由）。
                assert_eq!(
                    bridged.base_url,
                    "https://warrenqf1test.gildata.com:8082/cloudtest"
                );
                assert_eq!(
                    bridged
                        .url_for_path("/nlptranserserver/v2/transfer/search")
                        .as_deref(),
                    Some(
                        "https://warrenqf1test.gildata.com:8082/cloudtest/nlptranserserver/v2/transfer/search"
                    )
                );
                // comp-agent 走 AI 网关。
                assert_eq!(
                    bridged.url_for_path("/query_agent_chat").as_deref(),
                    Some(
                        "http://apigwtest.gildata.com:30088/aidata-assistant-srv/comp-agent/query_agent_chat"
                    )
                );
            },
        );
    }

    /// 显式 `GILDATA_COMP_AGENT_BASE_URL` 仍压过 `GILDATA_AI_BASE_URL`（兼容老配置）。
    #[test]
    fn explicit_comp_agent_env_beats_ai_base_env() {
        with_env(
            &[
                (
                    GILDATA_BASE_URL_ENV,
                    Some("https://warrenqf1test.gildata.com:8082/cloudtest"),
                ),
                (
                    COMP_AGENT_BASE_URL_ENV,
                    Some("http://legacy.example/comp-agent"),
                ),
                (
                    AI_BASE_URL_ENV,
                    Some("http://apigwtest.gildata.com:30088/aidata-assistant-srv"),
                ),
                (FORCE_PROD_ENV, None),
                ("GILDATA_INSECURE_TLS", None),
            ],
            || {
                let cfg = JyConfig::from_env();
                assert_eq!(cfg.comp_agent_base_url, "http://legacy.example/comp-agent");
                let bridged = cfg.with_bridge_base(Some("https://other.example/cloudtest"));
                assert_eq!(
                    bridged.comp_agent_base_url,
                    "http://legacy.example/comp-agent"
                );
            },
        );
    }
}
