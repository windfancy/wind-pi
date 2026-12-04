//! `auth` subcommands: manage the saved API key.

use std::io::{self, Write};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::settings::Settings;

/// One `auth` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthCommand {
    Login {
        api_key: Option<String>,
        provider: Option<String>,
        base_url: Option<String>,
        model: Option<String>,
    },
    Logout,
    Check {
        json: bool,
    },
    Status {
        json: bool,
    },
}

/// Parses `wind-pi auth <command> [options]`.
pub fn parse_args(args: &[String]) -> Result<AuthCommand> {
    let command = args.first().map(String::as_str).unwrap_or("status");
    let mut api_key = None;
    let mut provider = None;
    let mut base_url = None;
    let mut model = None;
    let mut json = false;

    let mut index = 1;
    while index < args.len() {
        let argument = &args[index];
        index += 1;
        match argument.as_str() {
            "--api-key" => api_key = Some(next_value(args, &mut index, "--api-key")?),
            "--provider" => provider = Some(next_value(args, &mut index, "--provider")?),
            "--base-url" => base_url = Some(next_value(args, &mut index, "--base-url")?),
            "--model" => model = Some(next_value(args, &mut index, "--model")?),
            "--json" => json = true,
            other => bail!("unknown auth option: {other}"),
        }
    }

    match command {
        "login" => Ok(AuthCommand::Login {
            api_key,
            provider,
            base_url,
            model,
        }),
        "logout" => Ok(AuthCommand::Logout),
        "check" => Ok(AuthCommand::Check { json }),
        "status" => Ok(AuthCommand::Status { json }),
        other => bail!("unknown auth command: {other}. Use login, logout, check, or status."),
    }
}

fn next_value(args: &[String], index: &mut usize, flag: &str) -> Result<String> {
    let value = args
        .get(*index)
        .with_context(|| format!("{flag} requires a value"))?;
    *index += 1;
    Ok(value.clone())
}

/// Runs an auth command and returns the process exit code.
pub fn run(command: AuthCommand) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let mut settings = Settings::load_layered(&cwd).unwrap_or_default();
    settings.apply_env();

    match command {
        AuthCommand::Login {
            api_key,
            provider,
            base_url,
            model,
        } => {
            let key = match api_key {
                Some(key) => key,
                None => {
                    let from_env = std::env::var("WIND_PI_API_KEY")
                        .or_else(|_| std::env::var("PI_RUST_API_KEY"))
                        .or_else(|_| std::env::var("OPENAI_API_KEY"))
                        .ok()
                        .filter(|key| !key.trim().is_empty());
                    match from_env {
                        Some(key) => key,
                        None => read_key()?,
                    }
                }
            };
            if key.trim().is_empty() {
                bail!("no API key provided");
            }
            settings.api_key = key.trim().to_string();
            if let Some(provider) = provider {
                settings.provider = Some(provider);
            }
            if let Some(base_url) = base_url {
                settings.base_url = base_url;
            }
            if let Some(model) = model {
                settings.model = model;
            }
            let path = Settings::default_path();
            settings.save_to(&path)?;
            println!("saved credentials to {}", path.display());
            Ok(0)
        }
        AuthCommand::Logout => {
            settings.api_key.clear();
            let path = Settings::default_path();
            settings.save_to(&path)?;
            println!("removed the saved API key");
            Ok(0)
        }
        AuthCommand::Check { json } => {
            let configured = !settings.api_key.trim().is_empty();
            if json {
                println!(
                    "{}",
                    json!({
                        "configured": configured,
                        "provider": settings.provider.clone().unwrap_or_else(|| "auto".to_string()),
                        "model": settings.model,
                        "baseUrl": settings.base_url,
                    })
                );
            } else if configured {
                println!(
                    "configured: provider={} model={}",
                    settings.provider.as_deref().unwrap_or("auto"),
                    settings.model
                );
            } else {
                eprintln!(
                    "not configured: set WIND_PI_API_KEY or run `wind-pi auth login`"
                );
            }
            Ok(if configured { 0 } else { 1 })
        }
        AuthCommand::Status { json } => {
            let configured = !settings.api_key.trim().is_empty();
            let masked = if configured {
                mask_key(&settings.api_key)
            } else {
                "(none)".to_string()
            };
            if json {
                println!(
                    "{}",
                    json!({
                        "configured": configured,
                        "apiKey": masked,
                        "provider": settings.provider.clone().unwrap_or_else(|| "auto".to_string()),
                        "model": settings.model,
                        "baseUrl": settings.base_url,
                        "config": Settings::default_path(),
                    })
                );
            } else {
                println!("provider: {}", settings.provider.as_deref().unwrap_or("auto"));
                println!("model: {}", settings.model);
                println!("base URL: {}", settings.base_url);
                println!("api key: {masked}");
                println!("config: {}", Settings::default_path().display());
            }
            Ok(0)
        }
    }
}

fn read_key() -> Result<String> {
    print!("API key: ");
    io::stdout().flush().ok();
    let mut key = String::new();
    io::stdin()
        .read_line(&mut key)
        .context("failed to read the API key from stdin")?;
    Ok(key.trim().to_string())
}

fn mask_key(key: &str) -> String {
    let characters: Vec<char> = key.chars().collect();
    if characters.len() <= 8 {
        return "********".to_string();
    }
    let head: String = characters[..4].iter().collect();
    let tail: String = characters[characters.len() - 4..].iter().collect();
    format!("{head}...{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_login_options() {
        let command = parse_args(&[
            "login".to_string(),
            "--api-key".to_string(),
            "sk-test".to_string(),
            "--provider".to_string(),
            "anthropic".to_string(),
            "--model".to_string(),
            "claude-sonnet-4-5".to_string(),
        ])
        .unwrap();
        assert_eq!(
            command,
            AuthCommand::Login {
                api_key: Some("sk-test".to_string()),
                provider: Some("anthropic".to_string()),
                base_url: None,
                model: Some("claude-sonnet-4-5".to_string()),
            }
        );
    }

    #[test]
    fn parses_check_json() {
        assert_eq!(
            parse_args(&["check".to_string(), "--json".to_string()]).unwrap(),
            AuthCommand::Check { json: true }
        );
    }

    #[test]
    fn rejects_unknown_commands() {
        let error = parse_args(&["nope".to_string()]).unwrap_err();
        assert!(error.to_string().contains("unknown auth command"));
    }

    #[test]
    fn masks_keys() {
        assert_eq!(mask_key("short"), "********");
        assert_eq!(mask_key("sk-1234567890abcd"), "sk-1...abcd");
    }
}
