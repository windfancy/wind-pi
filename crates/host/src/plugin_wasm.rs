//! The WASM carrier for the 12-face plugin contract.
//!
//! `wit/plugin/` is the contract; this module generates the typed bindings for
//! the `tool` world and wraps one component instance as a kernel
//! [`Extension`], so a WASM plugin goes through the same registry and gate as a
//! built-in.

use std::sync::Mutex;

use anyhow::Result;
use wasmtime::component::{Component, HasSelf, Linker};
use wasmtime_wasi::{ResourceTable, WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};
use wasmtime::{Engine, Store};
use wind_pi_kern::Extension;

wasmtime::component::bindgen!({
    path: "../../wit/plugin",
    world: "tool-plugin",
    additional_derives: [serde::Serialize, serde::Deserialize],
});

/// The host state one component sees: the three host calls plus a log sink.
pub struct HostState {
    ctx: WasiCtx,
    table: ResourceTable,
    logs: Vec<String>,
    emitted: Vec<(String, String)>,
}

impl WasiView for HostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.ctx,
            table: &mut self.table,
        }
    }
}

impl Default for HostState {
    fn default() -> Self {
        Self {
            ctx: WasiCtxBuilder::new().build(),
            table: ResourceTable::new(),
            logs: Vec::new(),
            emitted: Vec::new(),
        }
    }
}

impl wind_pi::plugin::types::Host for HostState {}

impl wind_pi::plugin::host::Host for HostState {
    fn call(
        &mut self,
        capability: String,
        method: String,
        payload: String,
    ) -> Result<String, String> {
        Err(format!(
            "capability {capability}.{method} is not enabled for this host ({})",
            payload.len()
        ))
    }

    fn emit(&mut self, topic: String, payload: String) {
        self.emitted.push((topic, payload));
    }

    fn log(&mut self, level: String, message: String) {
        self.logs.push(format!("{level}: {message}"));
    }
}

/// One loaded WASM plugin: its store, the world instance, and the host state.
pub struct WasmExtension {
    inner: Mutex<Inner>,
}

struct Inner {
    store: Store<HostState>,
    plugin: ToolPlugin,
}

impl WasmExtension {
    /// Instantiates one component and calls its `init`.
    pub fn load(engine: &Engine, bytes: &[u8], config: &str) -> Result<(Self, Vec<wind_pi::plugin::types::Registration>)> {
        let component = Component::new(engine, bytes).map_err(|error| anyhow::anyhow!("could not compile the component: {error}"))?;
        let mut linker: Linker<HostState> = Linker::new(engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
            .map_err(|error| anyhow::anyhow!("could not link wasi: {error}"))?;
        ToolPlugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state: &mut HostState| state)
            .map_err(|error| anyhow::anyhow!("could not link the host interface: {error}"))?;
        let mut store = Store::new(engine, HostState::default());
        let plugin = ToolPlugin::instantiate(&mut store, &component, &linker)
            .map_err(|error| anyhow::anyhow!("could not instantiate the component: {error}"))?;
        let registrations = plugin
            .wind_pi_plugin_init()
            .call_init(&mut store, config)
            .map_err(|error| anyhow::anyhow!("init failed: {error}"))?
            .map_err(|error| anyhow::anyhow!("init failed: {error}"))?;
        Ok((
            Self {
                inner: Mutex::new(Inner { store, plugin }),
            },
            registrations,
        ))
    }
}

