//! JY 扩展注册（仿 `ext/web-search/src/extension.rs`）。
//!
//! - `ThreadLifecycleContributor::on_thread_start` 装入 `JyExtensionConfig`；
//! - `ConfigContributor::on_config_changed` 同步更新；
//! - `ToolContributor::tools` 展开 1-14 个 `JyTool`（13 个 query 型 + 1 个本地计算 `JY-Compute`；
//!   Direct，支持并行）；缓存按对话隔离（scope = `thread_store.level_id()`）。
//! - `ContextContributor::contribute_thread_context` 下发 JY 全局提示
//!   （`discipline.rs::JY_DISCIPLINE`，现只剩 JY-WebSearch 一条建议，每轮一次；
//!   逐工具路由仍由 `defs.rs` 承担）。

use std::sync::Arc;

use codex_core::config::Config;
use codex_extension_api::ConfigContributor;
use codex_extension_api::ContextContributor;
use codex_extension_api::ExtensionData;
use codex_extension_api::ExtensionFuture;
use codex_extension_api::ExtensionRegistryBuilder;
use codex_extension_api::PromptFragment;
use codex_extension_api::ThreadLifecycleContributor;
use codex_extension_api::ThreadStartInput;
use codex_extension_api::ToolContributor;
use codex_extension_api::ToolLifecycleContributor;
use codex_extension_api::ToolLifecycleFuture;
use codex_extension_api::ToolStartInput;
use codex_utils_output_truncation::ToolOutputStore;

use crate::config::JyConfig;
use crate::defs::JY_TOOL_DEFINITIONS;
use crate::tool::JyRunState;
use crate::tool::JyTool;

#[derive(Clone)]
struct JyExtension {
    config: Arc<JyConfig>,
    run_state: Arc<JyRunState>,
    http: reqwest::Client,
    http_insecure: reqwest::Client,
}

#[derive(Clone)]
pub(crate) struct JyExtensionConfig {
    pub(crate) available: bool,
    config: Arc<JyConfig>,
    model_provider_id: String,
    http: reqwest::Client,
    http_insecure: reqwest::Client,
    /// 统一落盘存储（根目录与 core 的阶段 1/2 共用同一 `tool-outputs`）。
    store: Arc<ToolOutputStore>,
}

fn tool_output_store_for(config: &Config) -> Arc<ToolOutputStore> {
    Arc::new(ToolOutputStore::new(
        config.codex_home.as_path().join("tool-outputs"),
    ))
}

impl ContextContributor for JyExtension {
    fn contribute_thread_context<'a>(
        &'a self,
        _session_store: &'a ExtensionData,
        thread_store: &'a ExtensionData,
    ) -> ExtensionFuture<'a, Vec<PromptFragment>> {
        Box::pin(async move { crate::discipline::jy_discipline_for_thread(thread_store) })
    }
}

impl ThreadLifecycleContributor<Config> for JyExtension {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        let config = Arc::clone(&self.config);
        let http = self.http.clone();
        let http_insecure = self.http_insecure.clone();
        let model_provider_id = input.config.model_provider_id.clone();
        let store = tool_output_store_for(input.config);
        Box::pin(async move {
            input.thread_store.insert(JyExtensionConfig {
                available: !config.comp_agent_base_url.is_empty() || !config.base_url.is_empty(),
                config,
                model_provider_id,
                http,
                http_insecure,
                store,
            });
        })
    }
}

impl ToolLifecycleContributor for JyExtension {
    fn on_tool_start<'a>(&'a self, input: ToolStartInput<'a>) -> ToolLifecycleFuture<'a> {
        let run_state = Arc::clone(&self.run_state);
        let turn_id = input.turn_id.to_string();
        let root_turn_id = input.root_turn_id.map(str::to_string);
        Box::pin(async move {
            run_state.record_root(&turn_id, root_turn_id.as_deref());
        })
    }
}

impl ConfigContributor<Config> for JyExtension {
    fn on_config_changed(
        &self,
        _session_store: &ExtensionData,
        thread_store: &ExtensionData,
        _previous_config: &Config,
        new_config: &Config,
    ) {
        thread_store.insert(JyExtensionConfig {
            available: true,
            config: Arc::clone(&self.config),
            model_provider_id: new_config.model_provider_id.clone(),
            http: self.http.clone(),
            http_insecure: self.http_insecure.clone(),
            store: tool_output_store_for(new_config),
        });
    }
}

