//! Command-line configuration. Persistent agent settings live in `settings`.

use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::settings::Settings;
use crate::tools::ToolSelection;
use crate::wasm::RiskLevel;

pub const HELP: &str = "\
wind-pi - a minimal coding agent in Rust

Usage:
  wind-pi [options] [prompt]

With a prompt, wind-pi answers once and exits. Without one, it starts the TUI.
Press /config there to set the model, base URL, and API key; settings are saved
to ~/.wind-pi/config.json.

Sessions:
  --continue, -c          Continue the most recent session in this directory
  --resume                Open the most recent session (picker in the TUI)
  --session <id|path>     Open a specific session
  --no-session            Do not persist this run
  --session-dir <dir>     Session storage directory
  --fork <id|path>        Copy a session into a new one
  --name <name>           Name the session

Options:
  -m, --model <id>        Override the configured model
      --base-url <url>    Override the configured OpenAI-compatible base URL
      --api-key <key>     Override the configured API key
      --provider <name>   auto, openai, anthropic, google, or bedrock (default: auto)
      --max-tokens <n>    Override the configured output token limit
      --temperature <t>   Override the configured sampling temperature
      --thinking <level>  off, minimal, low, medium, high, xhigh, or max
      --font-size <px>    Classic Windows console font height
      --models <list>    Comma-separated model patterns for Ctrl+P cycling
      --system-prompt <text>        Override the system prompt
      --append-system-prompt <text> Append text to the system prompt (repeatable)
  -nc, --no-context-files          Do not load AGENTS.md / CLAUDE.md
      --max-turns <n>     Tool-calling turns per prompt (0 = unlimited)
      --skill <path>      Load an extra skill file or directory (repeatable)
      --prompt-template <path>
                          Load an extra prompt template file or directory
      --no-skills         Do not discover skills
      --no-prompt-templates
                          Do not discover prompt templates
      --no-themes         Do not load theme files
      --approve           Trust this project and load its settings/resources
      --no-approve        Do not trust this project for this run
      --theme <name|path> TUI theme: dark, light, none, a theme name, or a JSON path
      --context-tokens <n>
                          Request token window; overrides the model catalog
                          (0 disables pruning and compaction)
      --mode <mode>       text, json, or rpc (default: text)
  -t, --tools <list>      Tool patterns; plain names replace the default set,
                          +name adds, -name removes (`*` and `?` allowed)
  -xt, --exclude-tools <list>
                          Tool patterns to disable (same syntax, no leading -)
  -nt, --no-tools         Disable all tools, including wasm components
  -nbt, --no-builtin-tools
                          Disable built-in tools, keep wasm components
      --components <dir>  wasm directory (default: ./Component, ./components, then config)
      --no-components     Do not load .wasm components
      --no-mcp            Do not start MCP servers
      --allow-host <host> Allow host or *.suffix (repeatable; default: loopback)
      --allow-private     Allow private IPv4 targets
      --allow-any         Allow any target (testing only)
      --allow-risk <level> Highest component risk: none/low/medium/high/critical (default: medium)
  -C, --cwd <dir>         Working directory
      --verbose           Print full tool results in one-shot mode
      --no-color          Disable ANSI colors
  -h, --help              Show this help
  -V, --version           Show the version
      --list-models [search]  List known models and exit

Subcommands:
  auth login|logout|check|status
                          Manage the saved API key

Environment (override the config file):
  WIND_PI_API_KEY / OPENAI_API_KEY
  WIND_PI_BASE_URL / OPENAI_BASE_URL
  WIND_PI_MODEL
  WIND_PI_MAX_TURNS
  WIND_PI_CONTEXT_TOKENS   Request token window (0 disables pruning)
  WIND_PI_SHELL           Shell used by the bash tool
  WIND_PI_COMPONENTS      Directory of windtoolkit .wasm components
  WIND_PI_HOME            Configuration directory (default: ~/.wind-pi)
  NO_COLOR                Disable ANSI colors
";

/// What the command line asked for.
#[derive(Debug, Clone)]
pub enum Invocation {
    Help,
    Version,
    Run(Box<Config>),
}

/// Command-line values that override the config file and environment.
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub thinking: Option<String>,
    pub max_turns: Option<usize>,
    pub context_tokens: Option<u32>,
    pub theme: Option<String>,
    pub font_size: Option<u16>,
    pub models: Option<Vec<String>>,
}

