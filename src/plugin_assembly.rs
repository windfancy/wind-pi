//! Built-in implementations of the plugin faces, wired through the kernel
//! registry so a built-in and an external plugin take the same path.
//!
//! This lives in the root crate because it needs both `base` (store, compaction)
//! and `feat` (budget, reflect, planner); `host` must not depend on `feat`.

use std::sync::Arc;

use wind_pi_base::session::store::InstanceRow;
use wind_pi_base::session::{SessionHeader as BaseHeader, SessionStore};
use wind_pi_feat::budget;
use wind_pi_feat::reflect::{self, Reflect, ReflectPolicy, Reflector, Tried};
use wind_pi_kern::assembly::{ComponentSpec, Manifest};
use wind_pi_kern::ports::budget::{BudgetAction, BudgetPort, BudgetState};
use wind_pi_kern::ports::reflector::{ReflectorPort, TurnFacts, Verdict};
use wind_pi_kern::ports::store::{
    InstanceRow as KernInstance, SessionData as KernData, SessionHeader as KernHeader, StoreError,
    StorePort,
};
use wind_pi_kern::{Extension, Registry, Slot};

use crate::settings::Settings;

/// A carrier that only answers string dispatch; typed views are attached per
/// slot where a kernel call site needs one.
struct BuiltinExtension;

impl Extension for BuiltinExtension {
    fn invoke(
        &self,
        kind: &str,
        handle: u32,
        method: &str,
        payload: &str,
    ) -> Result<String, String> {
        let _ = (handle, method, payload);
        Err(format!(
            "builtin face {kind} is reached through its typed port"
        ))
    }
}

// ---------------------------------------------------------------- store face

/// Adapts an existing `SessionStore` backend to the kernel's `StorePort`.
/// Entries cross as JSONL text, so an export stays byte-for-byte the store.
pub struct BuiltinStore {
    inner: Arc<dyn SessionStore>,
}

impl BuiltinStore {
    pub fn new(inner: Arc<dyn SessionStore>) -> Self {
        Self { inner }
    }
}

fn to_store_error(error: anyhow::Error) -> StoreError {
    use wind_pi_base::session::StoreError as BaseError;
    match error.downcast_ref::<BaseError>() {
        Some(BaseError::NotFound(_)) => StoreError::NotFound,
        Some(BaseError::Diverged { .. }) => StoreError::VersionConflict,
        Some(BaseError::Busy) | Some(BaseError::AlreadyExists(_)) | Some(BaseError::Corrupt(_)) => {
            StoreError::Io
        }
        None => StoreError::Io,
    }
}

impl StorePort for BuiltinStore {
    fn create(&self, header: &KernHeader) -> Result<String, StoreError> {
        let base = BaseHeader {
            kind: header.kind.clone(),
            version: header.version,
            id: header.id.clone(),
            timestamp: header.timestamp.clone(),
            cwd: header.cwd.clone(),
            parent_session: header.parent_session.clone(),
            leaf_id: None,
        };
        self.inner.create(&base).map_err(to_store_error)
    }

    fn load(&self, id: &str) -> Result<KernData, StoreError> {
        let data = self.inner.load(&id.to_string()).map_err(to_store_error)?;
        Ok(KernData {
            header: wind_pi_kern::ports::store::SessionHeader {
                kind: data.header.kind.clone(),
                version: data.header.version,
                id: data.header.id.clone(),
                timestamp: data.header.timestamp.clone(),
                cwd: data.header.cwd.clone(),
                parent_session: data.header.parent_session.clone(),
            },
            entries: data
                .entries
                .iter()
                .map(|entry| serde_json::to_string(entry).map_err(|_| StoreError::Io))
                .collect::<Result<Vec<_>, _>>()?,
            leaf: data.header.leaf_id.clone(),
            version: data.version,
        })
    }

    fn append(&self, id: &str, entry: &str, expect_version: u64) -> Result<u64, StoreError> {
        let decoded: wind_pi_base::session::SessionEntry =
            serde_json::from_str(entry).map_err(|_| StoreError::Io)?;
        self.inner
            .append(&id.to_string(), &decoded, expect_version)
            .map_err(to_store_error)
    }

    fn set_leaf(
        &self,
        id: &str,
        leaf: Option<&str>,
        expect_version: u64,
    ) -> Result<u64, StoreError> {
        self.inner
            .set_leaf(&id.to_string(), leaf, expect_version)
            .map_err(to_store_error)
    }

    fn list(
        &self,
        cwd: &str,
    ) -> Result<Vec<wind_pi_kern::ports::store::SessionSummary>, StoreError> {
        Ok(self
            .inner
            .list(cwd)
            .map_err(to_store_error)?
            .into_iter()
            .map(|row| wind_pi_kern::ports::store::SessionSummary {
                id: row.id,
                label: row.label,
                name: row.name,
                messages: row.messages as u64,
                updated_at: row.modified_ms,
            })
            .collect())
    }

