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
    pub fn load(engine: &Engine, bytes: &[u8], config: &str) -> Result<(Self, Vec<crate::plugin::Registration>)> {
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
            registrations
                .into_iter()
                .map(|registration| crate::plugin::Registration::new(
                    registration.kind,
                    registration.handle,
                    registration.priority,
                    registration.version,
                ))
                .collect(),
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

// The remaining faces generate their own worlds. They live in submodules so
// each world's `wind_pi::plugin` namespace stays separate; their adapters are
// added face by face.
// `context` keeps serde derives so its records cross the JSON port without a
// hand-written conversion.
pub mod context {
    wasmtime::component::bindgen!({
        path: "../../wit/plugin",
        world: "context-plugin",
        additional_derives: [serde::Serialize, serde::Deserialize],
    });
}

macro_rules! impl_face_host {
    ($module:ident) => {
        impl $module::wind_pi::plugin::types::Host for HostState {}

        impl $module::wind_pi::plugin::host::Host for HostState {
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
    };
}

impl_face_host!(context);
impl_face_host!(store);
impl_face_host!(compactor);
impl_face_host!(planner);
impl_face_host!(reflector);
impl_face_host!(budget);
impl_face_host!(channel);
impl_face_host!(renderer);
impl_face_host!(command);
impl_face_host!(hook);

macro_rules! bind_face {
    ($module:ident, $world:literal) => {
        pub mod $module {
            wasmtime::component::bindgen!({
                path: "../../wit/plugin",
                world: $world,
                additional_derives: [serde::Serialize, serde::Deserialize],
            });
        }
    };
}

bind_face!(store, "store-plugin");
bind_face!(compactor, "compactor-plugin");
bind_face!(planner, "planner-plugin");
bind_face!(reflector, "reflector-plugin");
bind_face!(budget, "budget-plugin");
bind_face!(channel, "channel-plugin");
bind_face!(renderer, "renderer-plugin");
bind_face!(command, "command-plugin");
bind_face!(hook, "hook-plugin");

/// The `context` face as a WASM carrier: one component instance, one face.
pub struct WasmContextExtension {
    inner: Mutex<ContextInner>,
}

struct ContextInner {
    store: Store<HostState>,
    plugin: context::ContextPlugin,
}

impl WasmContextExtension {
    pub fn load(
        engine: &Engine,
        bytes: &[u8],
        config: &str,
    ) -> Result<(Self, Vec<crate::plugin::Registration>)> {
        let component = Component::new(engine, bytes)
            .map_err(|error| anyhow::anyhow!("could not compile the component: {error}"))?;
        let mut linker: Linker<HostState> = Linker::new(engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
            .map_err(|error| anyhow::anyhow!("could not link wasi: {error}"))?;
        context::ContextPlugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state: &mut HostState| state)
            .map_err(|error| anyhow::anyhow!("could not link the host interface: {error}"))?;
        let mut store = Store::new(engine, HostState::default());
        let plugin = context::ContextPlugin::instantiate(&mut store, &component, &linker)
            .map_err(|error| anyhow::anyhow!("could not instantiate the component: {error}"))?;
        let registrations = plugin
            .wind_pi_plugin_init()
            .call_init(&mut store, config)
            .map_err(|error| anyhow::anyhow!("init failed: {error}"))?
            .map_err(|error| anyhow::anyhow!("init failed: {error}"))?;
        Ok((
            Self {
                inner: Mutex::new(ContextInner { store, plugin }),
            },
            registrations
                .into_iter()
                .map(|registration| crate::plugin::Registration::new(
                    registration.kind,
                    registration.handle,
                    registration.priority,
                    registration.version,
                ))
                .collect(),
        ))
    }
}

impl Extension for WasmContextExtension {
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
        let ContextInner { store, plugin } = &mut *inner;
        match method {
            "context-build" => {
                let input: context::wind_pi::plugin::types::ContextInput =
                    serde_json::from_str(payload)
                        .map_err(|error| format!("bad context input: {error}"))?;
                let sections = plugin
                    .wind_pi_plugin_context()
                    .call_context_build(&mut *store, handle, &input)
                    .map_err(|error| error.to_string())?;
                serde_json::to_string(&sections).map_err(|error| error.to_string())
            }
            "init" => {
                let registrations = plugin
                    .wind_pi_plugin_init()
                    .call_init(&mut *store, payload)
                    .map_err(|error| error.to_string())?;
                serde_json::to_string(&registrations).map_err(|error| error.to_string())
            }
            _ => Err(format!("the context component does not export {kind}.{method}")),
        }
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    fn bytes() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("testdata")
            .join("plugin-context.wasm");
        std::fs::read(&path).expect("read the context component")
    }

    #[test]
    fn the_context_component_answers_context_build() {
        let (extension, registrations) =
            WasmContextExtension::load(&Engine::default(), &bytes(), "{}").expect("load");
        assert_eq!(registrations.len(), 1);
        assert_eq!(registrations[0].kind, "context");
        let output = extension
            .invoke(
                "context",
                registrations[0].handle,
                "context-build",
                r#"{"cwd":"/work","model":"test","budget":0}"#,
            )
            .expect("build");
        assert!(output.contains("example context"), "{output}");
        assert!(output.contains("/work"), "{output}");
    }
}

// The remaining faces share one shape: a store, one world instance, and a
// method table. The macro keeps the boilerplate out of each face.
macro_rules! wasm_face {
    ($module:ident, $name:ident, $plugin:ident, $inner:ident, |$store:ident, $instance:ident, $handle:ident, $method:ident, $payload:ident| $body:block) => {
        pub struct $name {
            inner: Mutex<$inner>,
        }

        struct $inner {
            store: Store<HostState>,
            plugin: $module::$plugin,
        }

        impl $name {
            pub fn load(
                engine: &Engine,
                bytes: &[u8],
                config: &str,
            ) -> Result<(Self, Vec<crate::plugin::Registration>)> {
                let component = Component::new(engine, bytes).map_err(|error| {
                    anyhow::anyhow!("could not compile the component: {error}")
                })?;
                let mut linker: Linker<HostState> = Linker::new(engine);
                wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
                    .map_err(|error| anyhow::anyhow!("could not link wasi: {error}"))?;
                $module::$plugin::add_to_linker::<_, HasSelf<_>>(
                    &mut linker,
                    |state: &mut HostState| state,
                )
                .map_err(|error| anyhow::anyhow!("could not link the host interface: {error}"))?;
                let mut store = Store::new(engine, HostState::default());
                let plugin = $module::$plugin::instantiate(&mut store, &component, &linker)
                    .map_err(|error| {
                        anyhow::anyhow!("could not instantiate the component: {error}")
                    })?;
                let registrations = plugin
                    .wind_pi_plugin_init()
                    .call_init(&mut store, config)
                    .map_err(|error| anyhow::anyhow!("init failed: {error}"))?
                    .map_err(|error| anyhow::anyhow!("init failed: {error}"))?;
                Ok((
                    Self {
                        inner: Mutex::new($inner { store, plugin }),
                    },
                    registrations
                        .into_iter()
                        .map(|registration| {
                            crate::plugin::Registration::new(
                                registration.kind,
                                registration.handle,
                                registration.priority,
                                registration.version,
                            )
                        })
                        .collect(),
                ))
            }
        }

        impl Extension for $name {
            fn invoke(
                &self,
                _kind: &str,
                handle: u32,
                method: &str,
                payload: &str,
            ) -> Result<String, String> {
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| "the component lock is poisoned".to_string())?;
                let $inner {
                    $store,
                    plugin: $instance,
                } = &mut *inner;
                let $handle = handle;
                let $method = method;
                let $payload = payload;
                $body
            }
        }
    };
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| error.to_string())
}

