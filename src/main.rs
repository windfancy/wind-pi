//! wind-pi entry point: parse the command line, then run the agent.

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};

use wind_pi::config::{Config, HELP, Invocation, Mode, parse_with_settings};
use wind_pi::settings::Settings;

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("wind-pi: error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(index) = args.iter().position(|arg| arg == "--list-models") {
        let search = args
            .get(index + 1)
            .filter(|value| !value.starts_with('-'))
            .map(|value| value.to_ascii_lowercase());
        for model in wind_pi::models::ModelCatalog::global().models() {
            if let Some(search) = &search
                && !model.id.to_ascii_lowercase().contains(search)
                && !model.provider.to_ascii_lowercase().contains(search)
            {
                continue;
            }
            println!(
                "{:<28} {:<12} ctx {:>9}{}",
                model.id,
                model.provider,
                model.context_window,
                if model.reasoning { "  reasoning" } else { "" }
            );
        }
        // 已配置模型是 `/models` 与设置面板的候选池，列在这里才找得到。
        let settings = wind_pi::settings::Settings::load().unwrap_or_default();
        if !settings.model_profiles.is_empty() {
            println!("\nconfigured models (* = active):");
            for profile in &settings.model_profiles {
                let active = settings
                    .model_profile
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&profile.name));
                println!(
                    "{} {:<20} {}",
                    if active { '*' } else { ' ' },
                    profile.name,
                    profile.summary()
                );
            }
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("config") {
        let command = wind_pi::setup::parse_args(&args[1..])?;
        let code = wind_pi::setup::run(command)?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("auth") {
        let command = wind_pi::auth::parse_args(&args[1..])?;
        let code = wind_pi::auth::run(command)?;
        if code != 0 {
            std::process::exit(code);
        }
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("sessions") {
        match args.get(1).map(String::as_str) {
            Some("import") => {
                let Some(command) = wind_pi::session::import::parse_args(&args[2..])? else {
                    print!("{}", wind_pi::session::import::HELP);
                    return Ok(());
                };
                let code = wind_pi::session::import::run(command)?;
                if code != 0 {
                    std::process::exit(code);
                }
            }
            Some("-h" | "--help") | None => print!("{}", wind_pi::session::import::HELP),
            Some(other) => {
                anyhow::bail!(
                    "unknown sessions command: {other}\n\n{}",
                    wind_pi::session::import::HELP
                );
            }
        }
        return Ok(());
    }

    // Settings are loaded before parsing so a saved option behaves exactly like
    // its command-line flag; explicit arguments still win.
    let settings = load_settings(&args);
    match parse_with_settings(args, &settings)? {
        Invocation::Help => {
            print!("{HELP}");
            Ok(())
        }
        Invocation::Version => {
            println!("wind-pi {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Invocation::Run(config) => {
            let config = resolve_workdir(*config)?;
            ensure_configured(&config, &settings)?;
            wind_pi::cli::run(config, settings).await
        }
    }
}

/// Loads the settings file the trust decision allows, with the environment
/// applied.
///
/// Project settings are only read for a trusted directory, matching the rule
/// `cli::run` enforces for every other project resource. The trust decision is
/// taken here from the flags alone (`--approve` / `--no-approve`) so parsing can
/// use the project configuration without waiting for the full run.
fn load_settings(args: &[String]) -> Settings {
    let base = prescan_cwd(args)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let trust = wind_pi::trust::Trust::load();
    let trusted = if args.iter().any(|arg| arg == "--no-approve") {
        false
    } else if args.iter().any(|arg| arg == "--approve") {
        true
    } else {
        trust.decision(&base).unwrap_or(false)
    };
    let loaded = if trusted {
        Settings::load_layered(&base)
    } else {
        Settings::load()
    };
    let mut settings = loaded.unwrap_or_else(|error| {
        eprintln!("wind-pi: warning: {error:#}; using defaults");
        Settings::default()
    });
    settings.apply_env();
    settings
}

/// Finds `-C/--cwd` before the real parse: the project settings file lives next
/// to the work directory, which may itself come from the saved `workdir`.
fn prescan_cwd(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "-C" || arg == "--cwd" {
            return iter.next().map(PathBuf::from);
        }
    }
    None
}

/// Applies the saved `workdir` when `-C/--cwd` was not given.
///
/// The process directory moves too, so relative paths handed to the tools (and
/// project settings discovery) agree with `config.cwd`.
fn resolve_workdir(mut config: Config) -> Result<Config> {
    if config.cwd_explicit {
        return Ok(config);
    }
    let mut settings = Settings::load().unwrap_or_default();
    settings.apply_env();
    let Some(dir) = wind_pi::setup::saved_workdir(&settings) else {
        return Ok(config);
    };
    let dir: PathBuf = dir;
    if dir == config.cwd {
        return Ok(config);
    }
    std::env::set_current_dir(&dir)
        .with_context(|| format!("could not enter the saved work dir {}", dir.display()))?;
    config.cwd = dir;
    Ok(config)
}

/// Runs the setup wizard on a terminal when the key or work dir is missing.
///
/// Non-interactive runs (json/rpc modes, piped stdin, scripts) are never
/// prompted: they print what to set instead, and the request fails on its own
/// if the key is really absent.
fn ensure_configured(config: &Config, settings: &Settings) -> Result<()> {
    let mut settings = settings.clone();
    config.overrides.apply(&mut settings);
    if !wind_pi::setup::needs_setup(&settings) {
        return Ok(());
    }
    // An explicit --api-key means the caller already knows how to pass a key.
    if config.overrides.api_key.is_some() {
        return Ok(());
    }
    if config.mode != Mode::Text || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        eprintln!(
            "wind-pi: 缺少配置（API Key 或工作目录）。交互终端里运行 `wind-pi config setup`，\
             或用 `wind-pi config set api-key <key>` / `wind-pi config set workdir <目录>` 补齐，\
             也可以设置 WIND_PI_API_KEY。"
        );
        return Ok(());
    }
    println!("wind-pi: 检测到首次启动或配置不完整，先完成设置。");
    wind_pi::setup::run_wizard(&settings, &config.cwd)?;
    Ok(())
}
