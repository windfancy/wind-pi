//! Guards for the layering: which module may reference which.
//!
//! These are source-text checks on purpose. They encode decisions that are
//! cheap to state and expensive to undo — a storage layer that renders, a
//! dispatcher that assembles tools — and a test fails CI where a comment does
//! not. Each check names the trust boundary it is protecting: what a lower
//! layer is allowed to know about the layer above it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every `.rs` file under `dir`, recursively.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            files.extend(rust_files(&path));
        } else if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            files.push(path);
        }
    }
    files
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The part of a source file outside `#[cfg(test)]`.
///
/// Tests are allowed to name concrete implementations; the layering rule is
/// about production code.
fn production_part(source: &str) -> &str {
    match source.find("#[cfg(test)]") {
        Some(index) => &source[..index],
        None => source,
    }
}

/// `use crate::<module>::…` paths that appear in the file's imports.
fn imported_modules(source: &str) -> BTreeSet<String> {
    let mut modules = BTreeSet::new();
    for line in source.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix("use crate::") else {
            continue;
        };
        let module: String = rest
            .chars()
            .take_while(|character| *character != ':' && *character != '{')
            .collect();
        if !module.is_empty() {
            modules.insert(module);
        }
    }
    modules
}

fn assert_no_imports(dir: &Path, forbidden: &[&str]) {
    let mut violations = Vec::new();
    for path in rust_files(dir) {
        let modules = imported_modules(production_part(&read(&path)));
        for name in forbidden {
            if modules.contains(*name) {
                violations.push(format!("{} imports crate::{}", path.display(), name));
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

/// Sessions are a storage concern; the interface renders them, never the other
/// way around.
#[test]
fn the_store_layer_does_not_reference_the_interface() {
    assert_no_imports(&manifest_dir().join("src/session"), &["tui", "cli"]);
}

/// Tools are what the interface and the loop run; neither may be a dependency
/// of a tool implementation.
#[test]
fn tools_do_not_reference_the_interface() {
    assert_no_imports(&manifest_dir().join("src/tools"), &["tui", "cli"]);
}

/// The agent loop may know the tool contract, not the tool implementations.
/// Anything narrower here means the loop can no longer be driven by another
/// registry.
#[test]
fn the_agent_loop_depends_only_on_tool_contracts() {
    let allowed = [
        "ApprovalHandle",
        "Grants",
        "QuestionHandle",
        "Tool",
        "ToolContext",
        "ToolFuture",
        "ToolOutput",
        "ToolRegistry",
        "ToolSelection",
        "ToolSpec",
    ];
    let mut violations = Vec::new();
    for path in rust_files(&manifest_dir().join("src/agent")) {
        let source = read(&path);
        for line in production_part(&source).lines() {
            let line = line.trim_start();
            let Some(rest) = line.strip_prefix("use crate::tools::") else {
                continue;
            };
            let rest = rest.trim_start_matches('{').trim();
            for name in rest.split(',').map(str::trim) {
                let name = name
                    .trim_end_matches(['}', ';'])
                    .trim();
                if name.is_empty() {
                    continue;
                }
                if !allowed.contains(&name) {
                    violations.push(format!("{}: crate::tools::{}", path.display(), name));
                }
            }
        }
    }
    assert!(violations.is_empty(), "{}", violations.join("\n"));
}

/// One place builds the run. A second caller means the switches have started to
/// leak back into the dispatcher, which is what `assembly` exists to prevent.
#[test]
fn assembly_happens_in_one_place() {
    let assembly = manifest_dir().join("src/assembly.rs");
    let source = read(&assembly);
    for required in [
        "ToolRegistry::coding_agent",
        "load_components_many_with_report",
        "mcp::load",
        "AnyProvider::for_model",
    ] {
        assert!(
            source.contains(required),
            "assembly.rs should build the run, but does not mention {required}"
        );
    }

    let cli = read(&manifest_dir().join("src/cli.rs"));
    for forbidden in [
        "ToolRegistry::coding_agent",
        "load_components_many",
        "mcp::load",
        "AnyProvider::for_model",
    ] {
        assert!(
            !cli.contains(forbidden),
            "cli.rs must not assemble ({forbidden}); that belongs in assembly.rs"
        );
    }
}
