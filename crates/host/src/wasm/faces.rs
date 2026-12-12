//! Loads components that export the 12-face WIT contract and adapts each face
//! to the kernel's typed port.
//!
//! The wt@2 components answer a different world (`bootstrap` + typed domains);
//! this module is the bridge for the 12-face world, so a plugin replaces a
//! built-in face without the kernel knowing where it came from.
//!
//! Each face gets its own `bindgen!` module: the generated `wind_pi:plugin`
//! types would collide if two worlds shared one module.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use wasmtime::component::{Component, Linker};
use wasmtime::{Engine, Store};

use wind_pi_kern::Extension;
use wind_pi_kern::ports::budget::{BudgetAction, BudgetPort, BudgetState};
use wind_pi_kern::ports::command::{CommandOutcome, CommandPort, CommandSpec, RunFuture};
use wind_pi_kern::ports::compactor::{CompactRequest, CompactorPort, SummarizeFuture};
use wind_pi_kern::ports::context::{ContextInput, ContextPort, Section};
use wind_pi_kern::ports::hook::{HookEvent, HookFuture, HookPort, HookVerdict};
use wind_pi_kern::ports::planner::{Objective, PlanFuture, PlannerPort};
use wind_pi_kern::ports::reflector::{ReflectorPort, TurnFacts, Verdict};
use wind_pi_kern::ports::renderer::{RenderTarget, RendererPort, Row, Span, View};
use wind_pi_kern::ports::store::{
    InstanceRow, SessionData, SessionHeader, SessionSummary, StoreError, StorePort,
};
use wind_pi_kern::ports::tool::{
    ImageData, RiskFuture, RiskTier, ToolCall, ToolFuture, ToolPort, ToolReply, ToolSpec,
};

use super::scope::Scope;
use super::shared::SharedHost;
use super::state::HostState;

pub mod worlds {
    macro_rules! world {
        ($name:ident, $wit:literal) => {
            pub mod $name {
                wasmtime::component::bindgen!({
                    path: "../../wit/plugin",
                    world: $wit,
                });
            }
        };
    }
    world!(budget, "budget-plugin");
    world!(reflector, "reflector-plugin");
    world!(context, "context-plugin");
    world!(command, "command-plugin");
    world!(hook, "hook-plugin");
    world!(compactor, "compactor-plugin");
    world!(planner, "planner-plugin");
    world!(store, "store-plugin");
    world!(renderer, "renderer-plugin");
    world!(tool, "tool-plugin");
}

/// Every world declares `types` (records only) and `host`. The traits are
/// generated per world, so each one is bridged separately.
macro_rules! bridge_host {
    ($m:ident) => {
        impl worlds::$m::wind_pi::plugin::types::Host for HostState {}

        impl worlds::$m::wind_pi::plugin::host::Host for HostState {
            /// A face adapter grants no capability: the component cannot reach
            /// the filesystem through a face it was permitted nothing on.
            fn call(
                &mut self,
                capability: String,
                _method: String,
                _payload: String,
            ) -> Result<String, String> {
                Err(format!(
                    "capability `{capability}` is not available to this face"
                ))
            }

            fn emit(&mut self, _topic: String, _payload: String) {}

            fn log(&mut self, level: String, message: String) {
                eprintln!("wind-pi face: {level}: {message}");
            }
        }
    };
}

bridge_host!(budget);
bridge_host!(reflector);
bridge_host!(context);
bridge_host!(command);
bridge_host!(hook);
bridge_host!(compactor);
bridge_host!(planner);
bridge_host!(store);
bridge_host!(renderer);
bridge_host!(tool);

fn new_state(id: &str) -> HostState {
    let scope = Scope::default();
    let shared = Arc::new(SharedHost::from_scope(&scope));
    HostState::new(
        id.to_string(),
        std::env::temp_dir(),
        scope,
        HashSet::new(),
        HashMap::new(),
        shared,
    )
}

/// Registers the WASI world a `wasm32-wasip2` component imports.
fn add_wasi(linker: &mut Linker<HostState>) -> Result<()> {
    use crate::wasm::bindings::wasi_bindings::wasi;
    use wasmtime::component::HasSelf;
    macro_rules! add {
        ($($module:ident)::+) => {
            wasi::$($module)::+::add_to_linker::<HostState, HasSelf<HostState>>(
                linker,
                |state| state,
            )
            .map_err(|error| anyhow::anyhow!(
                "could not register {}: {error}",
                stringify!($($module)::+)
            ))?;
        };
    }
    add!(clocks::monotonic_clock);
    add!(clocks::wall_clock);
    add!(io::error);
    add!(io::poll);
    add!(io::streams);
    add!(random::random);
    add!(random::insecure_seed);
    add!(cli::environment);
    add!(cli::exit);
    add!(cli::stdin);
    add!(cli::stdout);
    add!(cli::stderr);
    add!(cli::terminal_input);
    add!(cli::terminal_output);
    add!(cli::terminal_stdin);
    add!(cli::terminal_stdout);
    add!(cli::terminal_stderr);
    Ok(())
}