impl Overrides {
    /// Applies every value explicitly given on the command line.
    pub fn apply(&self, settings: &mut Settings) {
        if let Some(provider) = &self.provider {
            settings.provider = Some(provider.clone());
        }
        if let Some(model) = &self.model {
            settings.model = model.clone();
        }
        if let Some(base_url) = &self.base_url {
            settings.base_url = base_url.clone();
        }
        if let Some(api_key) = &self.api_key {
            settings.api_key = api_key.clone();
        }
        if let Some(max_tokens) = self.max_tokens {
            settings.max_tokens = Some(max_tokens);
        }
        if let Some(temperature) = self.temperature {
            settings.temperature = Some(temperature);
        }
        if let Some(thinking) = &self.thinking {
            settings.thinking = Some(thinking.clone());
        }
        if let Some(max_turns) = self.max_turns {
            settings.max_turns = max_turns;
        }
        if let Some(tokens) = self.context_tokens {
            settings.context_tokens = Some(tokens);
        }
        if let Some(theme) = &self.theme {
            settings.theme = Some(theme.clone());
        }
        if let Some(font_size) = self.font_size {
            settings.font_size = Some(font_size);
        }
        if let Some(models) = &self.models {
            settings.scoped_models = Some(models.clone());
        }
    }
}

/// Everything one run needs beyond the loaded settings.
#[derive(Debug, Clone)]
pub struct Config {
    pub overrides: Overrides,
    pub cwd: PathBuf,
    pub verbose: bool,
    pub color: bool,
    /// When set, answer once and exit instead of starting the TUI.
    pub prompt: Option<String>,
    pub mode: Mode,
    pub session: SessionChoice,
    pub session_dir: Option<PathBuf>,
    pub session_name: Option<String>,
    pub fork: Option<String>,
    pub print: bool,
    /// Tool filter from `--tools` and `--exclude-tools`.
    pub tools: ToolSelection,
    /// Disables every tool, including WASM components.
    pub no_tools: bool,
    /// Disables the built-in tools but keeps WASM components.
    pub no_builtin_tools: bool,
    pub components_dir: Option<PathBuf>,
    pub no_components: bool,
    pub no_mcp: bool,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Vec<String>,
    pub no_context_files: bool,
    pub skill_paths: Vec<PathBuf>,
    pub template_paths: Vec<PathBuf>,
    pub no_skills: bool,
    pub no_prompt_templates: bool,
    pub no_themes: bool,
    /// `Some(true)` trusts the project for this run; `Some(false)` refuses.
    pub approve: Option<bool>,
    pub allow_hosts: Vec<String>,
    pub allow_private: bool,
    pub allow_any: bool,
    pub allow_risk: RiskLevel,
}

/// How output is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Text,
    Json,
    Rpc,
}

/// How this invocation picks its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChoice {
    New,
    Continue,
    Resume,
    Open(String),
    None,
}