    fn delete(&self, id: &str) -> Result<(), StoreError> {
        self.inner.delete(&id.to_string()).map_err(to_store_error)
    }

    fn instances(&self) -> Vec<KernInstance> {
        self.inner
            .instances()
            .unwrap_or_default()
            .into_iter()
            .map(|row: InstanceRow| KernInstance {
                session_id: row.instance.clone(),
                owner: row.instance,
                heartbeat: row.last_seen_ms,
            })
            .collect()
    }
}

// --------------------------------------------------------------- budget face

/// The rule budget as a pure port: state lives in `BudgetState`, not here.
pub struct BuiltinBudget;

impl BudgetPort for BuiltinBudget {
    fn check(&self, state: &BudgetState) -> BudgetAction {
        if state.max_turns == 0 || state.turns < state.max_turns {
            return BudgetAction::Continue;
        }
        if state.wound_down {
            return BudgetAction::Stop("turn budget reached".to_string());
        }
        BudgetAction::WindDown(budget::WIND_DOWN_NOTE.to_string())
    }
}

// ------------------------------------------------------------ reflector face

/// R1–R2 rules as a pure port; `Tried` snapshots travel in `TurnFacts`.
pub struct BuiltinReflector {
    mode: Reflector,
}

impl BuiltinReflector {
    pub fn new(mode: Reflector) -> Self {
        Self { mode }
    }
}

impl ReflectorPort for BuiltinReflector {
    fn after_turn(&self, turn: &TurnFacts) -> Verdict {
        if self.mode == Reflector::None {
            return Verdict::Accept;
        }
        let mut tried = Tried::with_claimed(&turn.tried);
        let facts = reflect::TurnFacts {
            stop_reason: parse_stop(&turn.stop_reason),
            has_content: turn.has_content,
            tool_calls: turn.tool_calls as usize,
        };
        match self.mode.after_turn(&facts, &mut tried) {
            Reflect::Accept => Verdict::Accept,
            Reflect::Retry(adjust) => Verdict::Retry(adjust.note().to_string()),
        }
    }
}

fn parse_stop(text: &str) -> wind_pi_base::types::StopReason {
    use wind_pi_base::types::StopReason;
    match text {
        "error" => StopReason::Error,
        "length" => StopReason::Length,
        "tool_use" => StopReason::ToolUse,
        "aborted" => StopReason::Aborted,
        "pending" => StopReason::Pending,
        _ => StopReason::Stop,
    }
}

// -------------------------------------------------------- async compactor/planner

use wind_pi_base::ai::types::{Message as AiMessage, Model as AiModel, now_millis};
use wind_pi_base::event::AssistantEvent;
use wind_pi_base::provider::{ChatRequest, Provider};
use wind_pi_kern::ports::compactor::{CompactRequest, CompactorPort, SummarizeFuture};
use wind_pi_kern::ports::planner::{Objective, PlanFuture, PlannerPort};

/// One-shot text answer from a provider, used by both async faces.
async fn ask<P: Provider>(
    provider: &P,
    model: &AiModel,
    system: &'static str,
    prompt: String,
) -> Result<String, String> {
    let messages = vec![AiMessage::User {
        content: prompt,
        images: Vec::new(),
        timestamp: now_millis(),
    }];
    let tools = Vec::new();
    let mut events = provider
        .stream(
            model,
            ChatRequest {
                system_prompt: system,
                messages: &messages,
                tools: &tools,
            },
        )
        .await
        .map_err(|error| format!("{error:#}"))?;
    let mut text = String::new();
    while let Some(event) = events.recv().await {
        if let AssistantEvent::TextDelta { delta } = event {
            text.push_str(&delta);
        }
    }
    Ok(text)
}

pub struct BuiltinCompactor {
    provider: Arc<crate::ai::AnyProvider>,
    model: AiModel,
}

impl BuiltinCompactor {
    pub fn new(provider: Arc<crate::ai::AnyProvider>, model: AiModel) -> Self {
        Self { provider, model }
    }
}

impl CompactorPort for BuiltinCompactor {
    fn summarize<'a>(&'a self, request: &'a CompactRequest) -> SummarizeFuture<'a> {
        Box::pin(ask(
            self.provider.as_ref(),
            &self.model,
            "You summarize coding conversations for context compaction. Reply with the summary only.",
            format!(
                "Summarize this conversation so another model can continue the work.\n\
                 Include goals, what was done, key decisions, current state and next steps.\n\
                 Be concise and complete; do not invent facts.\n\n<transcript>\n{}\n</transcript>",
                request.summary
            ),
        ))
    }

    fn retain(&self, messages: &[String], keep_recent: u64) -> Vec<String> {
        let keep = keep_recent as usize;
        if keep == 0 || messages.len() <= keep {
            return messages.to_vec();
        }
        messages[messages.len() - keep..].to_vec()
    }
}

pub struct BuiltinPlanner {
    provider: Arc<crate::ai::AnyProvider>,
    model: AiModel,
}