/// Compiles a component, adds the host imports, and instantiates one world.
macro_rules! instantiate {
    ($struct:ty, $engine:expr, $bytes:expr, $id:expr) => {{
        let component = Component::new($engine, $bytes)
            .map_err(|error| anyhow::anyhow!("{}: not a wasm component: {error}", $id))?;
        let mut linker = Linker::<HostState>::new($engine);
        add_wasi(&mut linker)?;
        use wasmtime::component::HasSelf;
        <$struct>::add_to_linker::<HostState, HasSelf<HostState>>(&mut linker, |state| state)
            .map_err(|error| anyhow::anyhow!("{}: host imports: {error}", $id))?;
        let mut store = Store::new($engine, new_state($id));
        store.set_fuel(50_000_000).ok();
        let plugin = <$struct>::instantiate(&mut store, &component, &linker)
            .map_err(|error| anyhow::anyhow!("{}: could not instantiate: {error}", $id))?;
        (store, plugin)
    }};
}

fn read_component(path: &std::path::Path) -> Result<(Engine, Vec<u8>, String)> {
    let engine = Engine::new(&wasmtime::Config::new())
        .map_err(|error| anyhow::anyhow!("could not create the wasm engine: {error}"))?;
    let bytes =
        std::fs::read(path).map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("component")
        .to_string();
    Ok((engine, bytes, id))
}

/// The string-dispatch carrier stored beside the typed view. A probe call is
/// answered so the loader can tell the slot is alive.
struct FaceExtension {
    id: String,
    kind: &'static str,
    methods: &'static [&'static str],
}

impl Extension for FaceExtension {
    fn invoke(
        &self,
        kind: &str,
        _handle: u32,
        method: &str,
        _payload: &str,
    ) -> Result<String, String> {
        if kind == self.kind && self.methods.contains(&method) {
            return Ok(format!("{} ready", self.id));
        }
        Err(format!(
            "face {kind} has no method {method} through this carrier"
        ))
    }
}

macro_rules! inner {
    ($name:ident, $plugin:ty) => {
        struct $name {
            store: Store<HostState>,
            plugin: $plugin,
        }
    };
}

// ---------------------------------------------------------------- budget

inner!(BudgetInner, worlds::budget::BudgetPlugin);

pub struct ComponentBudget {
    inner: Mutex<BudgetInner>,
    id: String,
}

impl ComponentBudget {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::budget::BudgetPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(BudgetInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered("budget")?;
        Ok(me)
    }

