//! Config-directory resolution shared by settings and the component cache.
//!
//! The order is deliberate: the directory holding the executable first (a
//! deployed copy is self-contained), then `~/.wind-pi`, then the platform
//! config directory, then the working directory.

use std::env;
use std::path::{Path, PathBuf};

/// The config file path: `WIND_PI_HOME/config.json`, or the first writable
/// candidate directory's `config.json`.
pub fn default_config_path() -> PathBuf {
    if let Some(home) = env::var_os("WIND_PI_HOME") {
        return PathBuf::from(home).join("config.json");
    }
    let dirs = config_dirs();
    for dir in &dirs {
        if is_writable(dir) {
            return dir.join("config.json");
        }
    }
    dirs.into_iter()
        .next()
        .unwrap_or_default()
        .join("config.json")
}

pub fn is_writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".write-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

pub fn home_dir() -> Option<PathBuf> {
    env::var_os("USERPROFILE")
        .or_else(|| env::var_os("HOME"))
        .map(PathBuf::from)
}

/// Candidate config directories, preferred first.
///
/// The executable's own directory comes first so a deployed copy is
/// self-contained: `config.json`, `skills/`, `prompt-templates/`,
/// `components/` and `sessions/` are all resolved relative to the directory
/// returned here. The per-user locations follow as fallbacks.
pub fn config_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    let app_data = env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let app_data = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    config_dirs_for(
        exe_dir(),
        home_dir(),
        app_data,
        env::current_dir().ok(),
    )
}

/// The order of [`config_dirs`], with every input explicit so the precedence is
/// testable without touching the real environment.
pub fn config_dirs_for(
    exe: Option<PathBuf>,
    home: Option<PathBuf>,
    app_data: Option<PathBuf>,
    cwd: Option<PathBuf>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = exe {
        dirs.push(dir);
    }
    if let Some(home) = home {
        dirs.push(home.join(".wind-pi"));
    }
    if let Some(app_data) = app_data {
        // Both `%APPDATA%\wind-pi` and `$XDG_CONFIG_HOME/wind-pi` use the
        // same leaf name.
        dirs.push(app_data.join("wind-pi"));
    }
    if let Some(cwd) = cwd {
        dirs.push(cwd.join(".wind-pi"));
    }
    dirs
}

/// The directory of the running executable, home of the release layout.
///
/// `cargo run` and `cargo test` place the executable under `target/<profile>/`
/// (or `target/<profile>/deps/`). Adopting that directory would write config,
/// sessions and probes into build output, where `cargo clean` removes them and
/// the next build silently starts from defaults, so build directories are
/// skipped and the per-user candidates below take over. A release binary
/// dropped in `target/` on purpose still counts as a build directory — put it
/// beside the data instead.
pub fn exe_dir() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let dir = exe.parent()?.to_path_buf();
    if is_cargo_build_dir(&dir) {
        return None;
    }
    Some(dir)
}

/// Matches `…/target/debug`, `…/target/release`, `…/target/debug/deps` and the
/// other profile directories Cargo creates.
pub fn is_cargo_build_dir(dir: &Path) -> bool {
    fn name(path: &Path) -> Option<&str> {
        path.file_name().and_then(|value| value.to_str())
    }
    match name(dir) {
        Some("debug" | "release") => dir.parent().and_then(name) == Some("target"),
        Some("deps") => dir
            .parent()
            .and_then(Path::parent)
            .and_then(name) == Some("target"),
        _ => false,
    }
}