impl BuiltinPlanner {
    pub fn new(provider: Arc<crate::ai::AnyProvider>, model: AiModel) -> Self {
        Self { provider, model }
    }
}

impl PlannerPort for BuiltinPlanner {
    fn plan<'a>(&'a self, objective: &'a Objective) -> PlanFuture<'a> {
        Box::pin(ask(
            self.provider.as_ref(),
            &self.model,
            wind_pi_feat::planner::SYSTEM_PROMPT,
            format!(
                "Objective:\n{}\n\nBreak it into the ordered steps one coding agent will \
                 take. Reply with JSON only, no prose and no code fences.",
                objective.text
            ),
        ))
    }

    fn replan<'a>(&'a self, previous: &'a str, feedback: &'a str) -> PlanFuture<'a> {
        Box::pin(ask(
            self.provider.as_ref(),
            &self.model,
            wind_pi_feat::planner::SYSTEM_PROMPT,
            format!(
                "Revise the plan below. Reply with JSON only, no prose and no code fences.\n\
                 Plan:\n{previous}\n\nFeedback:\n{feedback}"
            ),
        ))
    }
}

// ------------------------------------------------------------------ hook/command

use wind_pi_kern::ports::command::{CommandOutcome, CommandPort, CommandSpec, RunFuture};
use wind_pi_kern::ports::hook::{HookEvent, HookFuture, HookPort, HookVerdict};

/// The default hook: allows everything. Installed so a face always resolves;
/// external hooks with higher priority run in front of it.
pub struct AllowAllHook;

impl HookPort for AllowAllHook {
    fn priority(&self) -> u32 {
        0
    }
    fn on_event<'a>(&'a self, _event: &'a HookEvent) -> HookFuture<'a> {
        Box::pin(async { HookVerdict::Allow })
    }
}

/// Runs installed hook faces by priority and applies the first deciding
/// verdict. `Modify` returns the rewritten payload for the caller to use.
pub async fn run_hooks(faces: &wind_pi_kern::Registry, event: HookEvent) -> Result<String, String> {
    let mut payload = match &event {
        HookEvent::ToolCall(text)
        | HookEvent::ToolResult(text)
        | HookEvent::BeforeRequest(text)
        | HookEvent::AfterTurn(text)
        | HookEvent::BeforeCompact(text) => text.clone(),
    };
    // The registry resolves one slot per face; hook chaining beyond the first
    // plugin is left to the carrier, which owns its own priority ordering.
    if let Some(hook) = faces.resolve_typed_arc::<dyn HookPort>("hook") {
        match hook.on_event(&event).await {
            HookVerdict::Allow => {}
            HookVerdict::Modify(text) => payload = text,
            HookVerdict::Deny(reason) => return Err(reason),
        }
    }
    Ok(payload)
}

/// The built-in command catalog: only commands whose logic is data (no panel
/// interaction) are exposed. `run` reports that they stay in the UI until a
/// plugin overrides the face — it never pretends to execute them.
pub struct BuiltinCommands {
    specs: Vec<CommandSpec>,
}

impl BuiltinCommands {
    pub fn bindable() -> Self {
        let names = [
            "help",
            "plan",
            "instances",
            "tree",
            "tools",
            "components",
            "memory",
            "skills",
            "compact",
            "new",
            "resume",
            "reload",
            "fork",
            "clone",
            "share",
            "trust",
            "hotkeys",
            "quit",
        ];
        Self {
            specs: names
                .iter()
                .map(|name| CommandSpec {
                    name: (*name).to_string(),
                    description: format!("built-in /{name}"),
                })
                .collect(),
        }
    }
}

impl CommandPort for BuiltinCommands {
    fn list(&self) -> Vec<CommandSpec> {
        self.specs.clone()
    }
    fn run<'a>(&'a self, name: &'a str, _args: &'a str) -> RunFuture<'a> {
        Box::pin(async move {
            if self.specs.iter().any(|spec| spec.name == name) {
                CommandOutcome::Done(format!("/{name} is handled by the interface"))
            } else {
                CommandOutcome::Error(format!("unknown command: {name}"))
            }
        })
    }
}

// ------------------------------------------------------------------ assembly

/// Installs one typed builtin face as a slot.
///
/// The caller must erase the value to its trait type (`Arc<dyn BudgetPort>`),
/// otherwise `resolve_typed::<dyn BudgetPort>()` will not find it: `Typed<T>`
/// uses `T`'s `TypeId`, which differs between `BuiltinBudget` and
/// `dyn BudgetPort`.
pub fn install_typed<T: ?Sized + Send + Sync + 'static>(
    registry: &mut Registry,
    kind: &str,
    id: &str,
    port: Arc<T>,
) {
    let slot = Slot::new(kind, id, 0, 0, Arc::new(BuiltinExtension)).with_typed(port);
    registry.install(slot);
}

/// What building the built-in faces produced.
pub struct Built {
    pub registry: Registry,
    /// Face overrides that named an unknown built-in: reported to the caller.
    pub warnings: Vec<String>,
}

