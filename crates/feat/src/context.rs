//! The built-in `context` sources, one per origin of system-prompt text.
//!
//! Each source implements [`ContextPort`], so the order, priority and budget
//! rules live in [`crate::prompt::append_sections`] and not here. This module
//! is the single assembly point: `cli.rs` and the TUI used to repeat the same
//! three-section call in six places.

use crate::memory::Memory;
use wind_pi_kern::ports::context::{ContextInput, ContextPort, Section};
use crate::resources::Resources;
use wind_pi_base::tools::ToolRegistry;

/// Appends the built-in sections to one system prompt.
///
/// `query` is the task used to recall skills; `memory_budget` is the memory
/// store's own character budget; `context_tokens` is the request window the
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
    // The built-in sources do not need the request: tools, skills and memory
    // are already loaded, and only external sources read `ContextInput`.
    let input = ContextInput {
        cwd: String::new(),
        model: String::new(),
        budget: context_tokens as u64,
    };
    let mut sections = Vec::new();
    sections.extend(Tools { tools }.build(&input));
    sections.extend(Skills { resources, query }.build(&input));
    sections.extend(MemorySource { memory, budget: memory_budget }.build(&input));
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
        match self.memory.prompt_section(self.budget) {
            Some(content) => vec![Section {
                id: "memory".to_string(),
                content,
                priority: 20,
                tag: Some("memory".to_string()),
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
        assert!(Skills { resources: &resources, query: None }.build(&input).is_empty());
        assert!(MemorySource { memory: &memory, budget: 100 }.build(&input).is_empty());
    }
}
