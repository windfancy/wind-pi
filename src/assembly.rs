//! Assembles one run: the single place that turns configuration into tools.
//!
//! `cli.rs` used to nest the switches inline (`--no-tools`, `--no-builtin-tools`,
//! `--no-components`, `--no-mcp`, then `--tools`), which meant every new source
//! of tools — a hot-reload watcher, another component kind — required editing
//! the dispatcher. The switches live here, and `cli.rs` only asks for the
//! result.
//!
//! This module is what `tests/architecture.rs` asserts is the only caller of
//! `ToolRegistry::coding_agent`, `wasm::load_components_*` and `mcp::load`.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::config::Config;
use crate::mcp::ServerReport;
use crate::settings::Settings;
use crate::tools::{ToolRegistry, ToolSelection};
use crate::wasm::ComponentReport;

/// Everything one run needs from the tool side.
pub struct Tools {
    pub registry: ToolRegistry,
    pub components: Vec<ComponentReport>,
    pub servers: Vec<ServerReport>,
    /// Lines the caller prints as warnings (they are not fatal).
    pub warnings: Vec<String>,
}

/// Builds the tool registry from the built-ins, the WASM components and the
/// configured MCP servers, then applies the `--tools` selection.
pub async fn build_tools(config: &Config, trusted: bool) -> Result<Tools> {
    let mut warnings = Vec::new();
    let registry = if config.no_tools || config.no_builtin_tools {
        ToolRegistry::new(Vec::new())
    } else {
        ToolRegistry::coding_agent()
    };

    let (wasm_tools, components) = load_components(config, trusted);
    registry.extend(wasm_tools);
    let mut registry = registry.with_risk_limit(config.allow_risk);

    let mut servers = Vec::new();
    if !config.no_tools && !config.no_mcp {
        let loaded =
            crate::mcp::load(&config.cwd, &config_directory(), trusted).await;
        warnings.extend(loaded.warnings);
        servers = loaded.servers;
        registry.extend(loaded.tools);
    }

    if !config.no_tools && !config.tools.is_empty() {
        let (selected, selection_warnings) = registry.select(&normalized_selection(&config.tools))?;
        warnings.extend(selection_warnings);
        registry = selected;
    }

    Ok(Tools {
        registry,
        components,
        servers,
        warnings,
    })
}

/// Builds the provider selected by the settings.
///
/// The refresh hook belongs here rather than at the call site: a key from
/// `api_key_command` is the one credential that can be fetched again, so an
/// expired token no longer needs a restart.
pub fn build_provider(settings: &Settings, config: &Config) -> Result<crate::ai::AnyProvider> {
    Ok(crate::ai::AnyProvider::for_model(
        settings.provider.as_deref(),
        &settings.base_url,
        &settings.model,
    )?
    .with_refresh(settings.key_refresh(&config.cwd)))
}

/// Loads only the component tools.
///
/// Used at startup and by the watcher: a reload must not re-run the built-in
/// construction or reconnect every MCP server.
pub fn load_components(
    config: &Config,
    trusted: bool,
) -> (Vec<Box<dyn crate::tools::Tool>>, Vec<ComponentReport>) {
    if config.no_tools || config.no_components {
        return (Vec::new(), Vec::new());
    }
    let scope = crate::wasm::Scope {
        allow_any: config.allow_any,
        allow_private: config.allow_private,
        allow_hosts: config.allow_hosts.clone(),
        proxies: config.proxies.clone(),
        read_roots: config.read_roots.clone(),
        listen_any: config.listen_any,
        net_probe: config.net_probe.clone(),
        component_limits: config.component_limits.clone(),
    };
    crate::wasm::load_components_many_with_report(
        &component_dirs(config, trusted),
        report_dir(&config.cwd),
        &scope,
    )
}

/// Component directories: an explicit `--components` wins; otherwise the
/// trusted project's folders come first, then the config directory.
pub fn component_dirs(config: &Config, trusted: bool) -> Vec<PathBuf> {
    if let Some(dir) = &config.components_dir {
        return vec![dir.clone()];
    }
    let mut dirs = Vec::new();
    if trusted {
        for name in ["Component", "components"] {
            let dir = config.cwd.join(name);
            if dir.is_dir() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    let installed = config_directory().join("components");
    if installed.is_dir() && !dirs.contains(&installed) {
        dirs.push(installed);
    }
    dirs
}

/// Where run output other than sessions lands:
/// `<cwd>/reports/<YYYY-MM-DD>/<component id>/…`.
///
/// Component payloads (`raw/` downloads, job checkpoints, the audit stream) are
/// dated so a day's artefacts stay together and nothing accumulates in the
/// config directory.
pub fn report_dir(cwd: &Path) -> PathBuf {
    cwd.join("reports").join(crate::session::today_stamp())
}

/// The directory holding the config file, with `components/` beside it.
fn config_directory() -> PathBuf {
    Settings::default_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Component ids are exposed under provider-safe names, so plain tool names
/// accept either form. Patterns keep their wildcards untouched.
fn normalized_selection(selection: &ToolSelection) -> ToolSelection {
    fn pattern(name: &str) -> String {
        if name.contains(['*', '?']) {
            name.to_string()
        } else {
            crate::wasm::provider_name(name)
        }
    }
    ToolSelection {
        plain: selection.plain.iter().map(|name| pattern(name)).collect(),
        add: selection.add.iter().map(|name| pattern(name)).collect(),
        remove: selection.remove.iter().map(|name| pattern(name)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_dir_is_dated_inside_the_working_directory() {
        let cwd = Path::new("work");
        let dir = report_dir(cwd);
        assert_eq!(dir.parent().and_then(|p| p.parent()), Some(cwd));
        assert_eq!(
            dir.parent().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("reports"))
        );
        let date = dir
            .file_name()
            .and_then(|name| name.to_str())
            .expect("report folder is a UTF-8 date");
        assert_eq!(date.len(), 10, "date: {date}");
        assert_eq!(&date[4..5], "-", "date: {date}");
        assert_eq!(&date[7..8], "-", "date: {date}");
        assert!(
            date.chars().filter(|c| c.is_ascii_digit()).count() == 8,
            "date: {date}"
        );
        assert_eq!(date, crate::session::today_stamp());
    }
}
