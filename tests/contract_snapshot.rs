//! Contract snapshots: `wit/plugin/*.wit` and `crates/kern/src/ports/*.rs` must agree.
//!
//! This is the S0 guard from `docs/plugin-architecture.md`: every interface has
//! a trait of the same face, with exactly the same method set (the WIT method
//! minus its `<face>-` prefix, kebab turned into snake), and the package
//! version equals `ports::API_VERSION`. Adding a method on one side only fails
//! here, before a loader ever sees a mismatched component.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The 12 faces and the trait each one owns.
const FACES: [(&str, &str); 12] = [
    ("tool", "ToolPort"),
    ("provider", "ProviderPort"),
    ("store", "StorePort"),
    ("context", "ContextPort"),
    ("compactor", "CompactorPort"),
    ("planner", "PlannerPort"),
    ("reflector", "ReflectorPort"),
    ("budget", "BudgetPort"),
    ("channel", "ChannelPort"),
    ("renderer", "RendererPort"),
    ("command", "CommandPort"),
    ("hook", "HookPort"),
];

fn repository() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn wit_sources() -> Vec<(String, String)> {
    let dir = repository().join("wit").join("plugin");
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "wit"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("UTF-8 WIT file name")
                .to_string();
            let source = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            (name, source)
        })
        .collect()
}

/// The body of one `interface <name> { ... }` block.
fn interface_block(face: &str) -> String {
    let header = format!("interface {face} {{");
    for (file, source) in wit_sources() {
        if let Some(start) = source.find(&header) {
            let body = &source[start + header.len()..];
            let end = body.find("\n}").unwrap_or(body.len());
            return body[..end].to_string();
        }
        let _ = file;
    }
    panic!("no WIT interface `{face}` under wit/plugin");
}

/// The Rust source owning one face's trait.
fn port_source(file: &str) -> String {
    let path = repository()
        .join("crates")
        .join("kern")
        .join("src")
        .join("ports")
        .join(file);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// Method names declared in a WIT interface body: two-space indent plus
/// `name: func(`. Resource methods sit deeper and are checked separately.
fn wit_methods(body: &str) -> BTreeSet<String> {
    body.lines()
        .filter_map(|line| {
            let line = line.strip_prefix("  ")?;
            if line.starts_with(' ') {
                return None;
            }
            let (name, rest) = line.split_once(':')?;
            rest.trim_start()
                .starts_with("func(")
                .then(|| name.trim().to_string())
        })
        .collect()
}

/// Method names declared in one `pub trait <name>` block.
fn rust_trait_methods(source: &str, trait_name: &str) -> BTreeSet<String> {
    let header = format!("pub trait {trait_name}");
    let start = source
        .find(&header)
        .unwrap_or_else(|| panic!("no `{header}`"));
    let body = &source[start + header.len()..];
    let end = body.find("\n}").expect("trait closes at column zero");
    body[..end]
        .lines()
        .filter_map(|line| {
            let line = line.trim_start();
            line.strip_prefix("fn ")
                .and_then(|rest| rest.split('(').next())
                .map(|name| name.split('<').next().unwrap_or(name).to_string())
        })
        .collect()
}

/// Method names declared in the provider `resource stream` block, which sits
/// one indent deeper than interface methods.
fn resource_methods(body: &str) -> BTreeSet<String> {
    body.lines()
        .filter_map(|line| {
            let line = line.strip_prefix("    ")?;
            if line.starts_with(' ') {
                return None;
            }
            let (name, rest) = line.split_once(':')?;
            rest.trim_start()
                .starts_with("func(")
                .then(|| name.trim().to_string())
        })
        .collect()
}

/// `tool-list` in the `tool` face is `list` in `ToolPort`.
fn port_method(face: &str, wit_method: &str) -> String {
    wit_method
        .strip_prefix(face)
        .and_then(|rest| rest.strip_prefix('-'))
        .unwrap_or(wit_method)
        .replace('-', "_")
}

#[test]
fn package_version_matches_api_version() {
    let expected = format!("package wind-pi:plugin@{};", wind_pi::ports::API_VERSION);
    for (file, source) in wit_sources() {
        assert!(
            source.lines().any(|line| line.trim() == expected),
            "{file} does not declare `{expected}`"
        );
    }
}

#[test]
fn every_face_has_a_wit_interface_and_a_port_file() {
    let sources = wit_sources();
    let interfaces: BTreeSet<String> = sources
        .iter()
        .flat_map(|(_, source)| {
            source.lines().filter_map(|line| {
                let line = line.trim();
                line.strip_prefix("interface ")
                    .and_then(|rest| rest.strip_suffix('{'))
                    .map(|name| name.trim().to_string())
            })
        })
        .collect();
    let declared: BTreeSet<&str> = interfaces.iter().map(String::as_str).collect();
    for (face, trait_name) in FACES {
        assert!(
            declared.contains(face),
            "wit/plugin has no `interface {face}`"
        );
        let file = format!("{face}.rs");
        let source = port_source(&file);
        assert!(
            source.contains(&format!("pub trait {trait_name}")),
            "crates/kern/src/ports/{file} has no `pub trait {trait_name}`"
        );
    }
    let mut expected: BTreeSet<&str> = FACES.iter().map(|(face, _)| *face).collect();
    expected.extend(["types", "host", "init"]);
    assert_eq!(
        interfaces,
        expected.into_iter().map(str::to_string).collect(),
        "wit/plugin declares an interface no port or loader owns"
    );
    for (face, _) in FACES {
        let ports_mod = fs::read_to_string(repository().join("crates/kern/src/ports/mod.rs"))
            .expect("read crates/kern/src/ports/mod.rs");
        assert!(
            ports_mod.contains(&format!("pub mod {face};")),
            "crates/kern/src/ports/mod.rs does not declare `{face}`"
        );
    }
}

#[test]
fn wit_methods_match_port_traits() {
    for (face, trait_name) in FACES {
        let wit: BTreeSet<String> = wit_methods(&interface_block(face))
            .iter()
            .map(|method| port_method(face, method))
            .collect();
        let rust = rust_trait_methods(&port_source(&format!("{face}.rs")), trait_name);
        assert_eq!(wit, rust, "face `{face}`: WIT and {trait_name} diverge");
    }
}

#[test]
fn provider_stream_resource_matches_chunk_stream() {
    let body = interface_block("provider");
    let start = body
        .find("resource chunk-stream {")
        .expect("resource stream");
    let rest = &body[start..];
    let end = rest.find("\n  }").expect("resource closes");
    let wit = resource_methods(&rest[..end]);
    let rust = rust_trait_methods(&port_source("provider.rs"), "ChunkStream");
    assert_eq!(
        wit, rust,
        "provider stream resource diverges from ChunkStream"
    );
}

#[test]
fn host_and_init_interfaces_stay_minimal() {
    let host: BTreeSet<String> = wit_methods(&interface_block("host"));
    assert_eq!(
        host,
        ["call", "emit", "log"]
            .into_iter()
            .map(str::to_string)
            .collect()
    );
    let init: BTreeSet<String> = wit_methods(&interface_block("init"));
    assert_eq!(init, ["init"].into_iter().map(str::to_string).collect());
}

#[test]
fn repository_paths_are_what_the_guards_read() {
    let ports = repository()
        .join("crates")
        .join("kern")
        .join("src")
        .join("ports");
    assert!(ports.is_dir(), "{} is not a directory", ports.display());
    assert!(
        Path::new(&repository()).join("wit").join("plugin").is_dir(),
        "wit/plugin is missing"
    );
}