    fn ensure_registered(&mut self, face: &str) -> Result<()> {
        let entries = {
            let inner = self.inner.get_mut().expect("fresh");
            inner
                .plugin
                .wind_pi_plugin_init()
                .call_init(&mut inner.store, "")
                .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
                .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?
        };
        let ok = entries.iter().any(|entry| entry.kind == face);
        if !ok {
            anyhow::bail!("{}: the component does not register a {face} face", self.id);
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl BudgetPort for ComponentBudget {
    fn check(&self, state: &BudgetState) -> BudgetAction {
        let mut guard = self.inner.lock().expect("face lock");
        let BudgetInner { store, plugin } = &mut *guard;
        use worlds::budget::exports::wind_pi::plugin::budget::{
            BudgetAction as Wit, BudgetState as WitState,
        };
        let wit_state = WitState {
            turns: state.turns,
            max_turns: state.max_turns,
            used_tokens: state.used_tokens,
            budget_tokens: state.budget_tokens,
            wound_down: state.wound_down,
        };
        match plugin
            .wind_pi_plugin_budget()
            .call_budget_check(store, 0, wit_state)
        {
            Ok(Wit::Continue) => BudgetAction::Continue,
            Ok(Wit::WindDown(note)) => BudgetAction::WindDown(note),
            Ok(Wit::Stop(reason)) => BudgetAction::Stop(reason),
            Err(error) => BudgetAction::Stop(format!("{}: budget face trapped: {error}", self.id)),
        }
    }
}

// ------------------------------------------------------------- reflector

inner!(ReflectorInner, worlds::reflector::ReflectorPlugin);

pub struct ComponentReflector {
    inner: Mutex<ReflectorInner>,
    id: String,
}

impl ComponentReflector {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::reflector::ReflectorPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(ReflectorInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "reflector") {
            anyhow::bail!(
                "{}: the component does not register a reflector face",
                self.id
            );
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl ReflectorPort for ComponentReflector {
    fn after_turn(&self, turn: &TurnFacts) -> Verdict {
        let mut guard = self.inner.lock().expect("face lock");
        let ReflectorInner { store, plugin } = &mut *guard;
        use worlds::reflector::exports::wind_pi::plugin::reflector::{
            TurnFacts as WitFacts, Verdict as WitVerdict,
        };
        let facts = WitFacts {
            turn: turn.turn,
            stop_reason: turn.stop_reason.clone(),
            has_content: turn.has_content,
            tool_calls: turn.tool_calls,
            tried: turn.tried.clone(),
        };
        match plugin
            .wind_pi_plugin_reflector()
            .call_reflector_after_turn(store, 0, &facts)
        {
            Ok(WitVerdict::Accept) => Verdict::Accept,
            Ok(WitVerdict::Retry(note)) => Verdict::Retry(note),
            Ok(WitVerdict::Abandon(reason)) => Verdict::Abandon(reason),
            Err(error) => Verdict::Abandon(format!("{}: reflector face trapped: {error}", self.id)),
        }
    }
}

// --------------------------------------------------------------- context

inner!(ContextInner, worlds::context::ContextPlugin);

pub struct ComponentContext {
    inner: Mutex<ContextInner>,
    id: String,
}

impl ComponentContext {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::context::ContextPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(ContextInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "context") {
            anyhow::bail!(
                "{}: the component does not register a context face",
                self.id
            );
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl ContextPort for ComponentContext {
    fn build(&self, input: &ContextInput) -> Vec<Section> {
        let mut guard = self.inner.lock().expect("face lock");
        let ContextInner { store, plugin } = &mut *guard;
        use worlds::context::exports::wind_pi::plugin::context::ContextInput as WitInput;
        let wit_input = WitInput {
            cwd: input.cwd.clone(),
            model: input.model.clone(),
            budget: input.budget,
        };
        match plugin
            .wind_pi_plugin_context()
            .call_context_build(store, 0, &wit_input)
        {
            Ok(sections) => sections
                .into_iter()
                .map(|section| Section {
                    id: section.id,
                    content: section.content,
                    priority: section.priority,
                    tag: section.tag,
                    // A component cannot reserve budget: its sections are
                    // optional by definition, and a plugin that could not be
                    // dropped could crowd out the memory section.
                    reserved: false,
                })
                .collect(),
            Err(error) => {
                eprintln!("wind-pi: {} context face trapped: {error}", self.id);
                Vec::new()
            }
        }
    }
}

// --------------------------------------------------------------- command

inner!(CommandInner, worlds::command::CommandPlugin);

pub struct ComponentCommand {
    inner: Mutex<CommandInner>,
    id: String,
}

impl ComponentCommand {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::command::CommandPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(CommandInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "command") {
            anyhow::bail!(
                "{}: the component does not register a command face",
                self.id
            );
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl CommandPort for ComponentCommand {
    fn list(&self) -> Vec<CommandSpec> {
        let mut guard = self.inner.lock().expect("face lock");
        let CommandInner { store, plugin } = &mut *guard;
        match plugin.wind_pi_plugin_command().call_command_list(store, 0) {
            Ok(specs) => specs
                .into_iter()
                .map(|spec| CommandSpec {
                    name: spec.name,
                    description: spec.description,
                })
                .collect(),
            Err(error) => {
                eprintln!("wind-pi: {} command face trapped: {error}", self.id);
                Vec::new()
            }
        }
    }

    fn run<'a>(&'a self, name: &'a str, args: &'a str) -> RunFuture<'a> {
        // The call is synchronous inside the component; the future only
        // satisfies the async port shape.
        Box::pin(async move {
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let CommandInner { store, plugin } = &mut *guard;
                plugin
                    .wind_pi_plugin_command()
                    .call_command_run(store, 0, name, args)
            };
            match outcome {
                Ok(worlds::command::exports::wind_pi::plugin::command::CommandOutcome::Done(
                    text,
                )) => CommandOutcome::Done(text),
                Ok(worlds::command::exports::wind_pi::plugin::command::CommandOutcome::Error(
                    text,
                )) => CommandOutcome::Error(text),
                Err(error) => {
                    CommandOutcome::Error(format!("{}: command face trapped: {error}", self.id))
                }
            }
        })
    }
}

// ------------------------------------------------------------------ hook

inner!(HookInner, worlds::hook::HookPlugin);

pub struct ComponentHook {
    inner: Mutex<HookInner>,
    id: String,
}

impl ComponentHook {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::hook::HookPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(HookInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "hook") {
            anyhow::bail!("{}: the component does not register a hook face", self.id);
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl HookPort for ComponentHook {
    fn priority(&self) -> u32 {
        let mut guard = self.inner.lock().expect("face lock");
        let HookInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_hook()
            .call_hook_priority(store, 0)
            .unwrap_or(0)
    }

    fn on_event<'a>(&'a self, event: &'a HookEvent) -> HookFuture<'a> {
        Box::pin(async move {
            let wit_event = match event {
                HookEvent::ToolCall(text) => {
                    worlds::hook::exports::wind_pi::plugin::hook::HookEvent::ToolCall(text.clone())
                }
                HookEvent::ToolResult(text) => {
                    worlds::hook::exports::wind_pi::plugin::hook::HookEvent::ToolResult(
                        text.clone(),
                    )
                }
                HookEvent::BeforeRequest(text) => {
                    worlds::hook::exports::wind_pi::plugin::hook::HookEvent::BeforeRequest(
                        text.clone(),
                    )
                }
                HookEvent::AfterTurn(text) => {
                    worlds::hook::exports::wind_pi::plugin::hook::HookEvent::AfterTurn(text.clone())
                }
                HookEvent::BeforeCompact(text) => {
                    worlds::hook::exports::wind_pi::plugin::hook::HookEvent::BeforeCompact(
                        text.clone(),
                    )
                }
            };
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let HookInner { store, plugin } = &mut *guard;
                plugin
                    .wind_pi_plugin_hook()
                    .call_hook_on_event(store, 0, &wit_event)
            };
            match outcome {
                Ok(worlds::hook::exports::wind_pi::plugin::hook::HookVerdict::Allow) => {
                    HookVerdict::Allow
                }
                Ok(worlds::hook::exports::wind_pi::plugin::hook::HookVerdict::Modify(text)) => {
                    HookVerdict::Modify(text)
                }
                Ok(worlds::hook::exports::wind_pi::plugin::hook::HookVerdict::Deny(reason)) => {
                    HookVerdict::Deny(reason)
                }
                Err(error) => HookVerdict::Deny(format!("{}: hook face trapped: {error}", self.id)),
            }
        })
    }
}

// ------------------------------------------------------------- compactor

inner!(CompactorInner, worlds::compactor::CompactorPlugin);

pub struct ComponentCompactor {
    inner: Mutex<CompactorInner>,
    id: String,
}

impl ComponentCompactor {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::compactor::CompactorPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(CompactorInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "compactor") {
            anyhow::bail!(
                "{}: the component does not register a compactor face",
                self.id
            );
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl CompactorPort for ComponentCompactor {
    fn summarize<'a>(&'a self, request: &'a CompactRequest) -> SummarizeFuture<'a> {
        Box::pin(async move {
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let CompactorInner { store, plugin } = &mut *guard;
                use worlds::compactor::exports::wind_pi::plugin::compactor::CompactRequest as WitRequest;
                let wit = WitRequest {
                    summary: request.summary.clone(),
                };
                plugin
                    .wind_pi_plugin_compactor()
                    .call_compactor_summarize(store, 0, &wit)
            };
            // The import wraps the component's own `result` in a trap layer.
            match outcome {
                Ok(inner) => inner.map_err(|error| format!("{}: compactor face: {error}", self.id)),
                Err(trap) => Err(format!("{}: compactor face trapped: {trap}", self.id)),
            }
        })
    }

    fn retain(&self, messages: &[String], keep_recent: u64) -> Vec<String> {
        let mut guard = self.inner.lock().expect("face lock");
        let CompactorInner { store, plugin } = &mut *guard;
        match plugin.wind_pi_plugin_compactor().call_compactor_retain(
            store,
            0,
            messages,
            keep_recent,
        ) {
            Ok(kept) => kept,
            Err(error) => {
                eprintln!("wind-pi: {} compactor face trapped: {error}", self.id);
                messages.to_vec()
            }
        }
    }
}

// --------------------------------------------------------------- planner

inner!(PlannerInner, worlds::planner::PlannerPlugin);

pub struct ComponentPlanner {
    inner: Mutex<PlannerInner>,
    id: String,
}

impl ComponentPlanner {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::planner::PlannerPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(PlannerInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "planner") {
            anyhow::bail!(
                "{}: the component does not register a planner face",
                self.id
            );
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl PlannerPort for ComponentPlanner {
    fn plan<'a>(&'a self, objective: &'a Objective) -> PlanFuture<'a> {
        Box::pin(async move {
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let PlannerInner { store, plugin } = &mut *guard;
                use worlds::planner::exports::wind_pi::plugin::planner::Objective as WitObjective;
                let wit = WitObjective {
                    text: objective.text.clone(),
                };
                plugin
                    .wind_pi_plugin_planner()
                    .call_planner_plan(store, 0, &wit)
            };
            match outcome {
                Ok(inner) => inner.map_err(|error| format!("{}: planner face: {error}", self.id)),
                Err(trap) => Err(format!("{}: planner face trapped: {trap}", self.id)),
            }
        })
    }

    fn replan<'a>(&'a self, previous: &'a str, feedback: &'a str) -> PlanFuture<'a> {
        Box::pin(async move {
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let PlannerInner { store, plugin } = &mut *guard;
                plugin
                    .wind_pi_plugin_planner()
                    .call_planner_replan(store, 0, previous, feedback)
            };
            match outcome {
                Ok(inner) => inner.map_err(|error| format!("{}: planner face: {error}", self.id)),
                Err(trap) => Err(format!("{}: planner face trapped: {trap}", self.id)),
            }
        })
    }
}

// ----------------------------------------------------------------- store

inner!(StoreInner, worlds::store::StorePlugin);

pub struct ComponentStore {
    inner: Mutex<StoreInner>,
    id: String,
}

impl ComponentStore {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::store::StorePlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(StoreInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "store") {
            anyhow::bail!("{}: the component does not register a store face", self.id);
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

fn store_error(error: worlds::store::exports::wind_pi::plugin::store::StoreError) -> StoreError {
    use worlds::store::exports::wind_pi::plugin::store::StoreError as Wit;
    match error {
        Wit::NotFound => StoreError::NotFound,
        Wit::VersionConflict => StoreError::VersionConflict,
        Wit::Io => StoreError::Io,
    }
}

/// Unwraps the trap layer a component import adds around its own `result`.
macro_rules! store_call {
    ($expr:expr) => {
        match $expr {
            Ok(inner) => inner,
            Err(_) => return Err(StoreError::Io),
        }
    };
}

impl StorePort for ComponentStore {
    fn create(&self, header: &SessionHeader) -> Result<String, StoreError> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        use worlds::store::exports::wind_pi::plugin::store::SessionHeader as WitHeader;
        let wit = WitHeader {
            kind: header.kind.clone(),
            version: header.version,
            id: header.id.clone(),
            timestamp: header.timestamp.clone(),
            cwd: header.cwd.clone(),
            parent_session: header.parent_session.clone(),
        };
        let outcome = store_call!(
            plugin
                .wind_pi_plugin_store()
                .call_store_create(store, 0, &wit)
        );
        outcome.map_err(store_error)
    }

    fn load(&self, id: &str) -> Result<SessionData, StoreError> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        let outcome = store_call!(plugin.wind_pi_plugin_store().call_store_load(store, 0, id));
        outcome
            .map(|data| SessionData {
                header: SessionHeader {
                    kind: data.header.kind,
                    version: data.header.version,
                    id: data.header.id,
                    timestamp: data.header.timestamp,
                    cwd: data.header.cwd,
                    parent_session: data.header.parent_session,
                },
                entries: data.entries,
                leaf: data.leaf,
                version: data.version,
            })
            .map_err(store_error)
    }

    fn append(&self, id: &str, entry: &str, expect_version: u64) -> Result<u64, StoreError> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        let outcome = store_call!(plugin.wind_pi_plugin_store().call_store_append(
            store,
            0,
            id,
            entry,
            expect_version,
        ));
        outcome.map_err(store_error)
    }

    fn set_leaf(
        &self,
        id: &str,
        leaf: Option<&str>,
        expect_version: u64,
    ) -> Result<u64, StoreError> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        let outcome = store_call!(plugin.wind_pi_plugin_store().call_store_set_leaf(
            store,
            0,
            id,
            leaf,
            expect_version,
        ));
        outcome.map_err(store_error)
    }

    fn list(&self, cwd: &str) -> Result<Vec<SessionSummary>, StoreError> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        let outcome = store_call!(plugin.wind_pi_plugin_store().call_store_list(store, 0, cwd));
        outcome
            .map(|rows| {
                rows.into_iter()
                    .map(|row| SessionSummary {
                        id: row.id,
                        label: row.label,
                        name: row.name,
                        messages: row.messages,
                        updated_at: row.updated_at,
                    })
                    .collect()
            })
            .map_err(store_error)
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        let outcome = store_call!(
            plugin
                .wind_pi_plugin_store()
                .call_store_delete(store, 0, id)
        );
        outcome.map_err(store_error)
    }

    fn instances(&self) -> Vec<InstanceRow> {
        let mut guard = self.inner.lock().expect("face lock");
        let StoreInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_store()
            .call_store_instances(store, 0)
            .unwrap_or_default()
            .into_iter()
            .map(|row| InstanceRow {
                session_id: row.session_id,
                owner: row.owner,
                heartbeat: row.heartbeat,
            })
            .collect()
    }
}

// -------------------------------------------------------------- renderer

inner!(RendererInner, worlds::renderer::RendererPlugin);

pub struct ComponentRenderer {
    inner: Mutex<RendererInner>,
    id: String,
}

impl ComponentRenderer {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::renderer::RendererPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(RendererInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "renderer") {
            anyhow::bail!(
                "{}: the component does not register a renderer face",
                self.id
            );
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

impl RendererPort for ComponentRenderer {
    fn matches(&self, target: &RenderTarget) -> bool {
        let mut guard = self.inner.lock().expect("face lock");
        let RendererInner { store, plugin } = &mut *guard;
        use worlds::renderer::exports::wind_pi::plugin::renderer::RenderTarget as WitTarget;
        let wit = WitTarget {
            kind: target.kind.clone(),
            text: target.text.clone(),
        };
        plugin
            .wind_pi_plugin_renderer()
            .call_renderer_matches(store, 0, &wit)
            .unwrap_or(false)
    }

    fn priority(&self) -> u32 {
        let mut guard = self.inner.lock().expect("face lock");
        let RendererInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_renderer()
            .call_renderer_priority(store, 0)
            .unwrap_or(0)
    }

    fn render(&self, target: &RenderTarget, width: u16) -> View {
        let mut guard = self.inner.lock().expect("face lock");
        let RendererInner { store, plugin } = &mut *guard;
        use worlds::renderer::exports::wind_pi::plugin::renderer::RenderTarget as WitTarget;
        let wit = WitTarget {
            kind: target.kind.clone(),
            text: target.text.clone(),
        };
        match plugin
            .wind_pi_plugin_renderer()
            .call_renderer_render(store, 0, &wit, width)
        {
            Ok(view) => View {
                rows: view
                    .rows
                    .into_iter()
                    .map(|row| Row {
                        spans: row
                            .spans
                            .into_iter()
                            .map(|span| Span {
                                text: span.text,
                                color: span.color,
                                bold: span.bold,
                                dim: span.dim,
                                italic: span.italic,
                            })
                            .collect(),
                        indent: row.indent,
                    })
                    .collect(),
            },
            Err(error) => {
                eprintln!("wind-pi: {} renderer face trapped: {error}", self.id);
                View::default()
            }
        }
    }
}

// ------------------------------------------------------------------ tool

inner!(ToolInner, worlds::tool::ToolPlugin);

pub struct ComponentTool {
    inner: Mutex<ToolInner>,
    id: String,
}

impl ComponentTool {
    pub fn load(engine: &Engine, bytes: &[u8], id: &str) -> Result<Self> {
        let (store, plugin) = instantiate!(worlds::tool::ToolPlugin, engine, bytes, id);
        let mut me = Self {
            inner: Mutex::new(ToolInner { store, plugin }),
            id: id.to_string(),
        };
        me.ensure_registered()?;
        Ok(me)
    }

    fn ensure_registered(&mut self) -> Result<()> {
        let inner = self.inner.get_mut().expect("fresh");
        let entries = inner
            .plugin
            .wind_pi_plugin_init()
            .call_init(&mut inner.store, "")
            .map_err(|error| anyhow::anyhow!("{}: init failed: {error}", self.id))?
            .map_err(|error| anyhow::anyhow!("{}: init rejected: {error}", self.id))?;
        if !entries.iter().any(|entry| entry.kind == "tool") {
            anyhow::bail!("{}: the component does not register a tool face", self.id);
        }
        Ok(())
    }

    pub fn id(&self) -> &str {
        &self.id
    }
}

fn to_risk_tier(tier: worlds::tool::exports::wind_pi::plugin::tool::RiskTier) -> RiskTier {
    use worlds::tool::exports::wind_pi::plugin::tool::RiskTier as Wit;
    match tier {
        Wit::None => RiskTier::None,
        Wit::Low => RiskTier::Low,
        Wit::Medium => RiskTier::Medium,
        Wit::High => RiskTier::High,
        Wit::Critical => RiskTier::Critical,
    }
}

fn to_wit_call(call: &ToolCall) -> worlds::tool::exports::wind_pi::plugin::tool::ToolRequest {
    worlds::tool::exports::wind_pi::plugin::tool::ToolRequest {
        id: call.id.clone(),
        arguments: call.arguments.clone(),
        arguments_error: call.arguments_error.clone(),
    }
}

impl ToolPort for ComponentTool {
    fn list(&self) -> Vec<ToolSpec> {
        let mut guard = self.inner.lock().expect("face lock");
        let ToolInner { store, plugin } = &mut *guard;
        match plugin.wind_pi_plugin_tool().call_tool_list(store, 0) {
            Ok(specs) => specs
                .into_iter()
                .map(|spec| ToolSpec {
                    id: spec.id,
                    brief: spec.brief,
                    description: spec.description,
                    parameters: spec.parameters,
                })
                .collect(),
            Err(error) => {
                eprintln!("wind-pi: {} tool face trapped: {error}", self.id);
                Vec::new()
            }
        }
    }

    fn call<'a>(&'a self, call: &'a ToolCall) -> ToolFuture<'a> {
        Box::pin(async move {
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let ToolInner { store, plugin } = &mut *guard;
                plugin
                    .wind_pi_plugin_tool()
                    .call_tool_call(store, 0, &to_wit_call(call))
            };
            match outcome {
                Ok(Ok(reply)) => Ok(ToolReply {
                    content: reply.content,
                    is_error: reply.is_error,
                    details: reply.details,
                    images: reply
                        .images
                        .into_iter()
                        .map(|image| ImageData {
                            mime: image.mime,
                            data: image.data,
                        })
                        .collect(),
                }),
                Ok(Err(message)) => Ok(ToolReply::error(message)),
                Err(trap) => Err(format!("{}: tool face trapped: {trap}", self.id)),
            }
        })
    }

    fn risk(&self, tool: &str) -> RiskTier {
        let mut guard = self.inner.lock().expect("face lock");
        let ToolInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_tool()
            .call_tool_risk(store, 0, tool)
            .map(to_risk_tier)
            // A component that cannot answer must not look harmless.
            .unwrap_or(RiskTier::Critical)
    }

    fn call_risk<'a>(&'a self, call: &'a ToolCall) -> RiskFuture<'a> {
        Box::pin(async move {
            let outcome = {
                let mut guard = self.inner.lock().expect("face lock");
                let ToolInner { store, plugin } = &mut *guard;
                plugin
                    .wind_pi_plugin_tool()
                    .call_tool_call_risk(store, 0, &to_wit_call(call))
            };
            outcome.map(to_risk_tier).unwrap_or(RiskTier::Critical)
        })
    }

    fn summary(&self, tool: &str) -> String {
        let mut guard = self.inner.lock().expect("face lock");
        let ToolInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_tool()
            .call_tool_summary(store, 0, tool)
            .unwrap_or_else(|_| format!("{tool} ({})", self.id))
    }

    fn concurrency_safe(&self, tool: &str) -> bool {
        let mut guard = self.inner.lock().expect("face lock");
        let ToolInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_tool()
            .call_tool_concurrency_safe(store, 0, tool)
            // Unknown means "do not overlap".
            .unwrap_or(false)
    }

    fn prompt_section(&self, tool: &str) -> Option<String> {
        let mut guard = self.inner.lock().expect("face lock");
        let ToolInner { store, plugin } = &mut *guard;
        plugin
            .wind_pi_plugin_tool()
            .call_tool_prompt_section(store, 0, tool)
            .ok()
            .flatten()
    }
}

/// Loads a tool component once; the caller wraps each advertised spec as a
/// registry entry that shares this instance.
pub fn load_tool_port(path: &std::path::Path) -> Result<Arc<dyn ToolPort>> {
    let (engine, bytes, id) = read_component(path)?;
    Ok(Arc::new(ComponentTool::load(&engine, &bytes, &id)?))
}

// ------------------------------------------------------------- slot loaders

macro_rules! loader {
    ($name:ident, $face:literal, $methods:expr, $load:expr, $trait:ty) => {
        /// Loads one component file and returns a slot for its face.
        pub fn $name(path: &std::path::Path, priority: u32) -> Result<wind_pi_kern::Slot> {
            let (engine, bytes, id) = read_component(path)?;
            // Erase to the trait type: `with_typed` keys on `TypeId`, and
            // `Typed<ComponentReflector>` would not match `Typed<dyn ReflectorPort>`.
            let component: Arc<$trait> = Arc::new($load(&engine, &bytes, &id)?);
            Ok(wind_pi_kern::Slot::new(
                $face,
                &id,
                priority,
                0,
                Arc::new(FaceExtension {
                    id: id.clone(),
                    kind: $face,
                    methods: $methods,
                }),
            )
            .with_typed(component))
        }
    };
}

loader!(
    load_budget_slot,
    "budget",
    &["budget-check"],
    ComponentBudget::load,
    dyn BudgetPort
);
loader!(
    load_reflector_slot,
    "reflector",
    &["reflector-after-turn"],
    ComponentReflector::load,
    dyn ReflectorPort
);
loader!(
    load_context_slot,
    "context",
    &["context-build"],
    ComponentContext::load,
    dyn ContextPort
);
loader!(
    load_command_slot,
    "command",
    &["command-list"],
    ComponentCommand::load,
    dyn CommandPort
);
loader!(
    load_hook_slot,
    "hook",
    &["hook-priority"],
    ComponentHook::load,
    dyn HookPort
);
loader!(
    load_compactor_slot,
    "compactor",
    &["compactor-retain"],
    ComponentCompactor::load,
    dyn CompactorPort
);
loader!(
    load_planner_slot,
    "planner",
    &["planner-plan"],
    ComponentPlanner::load,
    dyn PlannerPort
);
/// Loads a store component once, for the process that both hosts sessions and
/// answers the registry. Two instances would each own their own memory, so the
/// caller must share this `Arc` instead of loading the same file twice.
pub fn load_store_port(path: &std::path::Path) -> Result<Arc<dyn StorePort>> {
    let (engine, bytes, id) = read_component(path)?;
    Ok(Arc::new(ComponentStore::load(&engine, &bytes, &id)?))
}

loader!(
    load_store_slot,
    "store",
    &["store-load"],
    ComponentStore::load,
    dyn StorePort
);
loader!(
    load_renderer_slot,
    "renderer",
    &["renderer-matches"],
    ComponentRenderer::load,
    dyn RendererPort
);
loader!(
    load_tool_slot,
    "tool",
    &["tool-list"],
    ComponentTool::load,
    dyn ToolPort
);

#[cfg(test)]
mod tests {
    use super::*;

    fn engine() -> Engine {
        Engine::new(&wasmtime::Config::new()).expect("engine")
    }

    fn sample(name: &str) -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../testdata")
            .join(format!("wt.{name}.wasm"))
    }

    #[test]
    fn a_component_answers_the_budget_face() {
        let bytes = std::fs::read(sample("budget-plugin")).expect("sample built");
        let face = ComponentBudget::load(&engine(), &bytes, "wt.budget-plugin").expect("load");
        let port: &dyn BudgetPort = &face;
        let under = BudgetState {
            turns: 4,
            max_turns: 10,
            used_tokens: 0,
            budget_tokens: 0,
            wound_down: false,
        };
        assert_eq!(port.check(&under), BudgetAction::Continue);
        let state = BudgetState { turns: 5, ..under };
        assert_eq!(
            port.check(&state),
            BudgetAction::WindDown("plugin: half the turn budget is used".to_string())
        );
        let mut wound = state;
        wound.wound_down = true;
        assert!(matches!(port.check(&wound), BudgetAction::Stop(_)));
    }

    #[test]
    fn a_component_answers_the_reflector_face() {
        let bytes = std::fs::read(sample("reflector-plugin")).expect("sample built");
        let face =
            ComponentReflector::load(&engine(), &bytes, "wt.reflector-plugin").expect("load");
        let port: &dyn ReflectorPort = &face;
        let facts = TurnFacts {
            turn: 1,
            stop_reason: "error".to_string(),
            has_content: true,
            tool_calls: 0,
            tried: Vec::new(),
        };
        assert_eq!(
            port.after_turn(&facts),
            Verdict::Retry("continue".to_string())
        );
        let mut tried = facts;
        tried.tried.push("continue".to_string());
        assert_eq!(port.after_turn(&tried), Verdict::Accept);
    }

    #[test]
    fn a_component_answers_the_context_face() {
        let bytes = std::fs::read(sample("context-plugin")).expect("sample built");
        let face = ComponentContext::load(&engine(), &bytes, "wt.context-plugin").expect("load");
        let sections = face.build(&ContextInput {
            cwd: "C:/work".to_string(),
            model: "m".to_string(),
            budget: 100,
        });
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].id, "plugin.workspace");
        assert!(sections[0].content.contains("C:/work"));
    }

    #[test]
    fn a_component_answers_the_command_face() {
        let bytes = std::fs::read(sample("command-plugin")).expect("sample built");
        let face = ComponentCommand::load(&engine(), &bytes, "wt.command-plugin").expect("load");
        assert_eq!(face.list()[0].name, "hello");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let outcome = runtime.block_on(face.run("hello", "world"));
        assert_eq!(outcome, CommandOutcome::Done("hello, world".to_string()));
    }

    #[test]
    fn a_component_answers_the_compactor_face() {
        let bytes = std::fs::read(sample("compactor-plugin")).expect("sample built");
        let face =
            ComponentCompactor::load(&engine(), &bytes, "wt.compactor-plugin").expect("load");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let summary = runtime
            .block_on(face.summarize(&CompactRequest {
                summary: "a\nb\nc\nd".to_string(),
            }))
            .expect("summary");
        assert!(summary.contains("compacted 4 line(s)"), "{summary}");
        let kept = face.retain(&["1".to_string(), "2".to_string(), "3".to_string()], 2);
        assert_eq!(kept, vec!["2".to_string(), "3".to_string()]);
    }

    #[test]
    fn a_component_answers_the_planner_face() {
        let bytes = std::fs::read(sample("planner-plugin")).expect("sample built");
        let face = ComponentPlanner::load(&engine(), &bytes, "wt.planner-plugin").expect("load");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let plan = runtime
            .block_on(face.plan(&Objective {
                text: "add a flag".to_string(),
            }))
            .expect("plan");
        assert!(plan.contains("\"nodes\""), "{plan}");
        let revised = runtime
            .block_on(face.replan(&plan, "better tests"))
            .expect("replan");
        assert!(revised.contains("better tests"), "{revised}");
    }

    #[test]
    fn a_component_answers_the_store_face() {
        let bytes = std::fs::read(sample("store-plugin")).expect("sample built");
        let face = ComponentStore::load(&engine(), &bytes, "wt.store-plugin").expect("load");
        let id = face
            .create(&SessionHeader {
                id: "s1".to_string(),
                cwd: "/w".to_string(),
                kind: "session".to_string(),
                version: 4,
                timestamp: "t".to_string(),
                parent_session: None,
            })
            .expect("create");
        assert_eq!(id, "s1");
        assert_eq!(
            face.append("s1", "{\"type\":\"message\"}", 0)
                .expect("append"),
            1
        );
        let loaded = face.load("s1").expect("load");
        assert_eq!(loaded.entries, vec!["{\"type\":\"message\"}".to_string()]);
        assert_eq!(loaded.version, 1);
        // A stale writer is refused instead of overwriting.
        assert_eq!(
            face.append("s1", "{}", 0).unwrap_err(),
            StoreError::VersionConflict
        );
        assert_eq!(face.set_leaf("s1", Some("e1"), 1).expect("leaf"), 2);
        assert_eq!(face.list("/w").expect("list").len(), 1);
        face.delete("s1").expect("delete");
        assert_eq!(face.load("s1").unwrap_err(), StoreError::NotFound);
    }

    #[test]
    fn a_component_answers_the_tool_face_for_each_tool() {
        let bytes = std::fs::read(sample("tool-plugin")).expect("sample built");
        let face = ComponentTool::load(&engine(), &bytes, "wt.tool-plugin").expect("load");
        let port: &dyn ToolPort = &face;

        let specs = port.list();
        assert_eq!(specs.len(), 2);
        assert!(specs.iter().any(|spec| spec.id == "plugin.echo"));

        // The tier is per tool, and one tool raises it from the arguments.
        assert_eq!(port.risk("plugin.echo"), RiskTier::Low);
        assert_eq!(port.risk("plugin.sweep"), RiskTier::Medium);
        assert_eq!(port.risk("plugin.unknown"), RiskTier::Critical);

        let plain = ToolCall {
            id: "plugin.sweep".to_string(),
            arguments: r#"{"path":"/tmp"}"#.to_string(),
            arguments_error: None,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        assert_eq!(runtime.block_on(port.call_risk(&plain)), RiskTier::Medium);
        let forced = ToolCall {
            arguments: r#"{"path":"/tmp","force":true}"#.to_string(),
            ..plain.clone()
        };
        assert_eq!(runtime.block_on(port.call_risk(&forced)), RiskTier::High);

        // Concurrency and prompt text are per tool too.
        assert!(port.concurrency_safe("plugin.echo"));
        assert!(!port.concurrency_safe("plugin.sweep"));
        assert!(port.prompt_section("plugin.echo").is_some());
        assert!(port.prompt_section("plugin.sweep").is_none());

        let reply = runtime
            .block_on(port.call(&ToolCall {
                id: "plugin.echo".to_string(),
                arguments: r#"{"text":"hi"}"#.to_string(),
                arguments_error: None,
            }))
            .expect("call");
        assert!(reply.content.contains("\"text\":\"hi\""));
        assert!(!reply.is_error);
    }

    #[test]
    fn a_component_answers_the_renderer_face() {
        let bytes = std::fs::read(sample("renderer-plugin")).expect("sample built");
        let face = ComponentRenderer::load(&engine(), &bytes, "wt.renderer-plugin").expect("load");
        let target = RenderTarget {
            kind: "diff".to_string(),
            text: "+added\n-removed\n context".to_string(),
        };
        assert!(face.matches(&target));
        assert_eq!(face.priority(), 50);
        let view = face.render(&target, 80);
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].spans[0].color.as_deref(), Some("diff-add"));
        assert_eq!(view.rows[1].spans[0].color.as_deref(), Some("diff-del"));
        assert!(view.rows[2].spans[0].dim);
        // Width clips by characters, not bytes.
        let narrow = face.render(&target, 2);
        assert_eq!(narrow.rows[0].spans[0].text, "+a");
        assert!(!face.matches(&RenderTarget {
            kind: "text".to_string(),
            text: String::new()
        }));
    }

    #[test]
    fn a_component_answers_the_hook_face() {
        let bytes = std::fs::read(sample("hook-plugin")).expect("sample built");
        let face = ComponentHook::load(&engine(), &bytes, "wt.hook-plugin").expect("load");
        assert_eq!(face.priority(), 100);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        assert_eq!(
            runtime.block_on(face.on_event(&HookEvent::BeforeRequest("{}".to_string()))),
            HookVerdict::Allow
        );
        assert!(matches!(
            runtime.block_on(face.on_event(&HookEvent::BeforeRequest("DENY-ME".to_string()))),
            HookVerdict::Deny(_)
        ));
    }
}
