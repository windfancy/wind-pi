//! First-run setup and the `config` subcommand.
//!
//! wind-pi talks to domestic OpenAI-compatible vendors: the setup wizard picks
//! a vendor, a model, an API key, and a working directory, then stores them in
//! `config.json`. Everything the wizard writes is also reachable through
//! `wind-pi config set <key> <value>`, so no one has to hand-edit the file.

use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::providers::{self, ProviderPreset};
use crate::settings::{Group, Kind, SettingKey, Settings};

/// One `config` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigCommand {
    Show,
    Path,
    Keys(Option<String>),
    List,
    Profiles,
    Get(String),
    Set { key: String, value: String },
    Setup,
    Help,
}

/// Every key `config get` and `config set` accept, in panel order.
pub fn config_keys() -> Vec<String> {
    SettingKey::ALL.iter().map(|key| key.id()).collect()
}

/// Parses `wind-pi config [command] [args]`.
pub fn parse_args(args: &[String]) -> Result<ConfigCommand> {
    let command = args.first().map(String::as_str).unwrap_or("show");
    match command {
        "show" | "" => Ok(ConfigCommand::Show),
        "path" => Ok(ConfigCommand::Path),
        "keys" => Ok(ConfigCommand::Keys(
            args.get(1).map(|value| value.to_string()),
        )),
        "list" | "providers" => Ok(ConfigCommand::List),
        "profiles" | "profile" => Ok(ConfigCommand::Profiles),
        "setup" | "init" => Ok(ConfigCommand::Setup),
        "help" | "-h" | "--help" => Ok(ConfigCommand::Help),
        "get" => {
            let key = args.get(1).with_context(
                || "config get needs a key; run `wind-pi config keys` to list them",
            )?;
            Ok(ConfigCommand::Get(normalize_key(key)))
        }
        "set" => {
            let key = args.get(1).with_context(
                || "config set needs a key; run `wind-pi config keys` to list them",
            )?;
            // Values may contain spaces (a Windows path such as "D://a b"), so
            // everything after the key is joined back together.
            let value = args.get(2..).unwrap_or_default().join(" ");
            if value.trim().is_empty() && !clears_value(key) {
                bail!("config set {key} needs a value (use \"\" to clear it)");
            }
            Ok(ConfigCommand::Set {
                key: normalize_key(key),
                value,
            })
        }
        other => bail!(
            "unknown config command: {other}. Use show, path, keys, list, profiles, get, set, setup, or help."
        ),
    }
}

/// Lists the configured models (`model_profiles`) and marks the active one.
fn print_profiles(settings: &Settings) {
    if settings.model_profiles.is_empty() {
        println!("还没有已配置模型：现在用的是自定义这一套");
        println!("  model:    {}", settings.model);
        println!("  base URL: {}", settings.base_url);
        println!("  新增：在 TUI 里 /models");
        return;
    }
    println!(
        "已配置模型（{} 条，* = 当前生效）：",
        settings.model_profiles.len()
    );
    for profile in &settings.model_profiles {
        let active = settings
            .model_profile
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(&profile.name));
        println!(
            " {} {:<16} {}",
            if active { '*' } else { ' ' },
            profile.name,
            profile.summary()
        );
    }
    println!("\n切换：wind-pi config set model-profile <name>（或在 TUI 里 /models）");
    println!("新增：TUI /models → “从预设新建”，或在设置面板的 Profile 一行写个新名字");
}

/// Keys whose empty value is meaningful (it clears the setting).
fn clears_value(key: &str) -> bool {
    matches!(
        normalize_key(key).as_str(),
        "api-key"
            | "thinking"
            | "theme"
            | "workdir"
            | "models"
            | "max-tokens"
            | "temperature"
            | "context-tokens"
            | "font-size"
            | "system-prompt"
            | "allow-risk"
            | "mode"
    )
}

fn normalize_key(key: &str) -> String {
    key.trim().to_ascii_lowercase().replace('_', "-")
}