/// Builds the registry of typed built-in faces from `settings.faces`.
///
/// Only faces with a typed built-in are installed; the remaining faces keep
/// their existing concrete paths until their adapters land. An unknown entry
/// is a warning, not a failure: a plugin may answer that face later.
pub fn build_registry(
    settings: &Settings,
    store: Arc<dyn SessionStore>,
    provider: Arc<crate::ai::AnyProvider>,
    model: AiModel,
) -> Built {
    build_registry_with(settings, store, provider, model, None)
}

/// Same, but reusing a store face the caller already loaded.
///
/// The session manager and the registry must share one component instance:
/// each wasm instance owns its own memory, so loading the file twice would
/// give the writer and the reader different stores.
pub fn build_registry_with(
    settings: &Settings,
    store: Arc<dyn SessionStore>,
    provider: Arc<crate::ai::AnyProvider>,
    model: AiModel,
    preloaded_store: Option<Arc<dyn StorePort>>,
) -> Built {
    let mut registry = Registry::new();
    let mut warnings = Vec::new();

    let chosen = |face: &str| -> String {
        settings
            .faces
            .as_ref()
            .and_then(|faces| faces.get(face))
            .cloned()
            .unwrap_or_else(|| default_id(face).to_string())
    };

    // store
    let store_id = chosen("store");
    if let Some(port) = preloaded_store {
        install_typed(&mut registry, "store", &store_id, port);
    } else if store_id == "builtin.sqlite" || store_id == "builtin.jsonl" {
        let port: Arc<dyn StorePort> = Arc::new(BuiltinStore::new(store));
        install_typed(&mut registry, "store", &store_id, port);
    } else if let Some(path) = store_id.strip_prefix("wasm:") {
        match wind_pi_host::wasm::faces::load_store_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("store: {error}")),
        }
    } else {
        warnings.push(format!("store: unknown built-in {store_id}"));
    }

    // budget
    let budget_id = chosen("budget");
    if budget_id == "builtin.budget" {
        let port: Arc<dyn BudgetPort> = Arc::new(BuiltinBudget);
        install_typed(&mut registry, "budget", &budget_id, port);
    } else if let Some(path) = budget_id.strip_prefix("wasm:") {
        // A real 12-face component: the host adapts its export to the same
        // typed port a built-in answers.
        match wind_pi_host::wasm::faces::load_budget_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("budget: {error}")),
        }
    } else {
        warnings.push(format!("budget: unknown built-in {budget_id}"));
    }

    // reflector
    let reflector_id = chosen("reflector");
    if reflector_id == "builtin.reflector" {
        let mode = settings
            .reflector
            .as_deref()
            .and_then(wind_pi_base::modes::Reflector::parse)
            .unwrap_or(wind_pi_base::modes::Reflector::Rule);
        let port: Arc<dyn ReflectorPort> = Arc::new(BuiltinReflector::new(mode));
        install_typed(&mut registry, "reflector", &reflector_id, port);
    } else if let Some(path) = reflector_id.strip_prefix("wasm:") {
        match wind_pi_host::wasm::faces::load_reflector_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("reflector: {error}")),
        }
    } else {
        warnings.push(format!("reflector: unknown built-in {reflector_id}"));
    }

    // renderer: only installed when a component is named; the TUI keeps its
    // own renderers until the drawing path resolves this face.
    if let Some(path) = settings
        .faces
        .as_ref()
        .and_then(|faces| faces.get("renderer"))
        .and_then(|spec| spec.strip_prefix("wasm:"))
    {
        match wind_pi_host::wasm::faces::load_renderer_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("renderer: {error}")),
        }
    }

    // context: only installed when a component is named; no built-in adapter
    // exists yet, and the host keeps its direct section builders.
    if let Some(path) = settings
        .faces
        .as_ref()
        .and_then(|faces| faces.get("context"))
        .and_then(|spec| spec.strip_prefix("wasm:"))
    {
        match wind_pi_host::wasm::faces::load_context_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("context: {error}")),
        }
    }

    // compactor
    let compactor_id = chosen("compactor");
    if compactor_id == "builtin.compactor" {
        let port: Arc<dyn CompactorPort> =
            Arc::new(BuiltinCompactor::new(provider.clone(), model.clone()));
        install_typed(&mut registry, "compactor", &compactor_id, port);
    } else if let Some(path) = compactor_id.strip_prefix("wasm:") {
        match wind_pi_host::wasm::faces::load_compactor_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("compactor: {error}")),
        }
    } else {
        warnings.push(format!("compactor: unknown built-in {compactor_id}"));
    }

    // planner
    let planner_id = chosen("planner");
    if planner_id == "builtin.planner" {
        let port: Arc<dyn PlannerPort> = Arc::new(BuiltinPlanner::new(provider, model));
        install_typed(&mut registry, "planner", &planner_id, port);
    } else if let Some(path) = planner_id.strip_prefix("wasm:") {
        match wind_pi_host::wasm::faces::load_planner_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("planner: {error}")),
        }
    } else {
        warnings.push(format!("planner: unknown built-in {planner_id}"));
    }

    // hook
    let hook_id = chosen("hook");
    if hook_id == "builtin.hook" {
        let port: Arc<dyn HookPort> = Arc::new(AllowAllHook);
        install_typed(&mut registry, "hook", &hook_id, port);
    } else if let Some(path) = hook_id.strip_prefix("wasm:") {
        match wind_pi_host::wasm::faces::load_hook_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("hook: {error}")),
        }
    } else {
        warnings.push(format!("hook: unknown built-in {hook_id}"));
    }

    // command
    let command_id = chosen("command");
    if command_id == "builtin.command" {
        let port: Arc<dyn CommandPort> = Arc::new(BuiltinCommands::bindable());
        install_typed(&mut registry, "command", &command_id, port);
    } else if let Some(path) = command_id.strip_prefix("wasm:") {
        match wind_pi_host::wasm::faces::load_command_slot(std::path::Path::new(path), 10) {
            Ok(slot) => registry.install(slot),
            Err(error) => warnings.push(format!("command: {error}")),
        }
    } else {
        warnings.push(format!("command: unknown built-in {command_id}"));
    }

    Built { registry, warnings }
}

