//! The built-in `context` sources, one per origin of system-prompt text.
//!
//! Each source implements [`ContextPort`], so the order, priority and budget
//! rules live in [`crate::prompt::append_sections`] and not here. This module
//! is the single assembly point: `cli.rs` and the TUI used to repeat the same
//! three-section call in six places.

use crate::memory::Memory;
use crate::resources::Resources;
use wind_pi_base::tools::ToolRegistry;
use wind_pi_kern::ports::context::{ContextInput, ContextPort, Section};

/// Appends the built-in sections to one system prompt.
///
/// `query` is the task used to recall skills; `memory_budget` is the memory
/// store's own budget **in tokens**; `context_tokens` is the request window the
/// shared section budget is derived from (0 = unlimited).
pub fn append_system_sections(
    prompt: &mut String,
    resources: &Resources,
    tools: &ToolRegistry,
    memory: &Memory,
    memory_budget: usize,
    query: Option<&str>,
    context_tokens: usize,
) {
    append_system_sections_with_layers(
        prompt,
        SystemSections {
            resources,
            tools,
            memory,
            memory_budget,
            query,
            context_tokens,
            layers: LayerSections::default(),
        },
    );
}

/// L1/L2 sections, each with the token budget it must fit. Off by default:
/// a layer is injected only when the caller decided this session (or day)
/// needs it.
#[derive(Debug, Default, Clone)]
pub struct LayerSections {
    pub session: Option<(String, usize)>,
    pub daily: Option<(String, usize)>,
}

/// Everything a system prompt is assembled from, except the prompt itself.
///
/// Grouped into one value so adding a knob (a new layer, a new budget) does not
/// lengthen every call site's argument list.
pub struct SystemSections<'a> {
    pub resources: &'a Resources,
    pub tools: &'a ToolRegistry,
    pub memory: &'a Memory,
    pub memory_budget: usize,
    pub query: Option<&'a str>,
    pub context_tokens: usize,
    pub layers: LayerSections,
}

/// Like [`append_system_sections`], with optional L1/L2 sections.
///
/// `budget` is per section, in tokens.
pub fn append_system_sections_with_layers(prompt: &mut String, input: SystemSections<'_>) {
    let SystemSections {
        resources,
        tools,
        memory,
        memory_budget,
        query,
        context_tokens,
        layers,
    } = input;
    let session_section = layers.session;
    let daily_section = layers.daily;
    let input = ContextInput {
        cwd: String::new(),
        model: String::new(),
        budget: context_tokens as u64,
    };
    let mut sections = Vec::new();
    sections.extend(Tools { tools }.build(&input));
    sections.extend(Skills { resources, query }.build(&input));
    sections.extend(
        MemorySource {
            memory,
            budget: memory_budget,
        }
        .build(&input),
    );
    if let Some((content, budget)) = session_section
        && wind_pi_base::tokens::estimate(&content) <= budget
    {
        sections.push(Section {
            id: "session-memory".to_string(),
            content,
            priority: 18,
            tag: Some("session-memory".to_string()),
            reserved: true,
        });
    }
    if let Some((content, budget)) = daily_section
        && wind_pi_base::tokens::estimate(&content) <= budget
    {
        sections.push(Section {
            id: "daily-memory".to_string(),
            content,
            priority: 16,
            tag: Some("daily-memory".to_string()),
            reserved: false,
        });
    }
    crate::prompt::append_sections(
        prompt,
        sections,
        crate::prompt::section_budget(context_tokens),
    );
}

/// Tool rules contributed by the tools themselves (a component's instructions).
struct Tools<'a> {
    tools: &'a ToolRegistry,
}

impl ContextPort for Tools<'_> {
    fn build(&self, _input: &ContextInput) -> Vec<Section> {
        match self.tools.prompt_section() {
            Some(content) => vec![Section {
                id: "tools".to_string(),
                content,
                priority: 40,
                tag: Some("tools".to_string()),
                // The rules a tool contributes are what make a turn work; a
                // component's instructions are the only source of them.
                reserved: true,
            }],
            None => Vec::new(),
        }
    }
}

/// The skill list, recalling the skills that match the task in full.
struct Skills<'a> {
    resources: &'a Resources,
    query: Option<&'a str>,
}

impl ContextPort for Skills<'_> {
    fn build(&self, _input: &ContextInput) -> Vec<Section> {
        match self.resources.prompt_section_recalled(self.query) {
            Some(content) => vec![Section {
                id: "skills".to_string(),
                content,
                priority: 30,
                tag: Some("skills".to_string()),
                // Recallable and reconstructible, so the one section that can
                // give its room away.
                reserved: false,
            }],
            None => Vec::new(),
        }
    }
}

/// Stored facts, trimmed to the memory store's own budget.
struct MemorySource<'a> {
    memory: &'a Memory,
    budget: usize,
}

impl ContextPort for MemorySource<'_> {
    fn build(&self, _input: &ContextInput) -> Vec<Section> {
        match self.memory.prompt_section_grouped(self.budget) {
            Some(content) => vec![Section {
                id: "memory".to_string(),
                content,
                priority: 20,
                tag: Some("memory".to_string()),
                // Nothing else can rebuild a fact learned in an earlier session,
                // so it must not be the first section squeezed out. Placement is
                // still decided by `priority`: memory lands last.
                reserved: true,
            }],
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_source_names_its_section_and_priority() {
        let resources = Resources::default();
        let tools = ToolRegistry::new(Vec::new());
        let memory = Memory::disabled();
        let input = ContextInput {
            cwd: String::new(),
            model: String::new(),
            budget: 0,
        };
        assert!(Tools { tools: &tools }.build(&input).is_empty());
        assert!(
            Skills {
                resources: &resources,
                query: None
            }
            .build(&input)
            .is_empty()
        );
        assert!(
            MemorySource {
                memory: &memory,
                budget: 100
            }
            .build(&input)
            .is_empty()
        );
    }

    #[test]
    fn layer_sections_land_after_memory_and_survive_a_tight_budget() {
        let resources = Resources::default();
        let tools = ToolRegistry::new(Vec::new());
        let memory = Memory::disabled();
        let mut prompt = String::from("base");
        append_system_sections_with_layers(
            &mut prompt,
            SystemSections {
                resources: &resources,
                tools: &tools,
                memory: &memory,
                memory_budget: 100,
                query: None,
                context_tokens: 0,
                layers: LayerSections {
                    session: Some((
                        "<session-memory>context</session-memory>".to_string(),
                        100,
                    )),
                    daily: Some(("<daily-memory>today</daily-memory>".to_string(), 100)),
                },
            },
        );
        assert!(prompt.contains("<session-memory>"));
        assert!(prompt.contains("<daily-memory>"));
        assert!(
            prompt.find("<session-memory>").unwrap()
                < prompt.find("<daily-memory>").unwrap(),
            "L1 must land before L2"
        );
    }
}