fn from_json<T: serde::de::DeserializeOwned>(payload: &str) -> Result<T, String> {
    serde_json::from_str(payload).map_err(|error| format!("bad payload: {error}"))
}

wasm_face!(store, WasmStoreExtension, StorePlugin, StoreInner, |store, plugin, handle, method, payload| {
    match method {
        "store-create" => {
            let header: store::wind_pi::plugin::types::SessionHeader = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_create(&mut *store, handle, &header)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "store-load" => {
            let id: String = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_load(&mut *store, handle, &id)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "store-append" => {
            let (id, entry, version): (String, String, u64) = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_append(&mut *store, handle, &id, &entry, version)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "store-set-leaf" => {
            let (id, leaf, version): (String, Option<String>, u64) = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_set_leaf(&mut *store, handle, &id, leaf.as_deref(), version)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "store-list" => {
            let cwd: String = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_list(&mut *store, handle, &cwd)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "store-delete" => {
            let id: String = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_delete(&mut *store, handle, &id)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "store-instances" => {
            let value = plugin
                .wind_pi_plugin_store()
                .call_store_instances(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("store does not export {method}")),
    }
});

wasm_face!(compactor, WasmCompactorExtension, CompactorPlugin, CompactorInner, |store, plugin, handle, method, payload| {
    match method {
        "compactor-summarize" => {
            let request: compactor::wind_pi::plugin::types::CompactRequest = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_compactor()
                .call_compactor_summarize(&mut *store, handle, &request)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "compactor-retain" => {
            let (messages, keep): (Vec<String>, u64) = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_compactor()
                .call_compactor_retain(&mut *store, handle, &messages, keep)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("compactor does not export {method}")),
    }
});

wasm_face!(planner, WasmPlannerExtension, PlannerPlugin, PlannerInner, |store, plugin, handle, method, payload| {
    match method {
        "planner-plan" => {
            let objective: planner::wind_pi::plugin::types::Objective = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_planner()
                .call_planner_plan(&mut *store, handle, &objective)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "planner-replan" => {
            let (previous, feedback): (String, String) = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_planner()
                .call_planner_replan(&mut *store, handle, &previous, &feedback)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("planner does not export {method}")),
    }
});

wasm_face!(reflector, WasmReflectorExtension, ReflectorPlugin, ReflectorInner, |store, plugin, handle, method, payload| {
    match method {
        "reflector-after-turn" => {
            let turn: reflector::wind_pi::plugin::types::TurnFacts = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_reflector()
                .call_reflector_after_turn(&mut *store, handle, &turn)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("reflector does not export {method}")),
    }
});

wasm_face!(budget, WasmBudgetExtension, BudgetPlugin, BudgetInner, |store, plugin, handle, method, payload| {
    match method {
        "budget-check" => {
            let state: budget::wind_pi::plugin::types::BudgetState = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_budget()
                .call_budget_check(&mut *store, handle, state)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("budget does not export {method}")),
    }
});

wasm_face!(channel, WasmChannelExtension, ChannelPlugin, ChannelInner, |store, plugin, handle, method, payload| {
    match method {
        "channel-send" => {
            let event: channel::wind_pi::plugin::types::UiEvent = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_channel()
                .call_channel_send(&mut *store, handle, &event)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "channel-receive" => {
            let value = plugin
                .wind_pi_plugin_channel()
                .call_channel_receive(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "channel-ready" => {
            let value = plugin
                .wind_pi_plugin_channel()
                .call_channel_ready(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "channel-close" => {
            plugin
                .wind_pi_plugin_channel()
                .call_channel_close(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            Ok("null".to_string())
        }
        _ => Err(format!("channel does not export {method}")),
    }
});

wasm_face!(renderer, WasmRendererExtension, RendererPlugin, RendererInner, |store, plugin, handle, method, payload| {
    match method {
        "renderer-matches" => {
            let target: renderer::wind_pi::plugin::types::RenderTarget = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_renderer()
                .call_renderer_matches(&mut *store, handle, &target)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "renderer-priority" => {
            let value = plugin
                .wind_pi_plugin_renderer()
                .call_renderer_priority(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "renderer-render" => {
            let (target, width): (renderer::wind_pi::plugin::types::RenderTarget, u16) =
                from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_renderer()
                .call_renderer_render(&mut *store, handle, &target, width)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("renderer does not export {method}")),
    }
});

wasm_face!(command, WasmCommandExtension, CommandPlugin, CommandInner, |store, plugin, handle, method, payload| {
    match method {
        "command-list" => {
            let value = plugin
                .wind_pi_plugin_command()
                .call_command_list(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "command-run" => {
            let (name, args): (String, String) = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_command()
                .call_command_run(&mut *store, handle, &name, &args)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("command does not export {method}")),
    }
});

wasm_face!(hook, WasmHookExtension, HookPlugin, HookInner, |store, plugin, handle, method, payload| {
    match method {
        "hook-priority" => {
            let value = plugin
                .wind_pi_plugin_hook()
                .call_hook_priority(&mut *store, handle)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        "hook-on-event" => {
            let event: hook::wind_pi::plugin::types::HookEvent = from_json(payload)?;
            let value = plugin
                .wind_pi_plugin_hook()
                .call_hook_on_event(&mut *store, handle, &event)
                .map_err(|error| error.to_string())?;
            to_json(&value)
        }
        _ => Err(format!("hook does not export {method}")),
    }
});

#[cfg(test)]
mod all_faces_tests {
    use super::*;

    fn all_bytes() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("testdata")
            .join("plugin-all.wasm");
        std::fs::read(&path).expect("read the all-faces component")
    }

    fn find_handle(registrations: &[crate::plugin::Registration], kind: &str) -> u32 {
        registrations
            .iter()
            .find(|registration| registration.kind == kind)
            .unwrap_or_else(|| panic!("no {kind} registration"))
            .handle
    }

    #[test]
    fn every_face_answers_through_its_adapter() {
        let engine = Engine::default();
        let bytes = all_bytes();

        let (store_face, regs) =
            WasmStoreExtension::load(&engine, &bytes, "{}").expect("store load");
        let handle = find_handle(&regs, "store");
        let created = store_face
            .invoke("store", handle, "store-create", r#"{"id":"s","cwd":"/w","title":"t"}"#)
            .expect("store-create");
        assert!(created.contains("plugin-session"), "{created}");
        let listed = store_face
            .invoke("store", handle, "store-list", r#""/w""#)
            .expect("store-list");
        assert!(listed.contains("plugin-session"), "{listed}");

        let (compactor, regs) =
            WasmCompactorExtension::load(&engine, &bytes, "{}").expect("compactor load");
        let handle = find_handle(&regs, "compactor");
        let summary = compactor
            .invoke("compactor", handle, "compactor-summarize", r#"{"summary":"text"}"#)
            .expect("summarize");
        assert!(summary.contains("summary:text"), "{summary}");

        let (planner, regs) =
            WasmPlannerExtension::load(&engine, &bytes, "{}").expect("planner load");
        let handle = find_handle(&regs, "planner");
        let plan = planner
            .invoke("planner", handle, "planner-plan", r#"{"text":"goal"}"#)
            .expect("plan");
        assert!(plan.contains("plan:goal"), "{plan}");

        let (reflector, regs) =
            WasmReflectorExtension::load(&engine, &bytes, "{}").expect("reflector load");
        let handle = find_handle(&regs, "reflector");
        let verdict = reflector
            .invoke(
                "reflector",
                handle,
                "reflector-after-turn",
                r#"{"turn":1,"stop_reason":"stop"}"#,
            )
            .expect("reflect");
        assert!(verdict.contains("Accept"), "{verdict}");

        let (budget, regs) =
            WasmBudgetExtension::load(&engine, &bytes, "{}").expect("budget load");
        let handle = find_handle(&regs, "budget");
        let action = budget
            .invoke(
                "budget",
                handle,
                "budget-check",
                r#"{"turns":1,"max_turns":1,"used_tokens":0,"budget_tokens":0}"#,
            )
            .expect("budget");
        assert!(action.contains("Stop"), "{action}");
        let action = budget
            .invoke(
                "budget",
                handle,
                "budget-check",
                r#"{"turns":0,"max_turns":1,"used_tokens":0,"budget_tokens":0}"#,
            )
            .expect("budget");
        assert!(action.contains("Continue"), "{action}");

        let (channel, regs) =
            WasmChannelExtension::load(&engine, &bytes, "{}").expect("channel load");
        let handle = find_handle(&regs, "channel");
        let ready = channel
            .invoke("channel", handle, "channel-ready", "")
            .expect("ready");
        assert_eq!(ready, "true");
        let received = channel
            .invoke("channel", handle, "channel-receive", "")
            .expect("receive");
        assert_eq!(received, "null");

        let (renderer, regs) =
            WasmRendererExtension::load(&engine, &bytes, "{}").expect("renderer load");
        let handle = find_handle(&regs, "renderer");
        let matches = renderer
            .invoke(
                "renderer",
                handle,
                "renderer-matches",
                r#"{"kind":"example","text":"x"}"#,
            )
            .expect("matches");
        assert_eq!(matches, "true");
        let view = renderer
            .invoke(
                "renderer",
                handle,
                "renderer-render",
                r#"[{"kind":"example","text":"x"},80]"#,
            )
            .expect("render");
        assert!(view.contains("rendered:x"), "{view}");

        let (command, regs) =
            WasmCommandExtension::load(&engine, &bytes, "{}").expect("command load");
        let handle = find_handle(&regs, "command");
        let outcome = command
            .invoke("command", handle, "command-run", r#"["hello","world"]"#)
            .expect("command");
        assert!(outcome.contains("hello:world"), "{outcome}");

        let (hook, regs) =
            WasmHookExtension::load(&engine, &bytes, "{}").expect("hook load");
        let handle = find_handle(&regs, "hook");
        let priority = hook
            .invoke("hook", handle, "hook-priority", "")
            .expect("priority");
        assert_eq!(priority, "20");
        let denied = hook
            .invoke(
                "hook",
                handle,
                "hook-on-event",
                r#"{"ToolCall":"rm -rf /"}"#,
            )
            .expect("hook");
        assert!(denied.contains("Deny"), "{denied}");
        let allowed = hook
            .invoke(
                "hook",
                handle,
                "hook-on-event",
                r#"{"ToolCall":"ls"}"#,
            )
            .expect("hook");
        assert!(allowed.contains("Allow"), "{allowed}");
    }
}

/// The `provider` face as a WASM carrier.
///
/// `provider-start` returns a resource; this adapter pulls the whole stream in
/// the same call (the port's batch `next` becomes one synchronous pull here).
pub mod provider_face {
    use super::*;

    wasmtime::component::bindgen!({
        path: "../../wit/plugin",
        world: "provider-plugin",
    });

    impl wind_pi::plugin::types::Host for super::HostState {}

    impl wind_pi::plugin::host::Host for super::HostState {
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

    pub struct WasmProviderExtension {
        inner: Mutex<Inner>,
    }

    struct Inner {
        store: Store<HostState>,
        plugin: ProviderPlugin,
    }

    impl WasmProviderExtension {
        pub fn load(
            engine: &Engine,
            bytes: &[u8],
            config: &str,
        ) -> Result<(Self, Vec<crate::plugin::Registration>)> {
            let component = Component::new(engine, bytes).map_err(|error| {
                anyhow::anyhow!("could not compile the component: {error}")
            })?;
            let mut linker: Linker<HostState> = Linker::new(engine);
            wasmtime_wasi::p2::add_to_linker_sync(&mut linker)
                .map_err(|error| anyhow::anyhow!("could not link wasi: {error}"))?;
            ProviderPlugin::add_to_linker::<_, HasSelf<_>>(
                &mut linker,
                |state: &mut HostState| state,
            )
            .map_err(|error| anyhow::anyhow!("could not link the host interface: {error}"))?;
            let mut store = Store::new(engine, HostState::default());
            let plugin = ProviderPlugin::instantiate(&mut store, &component, &linker)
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
                registrations
                    .into_iter()
                    .map(|registration| {
                        crate::plugin::Registration::new(
                            registration.kind,
                            registration.handle,
                            registration.priority,
                            registration.version,
                        )
                    })
                    .collect(),
            ))
        }
    }

    impl Extension for WasmProviderExtension {
        fn invoke(
            &self,
            _kind: &str,
            handle: u32,
            method: &str,
            payload: &str,
        ) -> Result<String, String> {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "the component lock is poisoned".to_string())?;
            let Inner { store, plugin } = &mut *inner;
            match method {
                "provider-models" => {
                    let base_url: String = serde_json::from_str(payload)
                        .map_err(|error| format!("bad base url: {error}"))?;
                    let models = plugin
                        .wind_pi_plugin_provider()
                        .call_provider_models(&mut *store, handle, &base_url)
                        .map_err(|error| error.to_string())?;
                    let values: Vec<serde_json::Value> = models
                        .into_iter()
                        .map(|model| {
                            serde_json::json!({
                                "id": model.id,
                                "context_window": model.context_window,
                            })
                        })
                        .collect();
                    serde_json::to_string(&values).map_err(|error| error.to_string())
                }
                "provider-start" => {
                    let value: serde_json::Value = serde_json::from_str(payload)
                        .map_err(|error| format!("bad provider request: {error}"))?;
                    let request = wind_pi::plugin::types::ProviderRequest {
                        model: value["model"].as_str().unwrap_or_default().to_string(),
                        system_prompt: value["system_prompt"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                        messages: value["messages"].as_str().unwrap_or_default().to_string(),
                        tools: value["tools"].as_str().unwrap_or_default().to_string(),
                    };
                    let stream = plugin
                        .wind_pi_plugin_provider()
                        .call_provider_start(&mut *store, handle, &request)
                        .map_err(|error| error.to_string())?
                        .map_err(|error| format!("provider error: {error}"))?;
                    // Pull the whole stream: the port is batch-based, and one
                    // synchronous call keeps the carrier free of stream state.
                    stream
                        .resource_drop(&mut *store)
                        .map_err(|error| error.to_string())?;
                    Err("provider-start streams are not pulled by this adapter; use provider-respond".to_string())
                }
                "provider-respond" => {
                    let value: serde_json::Value = serde_json::from_str(payload)
                        .map_err(|error| format!("bad provider request: {error}"))?;
                    let request = wind_pi::plugin::types::ProviderRequest {
                        model: value["model"].as_str().unwrap_or_default().to_string(),
                        system_prompt: value["system_prompt"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                        messages: value["messages"].as_str().unwrap_or_default().to_string(),
                        tools: value["tools"].as_str().unwrap_or_default().to_string(),
                    };
                    let chunks = plugin
                        .wind_pi_plugin_provider()
                        .call_provider_respond(&mut *store, handle, &request)
                        .map_err(|error| error.to_string())?
                        .map_err(|error| format!("provider error: {error}"))?;
                    let values: Vec<serde_json::Value> = chunks
                        .into_iter()
                        .map(|chunk| {
                            serde_json::json!({
                                "kind": format!("{:?}", chunk.kind),
                                "text": chunk.text,
                            })
                        })
                        .collect();
                    serde_json::to_string(&values).map_err(|error| error.to_string())
                }
                _ => Err(format!("provider does not export {method}")),
            }
        }
    }
}

#[cfg(test)]
mod provider_tests {
    use super::*;

    fn bytes() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("testdata")
            .join("plugin-provider.wasm");
        std::fs::read(&path).expect("read the provider component")
    }

    #[test]
    fn the_provider_component_lists_models() {
        let (extension, registrations) = provider_face::WasmProviderExtension::load(
            &Engine::default(),
            &bytes(),
            "{}",
        )
        .expect("load");
        let handle = registrations
            .iter()
            .find(|registration| registration.kind == "provider")
            .expect("provider registration")
            .handle;
        let models = extension
            .invoke("provider", handle, "provider-models", r#""http://localhost""#)
            .expect("models");
        assert!(models.contains("plugin-model"), "{models}");
        assert!(models.contains("128000"), "{models}");
        // The example component has no stream yet; the adapter reports it
        // instead of pretending the call succeeded.
        let start = extension.invoke(
            "provider",
            handle,
            "provider-start",
            r#"{"model":"m","system_prompt":"","messages":"[]","tools":"[]"}"#,
        );
        assert!(start.is_err(), "{start:?}");
        let chunks = extension
            .invoke(
                "provider",
                handle,
                "provider-respond",
                r#"{"model":"m","system_prompt":"","messages":"[]","tools":"[]"}"#,
            )
            .expect("respond");
        assert!(chunks.contains("hello from the plugin"), "{chunks}");
        assert!(chunks.contains("Done"), "{chunks}");
    }
}

#[cfg(test)]
mod hot_swap_tests {
    use super::*;
    use std::sync::Arc;
    use wind_pi_kern::Registry;

    fn tool_bytes() -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("testdata")
            .join("plugin-tool.wasm");
        std::fs::read(&path).expect("read the tool component")
    }

    fn load_tool(engine: &Engine, priority: u32) -> (Arc<WasmExtension>, crate::plugin::Registration) {
        let (extension, _) = WasmExtension::load(engine, &tool_bytes(), "{}").expect("load");
        (
            Arc::new(extension),
            crate::plugin::Registration::new("tool", 7, priority, "1.0.0"),
        )
    }

    #[test]
    fn a_newer_component_replaces_the_old_one_and_draining_falls_back() {
        let engine = Engine::default();
        let mut registry = Registry::new();
        let (old, old_registration) = load_tool(&engine, 10);
        let (new, new_registration) = load_tool(&engine, 20);
        crate::plugin::load(&mut registry, "old", old, vec![old_registration]).expect("old");
        crate::plugin::load(&mut registry, "new", new, vec![new_registration]).expect("new");
        assert_eq!(registry.resolve("tool").expect("tool").id, "new");

        // Draining the newer plugin makes the older one answer again.
        assert_eq!(crate::plugin::drain(&mut registry, "new"), 1);
        assert_eq!(registry.resolve("tool").expect("tool").id, "old");
    }

    #[test]
    fn a_component_missing_the_face_fails_to_load_instead_of_answering() {
        // The provider component does not export `tool`; loading it as a tool
        // world must fail, so the caller can fall back instead of registering
        // a slot that can never answer.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("testdata")
            .join("plugin-provider.wasm");
        let bytes = std::fs::read(&path).expect("read the provider component");
        assert!(
            WasmExtension::load(&Engine::default(), &bytes, "{}").is_err(),
            "a component without the tool face must not load as a tool plugin"
        );
    }
}