/// Generates a plan outline through the planner face when one is installed.
/// Returns `None` when no face is present, so callers keep their direct path.
pub async fn plan_via_face(
    faces: &wind_pi_kern::Registry,
    objective: &str,
) -> Option<Result<String, String>> {
    let port = faces.resolve_typed_arc::<dyn PlannerPort>("planner")?;
    Some(
        port.plan(&Objective {
            text: objective.to_string(),
        })
        .await,
    )
}

/// Generates a compaction summary through the compactor face when installed.
pub async fn summarize_via_face(
    faces: &wind_pi_kern::Registry,
    transcript: &str,
) -> Option<Result<String, String>> {
    let port = faces.resolve_typed_arc::<dyn CompactorPort>("compactor")?;
    Some(
        port.summarize(&CompactRequest {
            summary: transcript.to_string(),
        })
        .await,
    )
}

/// Converts the generic `faces` setting into the kernel manifest. The kernel
/// only sees face→id pairs, never the settings file format.
pub fn manifest(settings: &Settings) -> Manifest {
    let core = settings
        .faces
        .as_ref()
        .map(|faces| {
            faces
                .iter()
                .map(|(face, id)| (face.clone(), id.clone()))
                .collect()
        })
        .unwrap_or_default();
    Manifest {
        core,
        components: Vec::<ComponentSpec>::new(),
    }
}