/// Runs a `config` command and returns the process exit code.
pub fn run(command: ConfigCommand) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    match command {
        ConfigCommand::Show => {
            show(&cwd);
            Ok(0)
        }
        ConfigCommand::Keys(group) => {
            let mut settings = Settings::load_layered(&cwd).unwrap_or_default();
            settings.apply_env();
            print_keys(&settings, group.as_deref())?;
            Ok(0)
        }
        ConfigCommand::Path => {
            println!("{}", Settings::default_path().display());
            Ok(0)
        }
        ConfigCommand::List => {
            for (index, preset) in providers::all().iter().enumerate() {
                println!("{}. {} [{}]", index + 1, preset.label, preset.id);
                println!("   base URL: {}", preset.base_url);
                println!("   key env:  {}  ({})", preset.api_key_env, preset.note);
                for model in preset.models {
                    println!(
                        "   - {:<32} ctx {:>9}{}",
                        model.id,
                        model.context_window,
                        if model.reasoning { "  reasoning" } else { "" }
                    );
                }
            }
            Ok(0)
        }
        ConfigCommand::Profiles => {
            let settings = Settings::load().unwrap_or_default();
            print_profiles(&settings);
            Ok(0)
        }
        ConfigCommand::Get(key) => {
            let mut settings = Settings::load_layered(&cwd).unwrap_or_default();
            settings.apply_env();
            let key = SettingKey::parse(&key).ok_or_else(|| {
                anyhow::anyhow!("unknown config key: {key}; run `wind-pi config keys`")
            })?;
            println!("{}", read_key(&settings, key, &cwd));
            Ok(0)
        }
        ConfigCommand::Set { key, value } => {
            let mut settings = Settings::load().unwrap_or_default();
            write_key(&mut settings, &key, &value)?;
            let path = Settings::default_path();
            settings.save_to(&path)?;
            let parsed = SettingKey::parse(&normalize_key(&key))
                .expect("write_key already rejected unknown keys");
            println!("{} = {}", key, read_key(&settings, parsed, &cwd));
            println!("saved to {}", path.display());
            Ok(0)
        }
        ConfigCommand::Setup => {
            let settings = Settings::load().unwrap_or_default();
            let settings = run_wizard(&settings, &cwd)?;
            println!("\n当前配置：");
            println!("  provider: {}", provider_label(&settings));
            println!("  model:    {}", settings.model);
            println!("  work dir: {}", workdir_display(&settings, &cwd));
            Ok(0)
        }
        ConfigCommand::Help => {
            print!("{}", CONFIG_HELP);
            Ok(0)
        }
    }
}

pub const CONFIG_HELP: &str = "\
wind-pi config - inspect and change any saved setting

Usage:
  wind-pi config                     Show every group and its set values
  wind-pi config path                Print the config file path
  wind-pi config keys [group]        List keys, types, current and default values
  wind-pi config list                List domestic vendors and their models
  wind-pi config profiles            List the configured models and which one is active
  wind-pi config get <key>           Print one setting
  wind-pi config set <key> <value>   Change one setting and save it
  wind-pi config setup               Re-run the interactive setup

Every command-line option can be saved here and the command line still wins.
Groups: model, tools, scope, session, memory, interface
Empty value clears an optional setting: wind-pi config set allow-any \"\"

Examples:
  wind-pi config keys scope
  wind-pi config set workdir D:////github////my-project
  wind-pi config set provider dashscope
  wind-pi config set allow-host example.com,*.internal
  wind-pi config set allow-dir D:////wordlists
  wind-pi config set component-limits wt.sqlmap:2:256
  wind-pi config set no-mcp true
";

/// Whether the agent still needs the setup wizard: no key, or no work dir.
pub fn needs_setup(settings: &Settings) -> bool {
    settings.api_key.trim().is_empty() || settings.workdir.is_none()
}

/// The saved work dir, when it names an existing directory.
pub fn saved_workdir(settings: &Settings) -> Option<PathBuf> {
    let text = settings.workdir.as_deref()?.trim();
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(text);
    path.is_dir().then_some(path)
}

fn provider_label(settings: &Settings) -> String {
    match settings.provider.as_deref() {
        Some(provider) => match providers::find(provider) {
            Some(preset) => format!("{} ({})", preset.id, preset.label),
            None => provider.to_string(),
        },
        None => format!("auto ({})", settings.base_url),
    }
}

fn workdir_display(settings: &Settings, cwd: &Path) -> String {
    settings
        .workdir
        .clone()
        .unwrap_or_else(|| format!("{} (当前目录)", cwd.display()))
}

