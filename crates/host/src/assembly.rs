//! Loading component tools from their directories.
//!
//! The root crate's assembler owns the run; this module owns the part that
//! needs the carriers (component directories, reports, run output), so the
//! interface can reload components without depending on the assembler.

use std::path::{Path, PathBuf};

use wind_pi_base::config::Config;
use wind_pi_base::tools::Tool;

use crate::wasm::ComponentReport;

/// Builds the explicit-load manager. Startup never scans component directories.
pub fn plugin_manager(
    config: &Config,
    trusted: bool,
    registry: std::sync::Arc<wind_pi_base::tools::ToolRegistry>,
) -> std::result::Result<crate::wasm::PluginManager, anyhow::Error> {
    let mut roots = component_dirs(config, trusted);
    if roots.is_empty() {
        roots.push(config.cwd.clone());
    }
    let manager = crate::wasm::PluginManager::new(
        report_dir(&config.cwd),
        component_scope(config),
        registry,
        roots,
    )?;
    Ok(if config.no_components {
        manager.disabled()
    } else {
        manager
    })
}

fn component_scope(config: &Config) -> crate::wasm::Scope {
    crate::wasm::Scope {
        allow_any: config.allow_any,
        allow_private: config.allow_private,
        allow_hosts: config.allow_hosts.clone(),
        proxies: config.proxies.clone(),
        read_roots: config.read_roots.clone(),
        listen_any: config.listen_any,
        net_probe: config.net_probe.clone(),
        component_limits: config.component_limits.clone(),
    }
}

/// Loads only the component tools.
pub fn load_components(
    config: &Config,
    trusted: bool,
) -> (Vec<Box<dyn Tool>>, Vec<ComponentReport>) {
    if config.no_tools || config.no_components {
        return (Vec::new(), Vec::new());
    }
    let scope = component_scope(config);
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
pub fn report_dir(cwd: &Path) -> PathBuf {
    cwd.join("reports")
        .join(wind_pi_base::session::today_stamp())
}

/// The directory holding the config file, with `components/` beside it.
fn config_directory() -> PathBuf {
    wind_pi_base::paths::default_config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}