/// The default id for a face when `settings.faces` does not override it.
pub fn default_id(face: &str) -> &'static str {
    match face {
        "store" => "builtin.sqlite",
        "budget" => "builtin.budget",
        "reflector" => "builtin.reflector",
        "compactor" => "builtin.compactor",
        "planner" => "builtin.planner",
        "hook" => "builtin.hook",
        "command" => "builtin.command",
        _ => "builtin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn budget_port_is_pure_over_state() {
        let port = BuiltinBudget;
        let base = BudgetState {
            turns: 5,
            max_turns: 2,
            used_tokens: 0,
            budget_tokens: 0,
            wound_down: false,
        };
        assert_eq!(
            port.check(&base),
            BudgetAction::WindDown(budget::WIND_DOWN_NOTE.to_string())
        );
        let mut wound = base;
        wound.wound_down = true;
        assert!(matches!(port.check(&wound), BudgetAction::Stop(_)));
        let mut under = base;
        under.turns = 1;
        assert_eq!(port.check(&under), BudgetAction::Continue);
    }

    #[test]
    fn reflector_uses_content_and_tool_count() {
        let port = BuiltinReflector::new(Reflector::Rule);
        let base = TurnFacts {
            turn: 0,
            stop_reason: "length".to_string(),
            has_content: false,
            tool_calls: 0,
            tried: Vec::new(),
        };
        assert!(matches!(port.after_turn(&base), Verdict::Retry(_)));
        let mut with_tools = base.clone();
        with_tools.tool_calls = 1;
        assert_eq!(port.after_turn(&with_tools), Verdict::Accept);
        let mut claimed = base;
        claimed.tried.push("shorter".to_string());
        assert_eq!(port.after_turn(&claimed), Verdict::Accept);
    }

    #[test]
    fn builtin_hooks_allow_and_commands_list_bindable() {
        use tokio::runtime::Runtime;
        let mut registry = Registry::new();
        let hook: Arc<dyn HookPort> = Arc::new(AllowAllHook);
        install_typed(&mut registry, "hook", "builtin.hook", hook);
        let command: Arc<dyn CommandPort> = Arc::new(BuiltinCommands::bindable());
        install_typed(&mut registry, "command", "builtin.command", command);

        let rt = Runtime::new().unwrap();
        let payload = rt
            .block_on(run_hooks(
                &registry,
                HookEvent::BeforeRequest("{}".to_string()),
            ))
            .unwrap();
        assert_eq!(payload, "{}");

        let cmd = registry
            .resolve_typed::<dyn CommandPort>("command")
            .unwrap();
        assert!(cmd.list().iter().any(|spec| spec.name == "plan"));
        assert!(matches!(
            rt.block_on(cmd.run("nope", "")),
            CommandOutcome::Error(_)
        ));
    }

    struct ExternalBudget(u32);
    impl Extension for ExternalBudget {
        fn invoke(
            &self,
            _kind: &str,
            _handle: u32,
            _method: &str,
            _payload: &str,
        ) -> Result<String, String> {
            Ok("external".to_string())
        }
    }
    impl BudgetPort for ExternalBudget {
        fn check(&self, _state: &BudgetState) -> BudgetAction {
            BudgetAction::Stop(format!("external {}", self.0))
        }
    }

    #[test]
    fn a_faces_entry_can_point_at_a_wasm_component() {
        use wind_pi_base::settings::Settings;
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/wt.budget-plugin.wasm"
        );
        let settings = Settings {
            faces: Some(
                [("budget".to_string(), format!("wasm:{path}"))]
                    .into_iter()
                    .collect(),
            ),
            ..Settings::default()
        };
        let model = settings.to_model();
        let provider = Arc::new(
            crate::ai::AnyProvider::for_model(None, "http://127.0.0.1:1", &model.id).unwrap(),
        );
        let built = build_registry(&settings, Arc::new(NoopStore), provider, model);
        assert!(built.warnings.is_empty(), "{:?}", built.warnings);
        let port = built
            .registry
            .resolve_typed::<dyn BudgetPort>("budget")
            .expect("the component answers the budget face");
        let state = BudgetState {
            turns: 5,
            max_turns: 10,
            used_tokens: 0,
            budget_tokens: 0,
            wound_down: false,
        };
        assert_eq!(
            port.check(&state),
            BudgetAction::WindDown("plugin: half the turn budget is used".to_string())
        );
    }

    #[test]
    fn four_faces_can_point_at_wasm_components_at_once() {
        use wind_pi_base::settings::Settings;
        let asset = |name: &str| {
            format!(
                "wasm:{}",
                concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/").to_string()
                    + "wt."
                    + name
                    + ".wasm"
            )
        };
        let settings = Settings {
            faces: Some(
                [
                    ("reflector".to_string(), asset("reflector-plugin")),
                    ("context".to_string(), asset("context-plugin")),
                    ("command".to_string(), asset("command-plugin")),
                    ("hook".to_string(), asset("hook-plugin")),
                ]
                .into_iter()
                .collect(),
            ),
            ..Settings::default()
        };
        let model = settings.to_model();
        let provider = Arc::new(
            crate::ai::AnyProvider::for_model(None, "http://127.0.0.1:1", &model.id).unwrap(),
        );
        let built = build_registry(&settings, Arc::new(NoopStore), provider, model);
        assert!(built.warnings.is_empty(), "{:?}", built.warnings);

        let reflector = built
            .registry
            .resolve_typed::<dyn ReflectorPort>("reflector")
            .expect("reflector face");
        let facts = TurnFacts {
            turn: 1,
            stop_reason: "error".to_string(),
            has_content: true,
            tool_calls: 0,
            tried: Vec::new(),
        };
        assert_eq!(
            reflector.after_turn(&facts),
            Verdict::Retry("continue".to_string())
        );

        let context = built
            .registry
            .resolve_typed::<dyn wind_pi_kern::ports::context::ContextPort>("context")
            .expect("context face");
        let sections = context.build(&wind_pi_kern::ports::context::ContextInput {
            cwd: "C:/w".to_string(),
            model: "m".to_string(),
            budget: 10,
        });
        assert_eq!(sections[0].id, "plugin.workspace");

        let command = built
            .registry
            .resolve_typed::<dyn CommandPort>("command")
            .expect("command face");
        assert_eq!(command.list()[0].name, "hello");

        let hook = built
            .registry
            .resolve_typed::<dyn HookPort>("hook")
            .expect("hook face");
        let outcome = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(hook.on_event(
                            &wind_pi_kern::ports::hook::HookEvent::BeforeRequest(
                                "DENY-ME".to_string(),
                            ),
                        ))
                })
                .join()
                .unwrap()
        });
        assert!(matches!(
            outcome,
            wind_pi_kern::ports::hook::HookVerdict::Deny(_)
        ));
    }

    #[test]
    fn store_compactor_and_planner_can_point_at_components() {
        use wind_pi_base::settings::Settings;
        let asset = |name: &str| {
            format!(
                "wasm:{}",
                concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/").to_string()
                    + "wt."
                    + name
                    + ".wasm"
            )
        };
        let settings = Settings {
            faces: Some(
                [
                    ("store".to_string(), asset("store-plugin")),
                    ("compactor".to_string(), asset("compactor-plugin")),
                    ("planner".to_string(), asset("planner-plugin")),
                    ("renderer".to_string(), asset("renderer-plugin")),
                ]
                .into_iter()
                .collect(),
            ),
            ..Settings::default()
        };
        let model = settings.to_model();
        let provider = Arc::new(
            crate::ai::AnyProvider::for_model(None, "http://127.0.0.1:1", &model.id).unwrap(),
        );
        let built = build_registry(&settings, Arc::new(NoopStore), provider, model);
        assert!(built.warnings.is_empty(), "{:?}", built.warnings);

        let store = built
            .registry
            .resolve_typed::<dyn StorePort>("store")
            .expect("store face");
        store
            .create(&wind_pi_kern::ports::store::SessionHeader {
                kind: "session".to_string(),
                version: 4,
                id: "x".to_string(),
                timestamp: "t".to_string(),
                cwd: "/w".to_string(),
                parent_session: None,
            })
            .expect("create through the component");
        assert_eq!(store.append("x", "{}", 0).expect("append"), 1);

        let compactor = built
            .registry
            .resolve_typed::<dyn CompactorPort>("compactor")
            .expect("compactor face");
        assert_eq!(
            compactor.retain(&["a".to_string(), "b".to_string()], 1),
            vec!["b".to_string()]
        );

        let renderer = built
            .registry
            .resolve_typed::<dyn wind_pi_kern::ports::renderer::RendererPort>("renderer")
            .expect("renderer face");
        let target = wind_pi_kern::ports::renderer::RenderTarget {
            kind: "diff".to_string(),
            text: "+x\n-y".to_string(),
        };
        assert!(renderer.matches(&target));
        assert_eq!(renderer.render(&target, 80).rows.len(), 2);

        let planner = built
            .registry
            .resolve_typed::<dyn PlannerPort>("planner")
            .expect("planner face");
        let plan = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(planner.plan(&wind_pi_kern::ports::planner::Objective {
                            text: "do it".to_string(),
                        }))
                })
                .join()
                .unwrap()
        });
        assert!(plan.unwrap().contains("\"nodes\""));
    }

    #[test]
    fn a_plugin_renderer_outranks_the_builtins() {
        use wind_pi_base::settings::Settings;
        let path = format!(
            "wasm:{}",
            concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/").to_string()
                + "wt.renderer-plugin.wasm"
        );
        let settings = Settings {
            faces: Some([("renderer".to_string(), path)].into_iter().collect()),
            ..Settings::default()
        };
        let model = settings.to_model();
        let provider = Arc::new(
            crate::ai::AnyProvider::for_model(None, "http://127.0.0.1:1", &model.id).unwrap(),
        );
        let built = build_registry(&settings, Arc::new(NoopStore), provider, model);
        assert!(built.warnings.is_empty(), "{:?}", built.warnings);

        let set = wind_pi_ui::renderers::with_faces(&built.registry);
        // The component claims `diff` at priority 50, above markdown (10) and
        // plain (0), so it renders the target.
        let view = set.render("diff", "+added\n-removed", 80);
        assert_eq!(view.rows[0].spans[0].color.as_deref(), Some("diff-add"));
        assert_eq!(view.rows[1].spans[0].color.as_deref(), Some("diff-del"));
        // Markdown still goes to the built-in renderer.
        let markdown = set.render("markdown", "## Title\n", 0);
        assert!(
            markdown
                .rows
                .iter()
                .flat_map(|row| &row.spans)
                .any(|span| span.text.contains("Title"))
        );
    }

    #[test]
    fn a_preloaded_store_is_shared_with_the_registry() {
        use wind_pi_base::settings::Settings;
        let path = format!(
            "wasm:{}",
            concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/").to_string() + "wt.store-plugin.wasm"
        );
        let settings = Settings {
            faces: Some([("store".to_string(), path.clone())].into_iter().collect()),
            ..Settings::default()
        };
        let model = settings.to_model();
        let provider = Arc::new(
            crate::ai::AnyProvider::for_model(None, "http://127.0.0.1:1", &model.id).unwrap(),
        );

        // The session manager path: one instance, adapted to `SessionStore`.
        let file = std::path::Path::new(path.strip_prefix("wasm:").unwrap());
        let port = wind_pi_host::wasm::faces::load_store_port(file).expect("load once");
        let sessions = crate::store_bridge::PortSessionStore::new(port.clone());
        let base = Arc::new(NoopStore);
        let built = build_registry_with(&settings, base, provider, model, Some(port));

        let header = wind_pi_base::session::SessionHeader {
            kind: "session".to_string(),
            version: 4,
            id: "shared".to_string(),
            timestamp: "t".to_string(),
            cwd: "/w".to_string(),
            parent_session: None,
            leaf_id: None,
        };
        use wind_pi_base::session::store::SessionStore as _;
        sessions
            .create(&header)
            .expect("create through the session path");

        // The registry answers from the same instance, so it sees the session.
        let face = built
            .registry
            .resolve_typed::<dyn StorePort>("store")
            .expect("store face");
        let rows = face.list("/w").expect("list through the registry path");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "shared");
    }

    #[test]
    fn a_tool_component_fills_the_registry() {
        use wind_pi_base::tools::{Tool, ToolRegistry};
        let path = std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/testdata/wt.tool-plugin.wasm"
        ));
        let port = wind_pi_host::wasm::faces::load_tool_port(path).expect("load the component");
        let tools = wind_pi_base::tools::port::PortTool::all(port);
        assert_eq!(tools.len(), 2, "one entry per advertised tool");

        let echo = tools
            .iter()
            .find(|tool| tool.name() == "plugin.echo")
            .expect("echo is advertised");
        assert_eq!(echo.risk(), wind_pi_base::risk::RiskLevel::Low);
        assert!(echo.concurrency_safe());
        let sweep = tools
            .iter()
            .find(|tool| tool.name() == "plugin.sweep")
            .expect("sweep is advertised");
        assert!(!sweep.concurrency_safe());

        let registry = ToolRegistry::new(
            tools
                .into_iter()
                .map(|tool| Box::new(tool) as Box<dyn Tool>)
                .collect(),
        );
        let names: Vec<String> = registry.specs().into_iter().map(|spec| spec.name).collect();
        assert!(names.contains(&"plugin.echo".to_string()), "{names:?}");
        assert!(names.contains(&"plugin.sweep".to_string()), "{names:?}");
    }

    struct NoopStore;
    impl SessionStore for NoopStore {
        fn create(&self, _header: &BaseHeader) -> anyhow::Result<String> {
            Ok("s".to_string())
        }
        fn load(&self, _id: &String) -> anyhow::Result<wind_pi_base::session::SessionData> {
            anyhow::bail!("noop")
        }
        fn append(
            &self,
            _id: &String,
            _entry: &wind_pi_base::session::SessionEntry,
            _expect_version: u64,
        ) -> anyhow::Result<u64> {
            Ok(0)
        }
        fn set_leaf(
            &self,
            _id: &String,
            _leaf: Option<&str>,
            _expect_version: u64,
        ) -> anyhow::Result<u64> {
            Ok(0)
        }
        fn list(&self, _cwd: &str) -> anyhow::Result<Vec<wind_pi_base::session::SessionSummary>> {
            Ok(Vec::new())
        }
        fn last(&self, _cwd: &str) -> anyhow::Result<Option<String>> {
            Ok(None)
        }
        fn find(&self, _cwd: &str, _reference: &str) -> anyhow::Result<String> {
            anyhow::bail!("noop")
        }
        fn delete(&self, _id: &String) -> anyhow::Result<()> {
            Ok(())
        }
        fn location(&self, _id: &String) -> Option<std::path::PathBuf> {
            None
        }
        fn export_jsonl(&self, _id: &String) -> anyhow::Result<String> {
            Ok(String::new())
        }
    }

    #[test]
    fn an_external_plugin_replaces_the_builtin_face() {
        let mut registry = Registry::new();
        let builtin: Arc<dyn BudgetPort> = Arc::new(BuiltinBudget);
        install_typed(&mut registry, "budget", "builtin.budget", builtin);

        let external: Arc<dyn BudgetPort> = Arc::new(ExternalBudget(7));
        let slot = Slot::new("budget", "wt.policy", 10, 0, Arc::new(ExternalBudget(0)))
            .with_typed(external);
        registry.install(slot);

        let port = registry.resolve_typed::<dyn BudgetPort>("budget").unwrap();
        let state = BudgetState {
            turns: 0,
            max_turns: 0,
            used_tokens: 0,
            budget_tokens: 0,
            wound_down: false,
        };
        assert_eq!(
            port.check(&state),
            BudgetAction::Stop("external 7".to_string())
        );

        registry.fail_face("budget", "wt.policy", "probe failed");
        let fallback = registry.resolve_typed::<dyn BudgetPort>("budget").unwrap();
        assert_eq!(fallback.check(&state), BudgetAction::Continue);
    }

    #[test]
    fn typed_slot_resolves_by_trait_type() {
        let mut registry = Registry::new();
        // The caller must erase to the trait type here: passing
        // `Arc::new(BuiltinBudget)` would store `Typed<BuiltinBudget>` and a
        // later `resolve_typed::<dyn BudgetPort>()` would not match it.
        let builtin: Arc<dyn BudgetPort> = Arc::new(BuiltinBudget);
        install_typed(&mut registry, "budget", "builtin.budget", builtin);
        let port = registry.resolve_typed::<dyn BudgetPort>("budget").unwrap();
        let state = BudgetState {
            turns: 0,
            max_turns: 0,
            used_tokens: 0,
            budget_tokens: 0,
            wound_down: false,
        };
        assert_eq!(port.check(&state), BudgetAction::Continue);
        assert!(
            registry
                .resolve_typed::<dyn ReflectorPort>("budget")
                .is_none()
        );
    }
}