/// Parses arguments into an invocation.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Invocation> {
    let mut overrides = Overrides::default();
    let mut cwd = env::current_dir().context("could not determine the working directory")?;
    let mut verbose = false;
    let mut color = env::var_os("NO_COLOR").is_none();
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut session = SessionChoice::New;
    let mut session_explicit = false;
    let mut session_dir = None;
    let mut session_name = None;
    let mut fork = None;
    let mut print = false;
    let mut mode = Mode::Text;
    let mut tool_entries: Vec<String> = Vec::new();
    let mut no_tools = false;
    let mut no_builtin_tools = false;
    let mut components_dir =
        env::var_os("WIND_PI_COMPONENTS").or_else(|| env::var_os("PI_RUST_COMPONENTS")).map(PathBuf::from);
    let mut no_components = false;
    let mut no_mcp = false;
    let mut system_prompt = None;
    let mut append_system_prompt = Vec::new();
    let mut no_context_files = false;
    let mut skill_paths = Vec::new();
    let mut template_paths = Vec::new();
    let mut no_skills = false;
    let mut no_prompt_templates = false;
    let mut no_themes = false;
    let mut approve = None;
    let mut allow_hosts = Vec::new();
    let mut allow_private = false;
    let mut allow_any = false;
    let mut allow_risk = RiskLevel::Medium;

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Invocation::Help),
            "-V" | "--version" => return Ok(Invocation::Version),
            "-m" | "--model" => overrides.model = Some(next_value(&mut args, &arg)?),
            "--base-url" => overrides.base_url = Some(next_value(&mut args, &arg)?),
            "--api-key" => overrides.api_key = Some(next_value(&mut args, &arg)?),
            "--provider" => overrides.provider = Some(next_value(&mut args, &arg)?),
            "--max-tokens" => overrides.max_tokens = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?),
            "--temperature" => overrides.temperature = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?),
            "--thinking" => overrides.thinking = Some(next_value(&mut args, &arg)?),
            "--font-size" => overrides.font_size = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?),
            "--models" => overrides.models = Some(parse_list(&next_value(&mut args, &arg)?)),
            "--max-turns" => {
                overrides.max_turns = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?);
            }
            "--skill" => skill_paths.push(PathBuf::from(next_value(&mut args, &arg)?)),
            "--prompt-template" => {
                template_paths.push(PathBuf::from(next_value(&mut args, &arg)?));
            }
            "--no-skills" => no_skills = true,
            "--no-prompt-templates" => no_prompt_templates = true,
            "--no-themes" => no_themes = true,
            "--approve" => approve = Some(true),
            "--no-approve" => approve = Some(false),
            "--theme" => overrides.theme = Some(next_value(&mut args, &arg)?),
            "--context-tokens" => {
                overrides.context_tokens = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?);
            }
            "-C" | "--cwd" => cwd = PathBuf::from(next_value(&mut args, &arg)?),
            "-c" | "--continue" => {
                set_session(&mut session, &mut session_explicit, SessionChoice::Continue)?;
            }
            "--resume" => {
                set_session(&mut session, &mut session_explicit, SessionChoice::Resume)?;
            }
            "--session" => {
                let value = next_value(&mut args, &arg)?;
                set_session(
                    &mut session,
                    &mut session_explicit,
                    SessionChoice::Open(value),
                )?;
            }
            "--no-session" => {
                set_session(&mut session, &mut session_explicit, SessionChoice::None)?;
            }
            "--session-dir" => session_dir = Some(PathBuf::from(next_value(&mut args, &arg)?)),
            "--name" => session_name = Some(next_value(&mut args, &arg)?),
            "--fork" => fork = Some(next_value(&mut args, &arg)?),
            "-p" | "--print" => print = true,
            "--mode" => {
                mode = match next_value(&mut args, &arg)?.as_str() {
                    "text" => Mode::Text,
                    "json" => Mode::Json,
                    "rpc" => Mode::Rpc,
                    other => bail!("unknown mode: {other}. Use text, json, or rpc."),
                };
            }
            "-t" | "--tools" => {
                tool_entries.extend(parse_list(&next_value(&mut args, &arg)?));
            }
            "-xt" | "--exclude-tools" => {
                for name in parse_list(&next_value(&mut args, &arg)?) {
                    tool_entries.push(format!("-{name}"));
                }
            }
            "-nt" | "--no-tools" => no_tools = true,
            "-nbt" | "--no-builtin-tools" => no_builtin_tools = true,
            "--components" => components_dir = Some(PathBuf::from(next_value(&mut args, &arg)?)),
            "--no-components" => no_components = true,
            "--no-mcp" => no_mcp = true,
            "--system-prompt" => system_prompt = Some(next_value(&mut args, &arg)?),
            "--append-system-prompt" => append_system_prompt.push(next_value(&mut args, &arg)?),
            "-nc" | "--no-context-files" => no_context_files = true,
            "--allow-host" => allow_hosts.push(next_value(&mut args, &arg)?),
            "--allow-private" => allow_private = true,
            "--allow-any" => allow_any = true,
            "--allow-risk" => {
                let value = next_value(&mut args, &arg)?;
                allow_risk = RiskLevel::parse(&value)
                    .ok_or_else(|| anyhow::anyhow!("--allow-risk expects none/low/medium/high/critical"))?;
            }
            "--verbose" => verbose = true,
            "--no-color" => color = false,
            other if other.starts_with('-') => {
                bail!("unknown option: {other}. See --help.")
            }
            _ => prompt_parts.push(arg),
        }
    }

    if !cwd.is_dir() {
        bail!("working directory does not exist: {}", cwd.display());
    }

    let prompt = if prompt_parts.is_empty() {
        None
    } else {
        Some(prompt_parts.join(" "))
    };

    Ok(Invocation::Run(Box::new(Config {
        overrides,
        cwd,
        verbose,
        color,
        prompt,
        mode,
        session,
        session_dir,
        session_name,
        fork,
        print,
        tools: ToolSelection::classify(tool_entries),
        no_tools,
        no_builtin_tools,
        components_dir,
        no_components,
        no_mcp,
        system_prompt,
        append_system_prompt,
        no_context_files,
        skill_paths,
        template_paths,
        no_skills,
        no_prompt_templates,
        no_themes,
        approve,
        allow_hosts,
        allow_private,
        allow_any,
        allow_risk,
    })))
}