impl Extension for WasmExtension {
    fn invoke(
        &self,
        kind: &str,
        handle: u32,
        method: &str,
        payload: &str,
    ) -> Result<String, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "the component lock is poisoned".to_string())?;
        let Inner { store, plugin } = &mut *inner;
        match (kind, method) {
            ("tool", "tool-list") => {
                let list = plugin
                    .wind_pi_plugin_tool()
                    .call_tool_list(&mut *store, handle)
                    .map_err(|error| error.to_string())?;
                serde_json::to_string(&list).map_err(|error| error.to_string())
            }
            ("tool", "tool-summary") => plugin
                .wind_pi_plugin_tool()
                .call_tool_summary(&mut *store, handle)
                .map_err(|error| error.to_string()),
            ("tool", "tool-concurrency-safe") => plugin
                .wind_pi_plugin_tool()
                .call_tool_concurrency_safe(&mut *store, handle)
                .map(|value| value.to_string())
                .map_err(|error| error.to_string()),
            ("tool", "tool-prompt-section") => {
                let section = plugin
                    .wind_pi_plugin_tool()
                    .call_tool_prompt_section(&mut *store, handle)
                    .map_err(|error| error.to_string())?;
                serde_json::to_string(&section).map_err(|error| error.to_string())
            }
            ("tool", "tool-call") => {
                let call: wind_pi::plugin::types::ToolRequest = serde_json::from_str(payload)
                    .map_err(|error| format!("bad tool request: {error}"))?;
                let reply = plugin
                    .wind_pi_plugin_tool()
                    .call_tool_call(&mut *store, handle, &call)
                    .map_err(|error| error.to_string())?
                    .map_err(|error| format!("tool error: {error}"))?;
                serde_json::to_string(&reply).map_err(|error| error.to_string())
            }
            ("tool", "tool-risk") => {
                let tier = plugin
                    .wind_pi_plugin_tool()
                    .call_tool_risk(&mut *store, handle)
                    .map_err(|error| error.to_string())?;
                Ok(format!("{tier:?}"))
            }
            ("tool", "tool-call-risk") => {
                let call: wind_pi::plugin::types::ToolRequest = serde_json::from_str(payload)
                    .map_err(|error| format!("bad tool request: {error}"))?;
                let tier = plugin
                    .wind_pi_plugin_tool()
                    .call_tool_call_risk(&mut *store, handle, &call)
                    .map_err(|error| error.to_string())?;
                Ok(format!("{tier:?}"))
            }
            ("init", "init") => {
                let registrations = plugin
                    .wind_pi_plugin_init()
                    .call_init(&mut *store, payload)
                    .map_err(|error| error.to_string())?;
                serde_json::to_string(&registrations).map_err(|error| error.to_string())
            }
            _ => Err(format!("the component does not export {kind}.{method}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wind_pi_kern::Registry;

    fn engine() -> Engine {
        Engine::default()
    }

    fn bytes() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("testdata")
            .join("plugin-tool.wasm");
        std::fs::read(&path).expect("read the example component")
    }

    #[test]
    fn the_example_component_loads_and_answers_its_faces() {
        let (extension, registrations) =
            WasmExtension::load(&engine(), &bytes(), "{}").expect("load");
        assert_eq!(registrations.len(), 1);
        assert_eq!(registrations[0].kind, "tool");
        assert_eq!(registrations[0].handle, 7);

        let mut registry = Registry::new();
        let loaded = crate::plugin::load(
            &mut registry,
            "example",
            std::sync::Arc::new(extension),
            vec![crate::plugin::Registration::new("tool", 7, 10, "1.0.0")],
        )
        .expect("register");
        assert!(loaded.failed.is_empty(), "{:?}", loaded.failed);

        let slot = registry.resolve("tool").expect("tool face");
        let summary = slot.invoke("tool-summary", "").expect("summary");
        assert_eq!(summary, "echo");
        let list = slot.invoke("tool-list", "").expect("list");
        assert!(list.contains("plugin.echo"), "{list}");
        let reply = slot
            .invoke("tool-call", r#"{"id":"c1","arguments":"{\"text\":\"hi\"}","arguments_error":null}"#)
            .expect("call");
        assert!(reply.contains("echo:"), "{reply}");
        assert!(reply.contains("text"), "{reply}");
    }

    #[test]
    fn an_unknown_method_is_reported() {
        let (extension, _) = WasmExtension::load(&engine(), &bytes(), "{}").expect("load");
        let error = extension
            .invoke("tool", 7, "tool-unknown", "")
            .expect_err("unknown method");
        assert!(error.contains("does not export"), "{error}");
    }
}