fn mask(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return "(未配置)".to_string();
    }
    let characters: Vec<char> = key.chars().collect();
    if characters.len() <= 8 {
        return "********".to_string();
    }
    let head: String = characters[..4].iter().collect();
    let tail: String = characters[characters.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

/// Reads one setting as text; the API key stays masked.
fn read_key(settings: &Settings, key: SettingKey, cwd: &Path) -> String {
    let raw = key.get(settings);
    if key == SettingKey::ApiKey {
        return mask(&settings.api_key);
    }
    if raw.trim().is_empty() {
        return match key {
            SettingKey::Provider => "auto".to_string(),
            SettingKey::ScopedModels => "all".to_string(),
            SettingKey::Theme => "(默认)".to_string(),
            SettingKey::Workdir => format!("{} (当前目录)", cwd.display()),
            _ => "(未设置)".to_string(),
        };
    }
    raw
}

/// Prints every group, showing only the values that are set.
fn show(cwd: &Path) {
    let mut settings = Settings::load_layered(cwd).unwrap_or_default();
    settings.apply_env();
    println!("config:   {}", Settings::default_path().display());
    println!(
        "sessions: {}",
        crate::session::SessionManager::default_sessions_dir(cwd).display()
    );
    for group in Group::ALL {
        println!("\n[{}]", group.title());
        let mut unset = 0;
        for key in SettingKey::in_group(group) {
            if key.get(&settings).trim().is_empty()
                && key != SettingKey::Model
                && key != SettingKey::BaseUrl
            {
                unset += 1;
                continue;
            }
            println!("  {:<20} {}", key.id(), read_key(&settings, key, cwd));
        }
        if unset > 0 {
            println!("  ({unset} 项未设置)");
        }
    }
    println!("\n全部键与默认值：wind-pi config keys");
}

/// Lists keys with their type, current value, and default.
fn print_keys(settings: &Settings, group: Option<&str>) -> Result<()> {
    let wanted = group.map(parse_group).transpose()?;
    let defaults = Settings::default();
    let display = |value: String, key: SettingKey| {
        if value.trim().is_empty() {
            "-".to_string()
        } else if key == SettingKey::ApiKey {
            mask(&value)
        } else {
            value
        }
    };
    for current_group in Group::ALL {
        if wanted.is_some_and(|wanted| wanted != current_group) {
            continue;
        }
        println!("[{}]", current_group.title());
        println!("  {:<20} {:<7} {:<30} default", "key", "type", "current");
        for key in SettingKey::in_group(current_group) {
            println!(
                "  {:<20} {:<7} {:<30} {}",
                key.id(),
                key.kind().name(),
                display(key.get(settings), key),
                display(key.get(&defaults), key)
            );
        }
        println!();
    }
    Ok(())
}

fn parse_group(name: &str) -> Result<Group> {
    match name.trim().to_ascii_lowercase().as_str() {
        "model" | "models" => Ok(Group::Model),
        "tools" | "tool" => Ok(Group::Tools),
        "scope" | "permission" | "security" => Ok(Group::Scope),
        "session" | "sessions" | "output" => Ok(Group::Session),
        "memory" | "mem" | "remember" => Ok(Group::Memory),
        "interface" | "ui" | "display" => Ok(Group::Interface),
        other => bail!(
            "unknown group: {other}. Use model, tools, scope, session, memory, or interface."
        ),
    }
}

/// Applies one `config set` value.
///
/// A few keys keep bespoke handling because the value implies a second change
/// (picking a vendor retargets the endpoint, a work dir must exist) or because
/// they accept a friendly alias (`all`, `none`). Everything else goes through
/// the shared registry, so `config set` and the settings panel cannot drift.
fn write_key(settings: &mut Settings, key: &str, value: &str) -> Result<()> {
    let value = value.trim();
    let parsed = SettingKey::parse(key);
    // Placeholders printed by `config show` come back as "unset"; numeric keys
    // also accept `none`, which only `allow-risk` treats as a real value.
    let unset = matches!(value, "(默认)" | "(未设置)" | "(当前目录)")
        || (parsed.is_some_and(|key| key.kind() == Kind::Number)
            && value.eq_ignore_ascii_case("none"));
    let value = if unset { "" } else { value };
    match key {
        "provider" => {
            if value.is_empty() || value.eq_ignore_ascii_case("auto") {
                settings.provider = None;
                return Ok(());
            }
            if matches!(
                value.to_ascii_lowercase().as_str(),
                "openai" | "anthropic" | "google" | "bedrock"
            ) {
                settings.provider = Some(value.to_ascii_lowercase());
                return Ok(());
            }
            let preset = providers::find(value).with_context(|| {
                format!(
                    "unknown provider: {value}. Known: auto, {}, openai",
                    providers::all()
                        .iter()
                        .map(|preset| preset.id)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            settings.provider = Some(preset.id.to_string());
            // Switching vendors without touching base-url would send the key to
            // the old host, so the endpoint follows the selected vendor.
            if providers::for_base_url(&settings.base_url).map(|old| old.id) != Some(preset.id) {
                settings.base_url = preset.base_url.to_string();
            }
            // A model the new vendor does not serve would only fail on the
            // first request, so fall back to that vendor's first model.
            if !preset
                .models
                .iter()
                .any(|model| model.id.eq_ignore_ascii_case(&settings.model))
            {
                settings.model = providers::default_model(preset).to_string();
            }
            Ok(())
        }
        "model" => {
            if value.is_empty() {
                bail!("model must not be empty");
            }
            settings.model = value.to_string();
            if let Some(preset) = providers::for_model(value)
                && settings.provider.is_none()
            {
                settings.provider = Some(preset.id.to_string());
                settings.base_url = preset.base_url.to_string();
            }
            Ok(())
        }
        "base-url" => {
            if value.is_empty() {
                bail!("base-url must not be empty");
            }
            settings.base_url = value.trim_end_matches('/').to_string();
            if let Some(preset) = providers::for_base_url(value) {
                settings.provider = Some(preset.id.to_string());
            }
            Ok(())
        }
        "workdir" => {
            if value.is_empty() {
                settings.workdir = None;
                return Ok(());
            }
            let path = PathBuf::from(value);
            if !path.is_dir() {
                bail!(
                    "work dir does not exist or is not a directory: {}",
                    path.display()
                );
            }
            settings.workdir = Some(path.to_string_lossy().into_owned());
            Ok(())
        }
        "models" | "scoped-models" => {
            if value.is_empty() || value.eq_ignore_ascii_case("all") {
                settings.scoped_models = None;
            } else {
                settings.scoped_models = Some(crate::settings::split_list(value));
            }
            Ok(())
        }
        "thinking" => {
            if value.eq_ignore_ascii_case("none") {
                settings.thinking = None;
                Ok(())
            } else {
                SettingKey::Thinking.set(settings, value)
            }
        }
        other => match parsed {
            Some(key) => key.set(settings, value),
            None => bail!("unknown config key: {other}; run `wind-pi config keys`"),
        },
    }?;
    // A key that binds the model (model / provider / base-url / api-key /
    // context-tokens) has to land in the selected profile too, otherwise the
    // next start re-applies the entry and silently undoes the change.
    settings.sync_active_profile();
    Ok(())
}

/// Prints `prompt` and reads one line; empty input yields `default`.
fn ask(prompt: &str, default: &str) -> Result<String> {
    let shown = if default.is_empty() {
        prompt.to_string()
    } else {
        format!("{prompt} [{default}]")
    };
    print!("{shown}: ");
    io::stdout().flush().ok();
    let mut line = String::new();
    io::stdin()
        .lock()
        .read_line(&mut line)
        .context("could not read from stdin")?;
    let line = line.trim().to_string();
    Ok(if line.is_empty() {
        default.to_string()
    } else {
        line
    })
}

/// Interactive first-run setup. Steps whose value is already known are skipped,
/// so `wind-pi config setup` can be used to change only the work dir.
pub fn run_wizard(current: &Settings, cwd: &Path) -> Result<Settings> {
    if !io::stdin().is_terminal() {
        bail!(
            "setup needs a terminal. Use instead:\n  wind-pi config set api-key <key>\n  wind-pi config set workdir <dir>"
        );
    }
    let mut settings = current.clone();
    let mut changed = false;

    if settings.api_key.trim().is_empty() {
        println!("wind-pi 首次启动配置（国内模型服务商，均走 OpenAI 兼容接口）\n");
        settings.provider = Some(select_provider(&settings)?.to_string());
        let preset = providers::find(settings.provider.as_deref().unwrap_or_default())
            .unwrap_or_else(|| providers::default_preset());
        settings.base_url = preset.base_url.to_string();
        settings.model = select_model(preset)?;

        let env_key = std::env::var(preset.api_key_env).unwrap_or_default();
        let hint = if env_key.trim().is_empty() {
            "API Key（也可留空，稍后 wind-pi config set api-key <key>）".to_string()
        } else {
            format!("API Key（回车使用环境变量 {}）", preset.api_key_env)
        };
        let key = ask(&hint, "")?;
        let key = if key.is_empty() { env_key } else { key };
        settings.api_key = key.trim().to_string();
        // 向导的结果存成一条已配置模型：之后换模型就是换条目，不用再改五六个
        // 扁平字段，也不会把这一家的 Key 冲到另一家身上。
        let name = crate::profiles::unique_name(preset.id, &settings.model_profiles);
        let profile = crate::profiles::ModelProfile::from_settings(&name, &settings);
        settings.upsert_profile(profile, true);
        changed = true;
    }

    if needs_workdir(&settings) {
        let default = cwd.to_string_lossy().into_owned();
        println!("\n工作目录决定文件工具的相对路径、会话目录和项目配置的加载位置。");
        loop {
            let answer = ask("工作目录", settings.workdir.as_deref().unwrap_or(&default))?;
            let path = PathBuf::from(&answer);
            if path.is_dir() {
                settings.workdir = Some(path.to_string_lossy().into_owned());
                changed = true;
                break;
            }
            println!("目录不存在：{answer}");
            if !io::stdin().is_terminal() {
                bail!("work dir does not exist: {answer}");
            }
        }
    }

    if changed {
        let path = Settings::default_path();
        settings.save_to(&path)?;
        println!("\n已保存到 {}", path.display());
        println!("修改工作目录：wind-pi config set workdir <目录>");
        println!("修改模型：    wind-pi config set model <模型>");
    }
    Ok(settings)
}

/// Whether the wizard must ask for a work dir.
fn needs_workdir(settings: &Settings) -> bool {
    settings
        .workdir
        .as_deref()
        .map(str::trim)
        .is_none_or(|value| value.is_empty() || !Path::new(value).is_dir())
}

/// Numbered vendor picker; accepts a number, an id, or an alias.
fn select_provider(settings: &Settings) -> Result<&'static str> {
    println!("模型服务商:");
    for (index, preset) in providers::all().iter().enumerate() {
        println!(
            "  {}. {:<32} {}  {}",
            index + 1,
            preset.label,
            preset.base_url,
            preset.note
        );
    }
    let default = settings
        .provider
        .as_deref()
        .and_then(providers::find)
        .unwrap_or_else(providers::default_preset);
    loop {
        let answer = ask("选择服务商（序号或 id）", default.id)?;
        if let Some(preset) = pick_provider(&answer) {
            return Ok(preset.id);
        }
        println!("没有这个服务商：{answer}");
    }
}

/// Numbered model picker; keeps an unknown id only after a warning.
fn select_model(preset: &ProviderPreset) -> Result<String> {
    println!("\n{} 的模型:", preset.label);
    for (index, model) in preset.models.iter().enumerate() {
        println!(
            "  {}. {:<32} 上下文 {:>9}{}",
            index + 1,
            model.id,
            model.context_window,
            if model.reasoning { "  推理" } else { "" }
        );
    }
    let fallback = providers::default_model(preset);
    loop {
        let answer = ask("选择模型（序号或 id）", "1")?;
        if let Some(model) = pick_model(preset, &answer) {
            return Ok(model);
        }
        println!("没有这个模型：{answer}（可用 wind-pi config list 查看，默认 {fallback}）");
    }
}

/// Pure resolver behind the vendor prompt, kept separate for tests.
pub fn pick_provider(answer: &str) -> Option<&'static ProviderPreset> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Some(providers::default_preset());
    }
    if let Ok(index) = answer.parse::<usize>() {
        return providers::all().get(index.saturating_sub(1));
    }
    providers::find(answer)
}

/// Pure resolver behind the model prompt.
pub fn pick_model(preset: &ProviderPreset, answer: &str) -> Option<String> {
    let answer = answer.trim();
    if answer.is_empty() {
        return Some(providers::default_model(preset).to_string());
    }
    if let Ok(index) = answer.parse::<usize>() {
        return preset
            .models
            .get(index.saturating_sub(1))
            .map(|model| model.id.to_string());
    }
    preset
        .models
        .iter()
        .find(|model| model.id.eq_ignore_ascii_case(answer))
        .map(|model| model.id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_commands() {
        assert_eq!(parse_args(&[]).unwrap(), ConfigCommand::Show);
        assert_eq!(
            parse_args(&[
                "set".to_string(),
                "workdir".to_string(),
                "D:\\a b".to_string()
            ])
            .unwrap(),
            ConfigCommand::Set {
                key: "workdir".to_string(),
                value: "D:\\a b".to_string()
            }
        );
        assert_eq!(
            parse_args(&["get".to_string(), "api_key".to_string()]).unwrap(),
            ConfigCommand::Get("api-key".to_string())
        );
        assert!(parse_args(&["nope".to_string()]).is_err());
    }

    #[test]
    fn resolves_wizard_answers() {
        assert_eq!(pick_provider("").unwrap().id, "deepseek");
        assert_eq!(pick_provider("2").unwrap().id, "dashscope");
        assert_eq!(pick_provider("kimi").unwrap().id, "moonshot");
        assert!(pick_provider("99").is_none());
        let preset = providers::find("deepseek").unwrap();
        assert_eq!(pick_model(preset, "2").unwrap(), "deepseek-reasoner");
        assert_eq!(pick_model(preset, "").unwrap(), "deepseek-chat");
        assert!(pick_model(preset, "gpt-4").is_none());
    }

    #[test]
    fn set_keys_update_settings() {
        let mut settings = Settings::default();
        write_key(&mut settings, "provider", "qwen").unwrap();
        assert_eq!(settings.provider.as_deref(), Some("dashscope"));
        assert_eq!(
            settings.base_url,
            "https://dashscope.aliyuncs.com/compatible-mode/v1"
        );
        // The previous model is not served by the new vendor.
        assert_eq!(settings.model, "qwen-max");
        write_key(&mut settings, "model", "qwen-plus").unwrap();
        assert_eq!(settings.model, "qwen-plus");
        write_key(&mut settings, "max-tokens", "4096").unwrap();
        assert_eq!(settings.max_tokens, Some(4096));
        write_key(&mut settings, "max-tokens", "none").unwrap();
        assert_eq!(settings.max_tokens, None);
        write_key(&mut settings, "thinking", "").unwrap();
        assert_eq!(settings.thinking, None);
        assert!(write_key(&mut settings, "model-typo", "x").is_err());
        assert!(write_key(&mut settings, "workdir", "D:\\nope-not-here").is_err());
    }

    #[test]
    fn every_registry_key_is_settable() {
        let mut settings = Settings::default();
        write_key(&mut settings, "allow-host", "example.com,*.internal").unwrap();
        assert_eq!(
            settings.allow_hosts,
            Some(vec!["example.com".to_string(), "*.internal".to_string()])
        );
        write_key(&mut settings, "allow-any", "false").unwrap();
        assert_eq!(settings.allow_any, Some(false));
        write_key(&mut settings, "allow-any", "").unwrap();
        assert_eq!(settings.allow_any, None);
        write_key(&mut settings, "mode", "rpc").unwrap();
        assert_eq!(settings.mode.as_deref(), Some("rpc"));
        write_key(&mut settings, "component-limits", "wt.cve:1:512").unwrap();
        assert_eq!(
            settings.component_limits.as_ref().unwrap()["wt.cve"].memory_mb,
            Some(512)
        );
        write_key(&mut settings, "no-mcp", "true").unwrap();
        assert_eq!(settings.no_mcp, Some(true));
        write_key(&mut settings, "session-dir", "D://sessions").unwrap();
        assert_eq!(settings.session_dir.as_deref(), Some("D://sessions"));
        // Numeric keys accept `none` as "unset"...
        write_key(&mut settings, "temperature", "none").unwrap();
        assert_eq!(settings.temperature, None);
        // ...while `allow-risk` treats it as a real level.
        write_key(&mut settings, "allow-risk", "none").unwrap();
        assert_eq!(settings.allow_risk.as_deref(), Some("none"));
        let error = write_key(&mut settings, "no-such-key", "1").unwrap_err();
        assert!(error.to_string().contains("unknown config key"));
    }

    #[test]
    fn every_registry_key_reads_back() {
        let settings = Settings::default();
        assert_eq!(config_keys().len(), SettingKey::ALL.len());
        for key in SettingKey::ALL {
            assert!(!key.id().is_empty());
            // A default profile must render without placeholders leaking.
            let value = read_key(&settings, key, Path::new("D://work"));
            assert!(!value.is_empty(), "{} renders empty", key.id());
        }
    }

    #[test]
    fn setup_is_needed_until_key_and_workdir_exist() {
        let mut settings = Settings {
            workdir: Some(std::env::temp_dir().to_string_lossy().into_owned()),
            ..Settings::default()
        };
        assert!(needs_setup(&settings));
        settings.api_key = "sk-test".to_string();
        assert!(!needs_setup(&settings));
        assert!(saved_workdir(&settings).is_some());
        settings.workdir = Some("D:\\definitely-not-here".to_string());
        assert!(saved_workdir(&settings).is_none());
    }

    #[test]
    fn masks_keys() {
        assert_eq!(mask(""), "(未配置)");
        assert_eq!(mask("short"), "********");
        assert_eq!(mask("sk-1234567890abcd"), "sk-1...abcd");
    }
}