fn set_session(
    session: &mut SessionChoice,
    explicit: &mut bool,
    value: SessionChoice,
) -> Result<()> {
    if *explicit {
        bail!("only one of --continue, --resume, --session, --no-session may be used");
    }
    *session = value;
    *explicit = true;
    Ok(())
}

fn next_value<I: Iterator<Item = String>>(args: &mut I, flag: &str) -> Result<String> {
    args.next()
        .with_context(|| format!("{flag} requires a value"))
}

fn parse_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

fn parse_number<T: std::str::FromStr>(value: &str, flag: &str) -> Result<T> {
    value
        .parse()
        .map_err(|_| anyhow::anyhow!("{flag} expects a number, got: {value}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_prompt_and_options() {
        let invocation = parse(vec![
            "--api-key".to_string(),
            "secret".to_string(),
            "-m".to_string(),
            "my-model".to_string(),
            "fix".to_string(),
            "the".to_string(),
            "tests".to_string(),
        ])
        .unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        assert_eq!(config.overrides.api_key.as_deref(), Some("secret"));
        assert_eq!(config.overrides.model.as_deref(), Some("my-model"));
        assert_eq!(config.prompt.as_deref(), Some("fix the tests"));
        assert!(config.color);
    }

    #[test]
    fn rejects_unknown_options() {
        let error = parse(vec!["--nope".to_string()]).unwrap_err();
        assert!(error.to_string().contains("unknown option"));
    }

    #[test]
    fn version_and_help_short_circuit() {
        assert!(matches!(parse(vec!["--help".to_string()]), Ok(Invocation::Help)));
        assert!(matches!(parse(vec!["-V".to_string()]), Ok(Invocation::Version)));
    }

    #[test]
    fn overrides_replace_settings_values() {
        let mut settings = Settings::default();
        let overrides = Overrides {
            model: Some("other".to_string()),
            max_turns: Some(7),
            ..Overrides::default()
        };
        overrides.apply(&mut settings);
        assert_eq!(settings.model, "other");
        assert_eq!(settings.max_turns, 7);
        assert_eq!(settings.base_url, Settings::default().base_url);
    }
}

#[cfg(test)]
mod tool_tests {
    use super::*;

    #[test]
    fn parses_tool_filters() {
        let invocation = parse(vec![
            "--tools".to_string(),
            "read,grep".to_string(),
            "--exclude-tools".to_string(),
            "bash".to_string(),
            "hi".to_string(),
        ])
        .unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        assert_eq!(
            config.tools,
            ToolSelection {
                plain: vec!["read".to_string(), "grep".to_string()],
                add: Vec::new(),
                remove: vec!["bash".to_string()],
            }
        );
        assert!(!config.no_tools);
        assert!(!config.no_builtin_tools);
    }

    #[test]
    fn parses_signed_tool_patterns() {
        let invocation = parse(vec![
            "--tools".to_string(),
            "+hash_identify,-bash,*scan*".to_string(),
            "hi".to_string(),
        ])
        .unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        assert_eq!(config.tools.add, vec!["hash_identify".to_string()]);
        assert_eq!(config.tools.remove, vec!["bash".to_string()]);
        assert_eq!(config.tools.plain, vec!["*scan*".to_string()]);
    }

    #[test]
    fn parses_no_tools() {
        let invocation = parse(vec!["--no-tools".to_string(), "hi".to_string()]).unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        assert!(config.no_tools);
    }

    #[test]
    fn parses_no_builtin_tools() {
        let invocation = parse(vec!["--no-builtin-tools".to_string(), "hi".to_string()]).unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        assert!(config.no_builtin_tools);
        assert!(!config.no_tools);
    }
}

#[cfg(test)]
mod mode_tests {
    use super::*;

    #[test]
    fn parses_output_modes() {
        let invocation = parse(vec![
            "--mode".to_string(),
            "json".to_string(),
            "--api-key".to_string(),
            "k".to_string(),
            "hi".to_string(),
        ])
        .unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        assert_eq!(config.mode, Mode::Json);

        let error = parse(vec![
            "--mode".to_string(),
            "bogus".to_string(),
            "--api-key".to_string(),
            "k".to_string(),
        ])
        .unwrap_err();
        assert!(error.to_string().contains("unknown mode"));
    }
}