impl ToolContributor for JyExtension {
    fn tools(
        &self,
        session_store: &ExtensionData,
        thread_store: &ExtensionData,
    ) -> Vec<
        Arc<dyn for<'call> codex_extension_api::ToolExecutor<codex_extension_api::ToolCall<'call>>>,
    > {
        let Some(cfg) = thread_store.get::<JyExtensionConfig>() else {
            return Vec::new();
        };
        if !cfg.available {
            return Vec::new();
        }
        let session_id = session_store.level_id().to_string();
        // `thread_store.level_id()` 就是 thread_id（`ExtensionData::new_with_init(thread_id, …)`），
        // 作为缓存 scope 实现「按对话隔离」——`ToolCall` 里没有 thread_id，只能从这里带进去。
        let thread_id = thread_store.level_id().to_string();
        let run_state = Arc::clone(&self.run_state);
        let store = Arc::clone(&cfg.store);
        JY_TOOL_DEFINITIONS
            .iter()
            .map(|def| {
                let tool = JyTool::new(
                    def,
                    Arc::clone(&cfg.config),
                    session_id.clone(),
                    Arc::clone(&run_state),
                    cfg.model_provider_id.clone(),
                    cfg.http.clone(),
                    cfg.http_insecure.clone(),
                    Arc::clone(&store),
                    thread_id.clone(),
                );
                Arc::new(tool)
                    as Arc<
                        dyn for<'call> codex_extension_api::ToolExecutor<
                                codex_extension_api::ToolCall<'call>,
                            >,
                    >
            })
            .collect()
    }
}

pub fn install(registry: &mut ExtensionRegistryBuilder<Config>) {
    let config = JyConfig::from_env();
    let extension = Arc::new(JyExtension {
        http: build_http_client(true, 0),
        http_insecure: build_http_client(false, 1),
        run_state: Arc::new(JyRunState::default()),
        config: Arc::new(config),
    });
    registry.thread_lifecycle_contributor(extension.clone());
    registry.config_contributor(extension.clone());
    registry.tool_lifecycle_contributor(extension.clone());
    registry.prompt_contributor(extension.clone());
    registry.tool_contributor(extension);
}

/// 构建两个 client，按**实际生效基址**动态选用（桥接基址可能改变校验口径）：
/// - `strict_tls=true` 走系统根证书严格校验（生产）；
/// - `strict_tls=false` 跳过校验（test 网关 `CN=*.gildata.com` 不覆盖 `test.webhome.in.gildata.com`，
///   与 web-server 的 `danger_accept_invalid_certs` 同口径）。
///
/// 两个 client 共用同一个连接池语义（reqwest 每个 client 独立池，够用）；
/// `variant` 仅用于日志/调试区分，不参与行为。
fn build_http_client(strict_tls: bool, variant: u8) -> reqwest::Client {
    let builder = reqwest::Client::builder();
    let builder = if strict_tls {
        builder
    } else {
        builder.danger_accept_invalid_certs(true)
    };
    builder.build().unwrap_or_else(|err| {
        tracing::warn!(variant, %err, "build reqwest client failed, fallback to default");
        reqwest::Client::new()
    })
}

#[cfg(test)]
mod tests {
    use super::install;
    use crate::defs::JY_TOOL_COUNT;
    use codex_core::config::Config;
    use codex_extension_api::ExtensionData;
    use codex_extension_api::ExtensionRegistryBuilder;
    use pretty_assertions::assert_eq;

    #[test]
    fn installed_extension_contributes_14_jy_tools() {
        let mut builder = ExtensionRegistryBuilder::<Config>::new();
        // install 仅注册 contributor，不触网；缺 env 时 tools 为空属正常，此处只断言注册通路存在。
        install(&mut builder);
        let registry = builder.build();
        assert!(!registry.tool_contributors().is_empty());
        // 全局取数纪律走 prompt_contributor，每轮一次（非 14 倍工具描述开销）。
        assert!(!registry.context_contributors().is_empty());
        let session_store = ExtensionData::new("session");
        let thread_store = ExtensionData::new("11111111-1111-4111-8111-111111111111");
        let count: usize = registry
            .tool_contributors()
            .iter()
            .map(|c| c.tools(&session_store, &thread_store).len())
            .sum();
        // 未 on_thread_start 前为 0（与 web-search 同语义）；定义表数量由 defs 单测保证。
        assert_eq!(count, 0);
        assert_eq!(JY_TOOL_COUNT, 14);
    }
}
