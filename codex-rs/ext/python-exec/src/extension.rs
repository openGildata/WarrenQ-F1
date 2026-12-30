//! python_exec 扩展注册（仿 `ext/web-search` / `ext/jy-financial-data`）。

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
use codex_extension_api::ToolCall;
use codex_extension_api::ToolContributor;
use codex_extension_api::ToolExecutor;

use crate::hint;
use crate::tool::PythonExecTool;

#[derive(Clone)]
struct PythonExecExtension;

#[derive(Clone)]
struct PythonExecExtensionConfig {
    available: bool,
}

/// 关停口径：`CODEX_PYTHON_EXEC` 为 `0/false/off/no`（不分大小写）时不贡献工具。
fn enabled_from(value: Option<String>) -> bool {
    match value {
        Some(value) => !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        ),
        None => true,
    }
}

fn enabled() -> bool {
    enabled_from(std::env::var("CODEX_PYTHON_EXEC").ok())
}

impl ThreadLifecycleContributor<Config> for PythonExecExtension {
    fn on_thread_start<'a>(
        &'a self,
        input: ThreadStartInput<'a, Config>,
    ) -> ExtensionFuture<'a, ()> {
        Box::pin(async move {
            input.thread_store.insert(PythonExecExtensionConfig {
                available: enabled(),
            });
        })
    }
}

impl ConfigContributor<Config> for PythonExecExtension {
    fn on_config_changed(
        &self,
        _session_store: &ExtensionData,
        thread_store: &ExtensionData,
        _previous_config: &Config,
        _new_config: &Config,
    ) {
        thread_store.insert(PythonExecExtensionConfig {
            available: enabled(),
        });
    }
}

impl ContextContributor for PythonExecExtension {
    /// 线程可用时下发一条使用建议（`DeveloperCapabilities` 槽位，每轮一次），
    /// 让模型优先用 `python_exec` 而不是在 shell 里拼内联 Python。
    fn contribute_thread_context<'a>(
        &'a self,
        _session_store: &'a ExtensionData,
        thread_store: &'a ExtensionData,
    ) -> ExtensionFuture<'a, Vec<PromptFragment>> {
        Box::pin(async move {
            let available = thread_store
                .get::<PythonExecExtensionConfig>()
                .is_some_and(|config| config.available);
            if available {
                vec![hint::python_exec_hint_fragment()]
            } else {
                Vec::new()
            }
        })
    }
}

impl ToolContributor for PythonExecExtension {
    fn tools(
        &self,
        _session_store: &ExtensionData,
        thread_store: &ExtensionData,
    ) -> Vec<Arc<dyn for<'call> ToolExecutor<ToolCall<'call>>>> {
        let Some(config) = thread_store.get::<PythonExecExtensionConfig>() else {
            return Vec::new();
        };
        if !config.available {
            return Vec::new();
        }
        vec![Arc::new(PythonExecTool) as Arc<dyn for<'call> ToolExecutor<ToolCall<'call>>>]
    }
}

pub fn install(registry: &mut ExtensionRegistryBuilder<Config>) {
    let extension = Arc::new(PythonExecExtension);
    registry.thread_lifecycle_contributor(extension.clone());
    registry.config_contributor(extension.clone());
    registry.prompt_contributor(extension.clone());
    registry.tool_contributor(extension);
}

#[cfg(test)]
mod tests {
    use super::*;
    use codex_extension_api::ExtensionRegistryBuilder;

    #[test]
    fn disable_flag_parsing() {
        assert!(enabled_from(None));
        assert!(enabled_from(Some("1".to_string())));
        assert!(enabled_from(Some("true".to_string())));
        assert!(!enabled_from(Some("0".to_string())));
        assert!(!enabled_from(Some(" FALSE ".to_string())));
        assert!(!enabled_from(Some("off".to_string())));
    }

    #[test]
    fn installed_extension_contributes_one_tool_after_config_seed() {
        let mut builder = ExtensionRegistryBuilder::<Config>::new();
        install(&mut builder);
        let registry = builder.build();
        assert!(!registry.tool_contributors().is_empty());

        let session_store = ExtensionData::new("session");
        let thread_store = ExtensionData::new("11111111-1111-4111-8111-111111111111");
        // 未 on_thread_start 前为 0（与 web-search 同语义）。
        let before: usize = registry
            .tool_contributors()
            .iter()
            .map(|c| c.tools(&session_store, &thread_store).len())
            .sum();
        assert_eq!(before, 0);

        thread_store.insert(PythonExecExtensionConfig { available: true });
        let after: usize = registry
            .tool_contributors()
            .iter()
            .map(|c| c.tools(&session_store, &thread_store).len())
            .sum();
        assert_eq!(after, 1);
    }
}
