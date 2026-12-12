//! Command-line configuration. Persistent agent settings live in `settings`.

use std::collections::HashMap;
use std::env;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::risk::RiskLevel;
use crate::settings::Settings;
use crate::tools::ToolSelection;

pub const HELP: &str = "\
wind-pi - a minimal coding agent in Rust

Usage:
  wind-pi [options] [prompt]

With a prompt, wind-pi answers once and exits. Without one, it starts the TUI.
The first start asks for a domestic model vendor, an API key, and a work dir;
`wind-pi config` shows and changes those settings later.

Every option below can also be saved in the settings file, so it does not have
to be repeated on the command line. `wind-pi config keys` lists the names and
current values; `wind-pi config set <option> <value>` writes one. Precedence is
command line > environment > settings file > built-in default.

Commands (before any option):
  wind-pi config ...      Show and change saved settings
  wind-pi memory ...      Review the cross-session fact store (wind-pi memory --help)
  wind-pi auth ...        Manage stored credentials

Sessions:
  --no-session            Do not persist this run
  --session-dir <dir>     Session storage directory
      --store <backend>       Session store: sqlite (default) or jsonl
      --reflector <mode>      Retry after a broken turn: rule (default) or none
  --planner <mode>        Plan the objective first: static (default) or recursive
  --planner-analyze       Analyze the objective (definition of done) before planning
  --goal                  Re-plan until the objective is met (needs recursive + analyze)
  --max-revisions <n>     Maximum re-plan rounds before stopping (default 2)

Every run starts a new session. Picking one — resume, continue, switch, rename,
clone, fork, export, import, share — is `/session` in the TUI, which is the only
entry point for those verbs.

Options:
  -m, --model <id>        Override the configured model (or pick a configured one)
      --base-url <url>    Override the configured OpenAI-compatible base URL
      --api-key <key>     Override the configured API key
      --provider <name>   auto, a domestic preset (deepseek, dashscope, zhipu,
                          moonshot, volcengine, hunyuan, qianfan, spark,
                          siliconflow, minimax, stepfun), openai, anthropic,
                          google, or bedrock (default: auto)
      --max-tokens <n>    Override the configured output token limit
      --temperature <t>   Override the configured sampling temperature
      --thinking <level>  off, minimal, low, medium, high, xhigh, or max
      --font-size <px>    Classic Windows console font height
      --models <list>    Comma-separated model patterns for Ctrl+P cycling
      --system-prompt <text>        Override the system prompt
      --append-system-prompt <text> Append text to the system prompt (repeatable)
  -nc, --no-context-files          Do not load AGENTS.md / CLAUDE.md
      --max-turns <n>     Tool-calling turns per prompt (0 = unlimited). At the
                          limit the model gets one final turn without tools
      --skill <path>      Load an extra skill file or directory (repeatable)
      --prompt-template <path>
                          Load an extra prompt template file or directory
      --no-skills         Do not discover skills
      --no-prompt-templates
                          Do not discover prompt templates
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
                          Disable built-in tools, keep /plusin-loaded plugins
      --components <dir>  allowed root for /plusin load (default: ./Component, ./components, then config)
      --no-components     Disallow /plusin load entirely
      --no-mcp            Do not start MCP servers
      --memory            Inject remembered facts into the system prompt
      --no-memory         Ignore memory files for this run (nothing is written)
      --allow-host <host> Allow host, *.suffix, or CIDR (repeatable; default: loopback)
      --allow-private     Allow private IPv4/IPv6 targets
      --allow-any         Allow any target (testing only)
      --allow-risk <level> Highest component risk: none/low/medium/high/critical (default: medium)
      --proxy <url>       HTTP/SOCKS proxy (repeatable; http, https, socks4, socks5)
      --proxy-file <file> Read proxies from a file, one per line
      --allow-dir <dir>    Allow generic fs_list/fs_read/wordlist access under this directory (repeatable)
      --listen-any         Allow generic listener_open to bind non-loopback addresses
      --net-probe <addr>   Optional host:port used only to discover the primary interface
      --component-limit <id>:<instances>:<memory_mb>  Generic per-component resource policy
  -C, --cwd <dir>         Working directory (default: the saved work dir)
      --verbose           Print full tool results in one-shot mode
  -h, --help              Show this help
  -V, --version           Show the version
      --list-models [search]  List known models and the configured ones, then exit

Subcommands:
  auth login|logout|check|status
                          Manage the saved API key
  config [show|path|keys|list|profiles|get|set|setup]
                          Show or change any saved option: the configured
                          models, their keys, the vendor, and the work dir

Environment (override the config file):
  WIND_PI_API_KEY / OPENAI_API_KEY
  WIND_PI_BASE_URL / OPENAI_BASE_URL
  WIND_PI_MODEL
  WIND_PI_PROVIDER
  WIND_PI_WORKDIR         Working directory when -C/--cwd is absent
  WIND_PI_MAX_TURNS
  WIND_PI_CONTEXT_TOKENS   Request token window (0 disables pruning)
  WIND_PI_ALLOW_RISK      Highest component risk (none/low/medium/high/critical)
  WIND_PI_ALLOW_HOST      Comma-separated allowed hosts
  WIND_PI_ALLOW_DIR       Comma-separated read roots
  WIND_PI_MODE            Output mode (text, json, rpc)
  WIND_PI_SHELL           Shell used by the bash tool
  WIND_PI_COMPONENTS      Directory of windtoolkit .wasm components
  WIND_PI_HOME            Configuration directory (default: the exe's directory)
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
            // `-m` 同时接受已配置模型的名字与它内部的模型 id：那样端点、Key、
            // 上下文跟着一起换，而不是只改一个字符串。
            if !settings.select_profile(model) {
                let name = settings
                    .model_profiles
                    .iter()
                    .find(|profile| profile.model.eq_ignore_ascii_case(model))
                    .map(|profile| profile.name.clone());
                match name {
                    Some(name) => {
                        settings.select_profile(&name);
                    }
                    None => settings.model = model.clone(),
                }
            }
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
    /// Whether `-C/--cwd` was given. When it was not, the saved `workdir`
    /// setting decides the working directory.
    pub cwd_explicit: bool,
    pub verbose: bool,
    /// When set, answer once and exit instead of starting the TUI.
    pub prompt: Option<String>,
    pub mode: Mode,
    pub session: SessionChoice,
    pub session_dir: Option<PathBuf>,
    /// Which backend persists sessions (`--store`).
    pub store: StoreChoice,
    /// What the loop does after a turn that failed or stopped early.
    pub reflector: crate::modes::Reflector,
    /// Whether a planning request runs before the loop (`--planner`).
    pub planner: crate::modes::Planner,
    /// Run a structured analysis pass before decomposition (`--planner-analyze`).
    pub planner_analyze: bool,
    /// Enable the goal loop (`--goal`).
    pub goal_enabled: bool,
    /// Maximum plan revisions (`--max-revisions`).
    pub max_revisions: u32,
    /// Tool filter from `--tools` and `--exclude-tools`.
    pub tools: ToolSelection,
    /// Disables every tool, including WASM components.
    pub no_tools: bool,
    /// Disables the built-in tools but keeps WASM components.
    pub no_builtin_tools: bool,
    pub components_dir: Option<PathBuf>,
    pub no_components: bool,
    pub no_mcp: bool,
    /// Inject remembered facts (and allow `/remember` to write them).
    pub memory: bool,
    /// `--no-memory`: the files are not read or written this run, and
    /// `/memory on` cannot undo it. Separate from `memory` so the interface can
    /// tell "off, but switchable" from "off for this run".
    pub no_memory: bool,
    pub system_prompt: Option<String>,
    pub append_system_prompt: Vec<String>,
    pub no_context_files: bool,
    pub skill_paths: Vec<PathBuf>,
    pub template_paths: Vec<PathBuf>,
    pub no_skills: bool,
    pub no_prompt_templates: bool,
    /// `Some(true)` trusts the project for this run; `Some(false)` refuses.
    pub approve: Option<bool>,
    pub allow_hosts: Vec<String>,
    pub allow_private: bool,
    pub allow_any: bool,
    pub allow_risk: RiskLevel,
    pub proxies: Vec<String>,
    pub read_roots: Vec<PathBuf>,
    pub listen_any: bool,
    pub net_probe: Option<String>,
    pub component_limits: HashMap<String, crate::components::ComponentLimit>,
}

/// How output is produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Text,
    Json,
    Rpc,
}

/// Where sessions are persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreChoice {
    /// One JSONL file per session; portable and greppable, no cross-process
    /// write detection.
    Jsonl,
    /// One database file; WAL lets several instances write, with a version
    /// check instead of a silently diverging leaf.
    Sqlite,
}

impl StoreChoice {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "jsonl" => Ok(Self::Jsonl),
            "sqlite" | "db" => Ok(Self::Sqlite),
            other => bail!("unknown store: {other}. Use jsonl or sqlite."),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jsonl => "jsonl",
            Self::Sqlite => "sqlite",
        }
    }
}

/// How this invocation picks its session.
///
/// Older builds also had `Continue`, `Resume` and `Open(<id|path>)` here, plus
/// `--fork` and `--name`. Those verbs duplicate `/session continue|resume|<id>`,
/// `/session clone` and `/session rename`, so the command line lost them: the
/// interactive `/session` panel is the only entry point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionChoice {
    New,
    None,
}

/// Parses arguments into an invocation using built-in defaults.
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Invocation> {
    parse_with_settings(args, &Settings::default())
}

/// Parses arguments with `settings` as the default for every option.
///
/// Precedence is command line > environment > settings file > built-in default:
/// the caller loads the file and applies `WIND_PI_*` first, so an option saved
/// with `wind-pi config set` behaves exactly like the matching flag.
///
/// List options that accumulate (`--allow-host`, `--allow-dir`, `--proxy`,
/// `--skill`, `--prompt-template`, `--append-system-prompt`) append to the
/// configured list; the tool selectors replace it, because mixing two pattern
/// sets has no predictable meaning.
pub fn parse_with_settings<I: IntoIterator<Item = String>>(
    args: I,
    settings: &Settings,
) -> Result<Invocation> {
    let mut overrides = Overrides::default();
    let mut cwd = env::current_dir().context("could not determine the working directory")?;
    let mut cwd_explicit = false;
    let mut verbose = settings.verbose.unwrap_or(false);
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut session = if settings.no_session.unwrap_or(false) {
        SessionChoice::None
    } else {
        SessionChoice::New
    };
    let mut session_dir = settings.session_dir.clone().map(PathBuf::from);
    let mut store = settings
        .store
        .as_deref()
        .map(StoreChoice::parse)
        .transpose()?
        .unwrap_or(StoreChoice::Sqlite);
    let mut reflector = settings
        .reflector
        .as_deref()
        .and_then(crate::modes::Reflector::parse)
        .unwrap_or(crate::modes::Reflector::Rule);
    let mut planner = settings
        .planner
        .as_deref()
        .and_then(crate::modes::Planner::parse)
        .unwrap_or(crate::modes::Planner::Static);
    let mut planner_analyze = settings.planner_analyze.unwrap_or(false);
    let mut goal_enabled = settings.goal_enabled.unwrap_or(false);
    let mut max_revisions = settings.max_revisions.unwrap_or(2);
    let mut mode = settings
        .mode
        .as_deref()
        .map(parse_mode)
        .transpose()?
        .unwrap_or(Mode::Text);
    let mut cli_tools: Vec<String> = Vec::new();
    let mut cli_excludes: Vec<String> = Vec::new();
    let mut no_tools = settings.no_tools.unwrap_or(false);
    let mut no_builtin_tools = settings.no_builtin_tools.unwrap_or(false);
    let mut components_dir = settings
        .components
        .clone()
        .map(PathBuf::from)
        .or_else(|| env::var_os("WIND_PI_COMPONENTS").map(PathBuf::from));
    let mut no_components = settings.no_components.unwrap_or(false);
    let mut no_mcp = settings.no_mcp.unwrap_or(false);
    let mut system_prompt = settings.system_prompt.clone();
    let mut append_system_prompt = settings.append_system_prompt.clone().unwrap_or_default();
    let mut no_context_files = settings.no_context_files.unwrap_or(false);
    let mut skill_paths: Vec<PathBuf> = settings
        .skills
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let mut template_paths: Vec<PathBuf> = settings
        .prompt_templates
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let mut no_skills = settings.no_skills.unwrap_or(false);
    let mut no_prompt_templates = settings.no_prompt_templates.unwrap_or(false);
    let mut memory = settings.memory.enabled;
    let mut no_memory = false;
    let mut approve = settings.approve;
    let mut allow_hosts = settings.allow_hosts.clone().unwrap_or_default();
    let mut allow_private = settings.allow_private.unwrap_or(false);
    let mut allow_any = settings.allow_any.unwrap_or(false);
    let mut allow_risk = match settings.allow_risk.as_deref() {
        Some(value) => RiskLevel::parse(value).ok_or_else(|| {
            anyhow::anyhow!("settings allow_risk expects none/low/medium/high/critical")
        })?,
        None => RiskLevel::Medium,
    };
    let mut proxies = settings.proxies.clone().unwrap_or_default();
    // A configured proxy file is a convenience, not a requirement: a missing or
    // unreadable file must not stop startup.
    if let Some(path) = settings.proxy_file.as_deref()
        && let Ok(text) = std::fs::read_to_string(path)
    {
        for line in text.lines() {
            let line = line.trim();
            if !line.is_empty() && !line.starts_with('#') {
                proxies.push(line.to_string());
            }
        }
    }
    let mut read_roots: Vec<PathBuf> = settings
        .allow_dirs
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect();
    let mut listen_any = settings.listen_any.unwrap_or(false);
    let mut net_probe = settings.net_probe.clone();
    let mut component_limits: HashMap<String, crate::components::ComponentLimit> = settings
        .component_limits
        .as_ref()
        .map(|limits| {
            limits
                .iter()
                .map(|(id, limit)| {
                    (
                        id.clone(),
                        crate::components::ComponentLimit {
                            instances: limit.instances.unwrap_or(1),
                            memory_mb: limit.memory_mb.map(|value| value as u64).unwrap_or(512),
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default();

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Invocation::Help),
            "-V" | "--version" => return Ok(Invocation::Version),
            "-m" | "--model" => overrides.model = Some(next_value(&mut args, &arg)?),
            "--base-url" => overrides.base_url = Some(next_value(&mut args, &arg)?),
            "--api-key" => overrides.api_key = Some(next_value(&mut args, &arg)?),
            "--provider" => overrides.provider = Some(next_value(&mut args, &arg)?),
            "--max-tokens" => {
                overrides.max_tokens = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?)
            }
            "--temperature" => {
                overrides.temperature = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?)
            }
            "--thinking" => overrides.thinking = Some(next_value(&mut args, &arg)?),
            "--font-size" => {
                overrides.font_size = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?)
            }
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
            "--approve" => approve = Some(true),
            "--no-approve" => approve = Some(false),
            "--theme" => overrides.theme = Some(next_value(&mut args, &arg)?),
            "--context-tokens" => {
                overrides.context_tokens = Some(parse_number(&next_value(&mut args, &arg)?, &arg)?);
            }
            "-C" | "--cwd" => {
                cwd = PathBuf::from(next_value(&mut args, &arg)?);
                cwd_explicit = true;
            }
            "--no-session" => session = SessionChoice::None,
            "--session-dir" => session_dir = Some(PathBuf::from(next_value(&mut args, &arg)?)),
            "--store" => store = StoreChoice::parse(&next_value(&mut args, &arg)?)?,
            "--reflector" => {
                let value = next_value(&mut args, &arg)?;
                reflector = crate::modes::Reflector::parse(&value).ok_or_else(|| {
                    anyhow::anyhow!("unknown reflector: {value}. Use rule or none.")
                })?;
            }
            "--planner" => {
                let value = next_value(&mut args, &arg)?;
                planner = crate::modes::Planner::parse(&value).ok_or_else(|| {
                    anyhow::anyhow!("unknown planner: {value}. Use static or recursive.")
                })?;
            }
            "--planner-analyze" => planner_analyze = true,
            "--no-planner-analyze" => planner_analyze = false,
            "--goal" => goal_enabled = true,
            "--no-goal" => goal_enabled = false,
            "--max-revisions" => {
                max_revisions = next_value(&mut args, &arg)?.parse::<u32>()?;
            }
            // The session verbs live in `/session`; the flags that used to pick
            // a session at startup would be a second entry point, so they name
            // their replacement instead of turning into "unknown option".
            "-c" | "--continue" | "--resume" | "--session" | "--fork" | "--name" => {
                bail!(
                    "{arg} is gone: pick a session with /session in the TUI \
                     (list, resume, continue, <id>, new, rename, clone, export, import, share)"
                );
            }
            "--mode" => mode = parse_mode(&next_value(&mut args, &arg)?)?,
            "-t" | "--tools" => {
                cli_tools.extend(parse_list(&next_value(&mut args, &arg)?));
            }
            "-xt" | "--exclude-tools" => {
                cli_excludes.extend(parse_list(&next_value(&mut args, &arg)?));
            }
            "-nt" | "--no-tools" => no_tools = true,
            "-nbt" | "--no-builtin-tools" => no_builtin_tools = true,
            "--components" => components_dir = Some(PathBuf::from(next_value(&mut args, &arg)?)),
            "--no-components" => no_components = true,
            "--no-mcp" => no_mcp = true,
            "--memory" => memory = true,
            "--no-memory" => {
                memory = false;
                no_memory = true;
            }
            "--system-prompt" => system_prompt = Some(next_value(&mut args, &arg)?),
            "--append-system-prompt" => append_system_prompt.push(next_value(&mut args, &arg)?),
            "-nc" | "--no-context-files" => no_context_files = true,
            "--allow-host" => allow_hosts.push(next_value(&mut args, &arg)?),
            "--allow-private" => allow_private = true,
            "--allow-any" => allow_any = true,
            "--allow-risk" => {
                let value = next_value(&mut args, &arg)?;
                allow_risk = RiskLevel::parse(&value).ok_or_else(|| {
                    anyhow::anyhow!("--allow-risk expects none/low/medium/high/critical")
                })?;
            }
            "--proxy" => proxies.push(next_value(&mut args, &arg)?),
            "--proxy-file" => {
                let path = next_value(&mut args, &arg)?;
                let text = std::fs::read_to_string(&path)
                    .with_context(|| format!("could not read proxy file {path}"))?;
                for line in text.lines() {
                    let line = line.trim();
                    if !line.is_empty() && !line.starts_with('#') {
                        proxies.push(line.to_string());
                    }
                }
            }
            "--allow-dir" => read_roots.push(PathBuf::from(next_value(&mut args, &arg)?)),
            "--listen-any" => listen_any = true,
            "--net-probe" => net_probe = Some(next_value(&mut args, &arg)?),
            "--component-limit" => {
                let raw = next_value(&mut args, &arg)?;
                let mut parts = raw.split(':');
                let id = parts.next().unwrap_or("").trim();
                let instances = parts.next().unwrap_or("").parse::<usize>().ok();
                let memory_mb = parts.next().unwrap_or("").parse::<u64>().ok();
                match (id.is_empty(), instances, memory_mb) {
                    (false, Some(instances), Some(memory_mb)) => {
                        component_limits.insert(
                            id.to_string(),
                            crate::components::ComponentLimit {
                                instances,
                                memory_mb,
                            },
                        );
                    }
                    _ => return Err(anyhow::anyhow!("invalid --component-limit: {raw}")),
                }
            }
            "--verbose" => verbose = true,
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

    // Command-line tool selectors replace the configured ones; configured
    // excludes still apply so `-t` cannot re-enable a blocked tool by accident.
    let mut tool_entries = if cli_tools.is_empty() {
        settings.tools.clone().unwrap_or_default()
    } else {
        cli_tools
    };
    let excludes = if cli_excludes.is_empty() {
        settings.exclude_tools.clone().unwrap_or_default()
    } else {
        cli_excludes
    };
    for name in excludes {
        tool_entries.push(format!("-{name}"));
    }

    // Goal mode without a definition of done can never be achieved: the
    // analysis is what produces the criteria. Make the dependency explicit
    // instead of letting a `--goal` run silently fail as unreachable.
    if goal_enabled {
        if planner != crate::modes::Planner::Recursive {
            goal_enabled = false;
        } else {
            planner_analyze = true;
        }
    }

    Ok(Invocation::Run(Box::new(Config {
        overrides,
        cwd,
        cwd_explicit,
        verbose,
        prompt,
        mode,
        session,
        session_dir,
        store,
        reflector,
        planner,
        planner_analyze,
        goal_enabled,
        max_revisions,
        tools: ToolSelection::classify(tool_entries),
        no_tools,
        no_builtin_tools,
        components_dir,
        no_components,
        no_mcp,
        memory,
        no_memory,
        system_prompt,
        append_system_prompt,
        no_context_files,
        skill_paths,
        template_paths,
        no_skills,
        no_prompt_templates,
        approve,
        allow_hosts,
        allow_private,
        allow_any,
        allow_risk,
        proxies,
        read_roots,
        listen_any,
        net_probe,
        component_limits,
    })))
}

fn parse_mode(value: &str) -> Result<Mode> {
    match value.trim().to_ascii_lowercase().as_str() {
        "text" => Ok(Mode::Text),
        "json" => Ok(Mode::Json),
        "rpc" => Ok(Mode::Rpc),
        other => bail!("unknown mode: {other}. Use text, json, or rpc."),
    }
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
    }

    #[test]
    fn parses_generic_resource_options() {
        let invocation = parse(vec![
            "--component-limit".to_string(),
            "wt.cve:2:768".to_string(),
            "--net-probe".to_string(),
            "1.1.1.1:80".to_string(),
        ])
        .unwrap();
        let Invocation::Run(config) = invocation else {
            panic!("expected a run invocation");
        };
        let limit = config.component_limits.get("wt.cve").unwrap();
        assert_eq!(limit.instances, 2);
        assert_eq!(limit.memory_mb, 768);
        assert_eq!(config.net_probe.as_deref(), Some("1.1.1.1:80"));
    }

    #[test]
    fn tells_an_off_memory_from_a_memory_off_for_this_run() {
        // Neither flag: off, but `/memory on` can switch it on later.
        let Invocation::Run(config) = parse(vec!["hi".to_string()]).unwrap() else {
            panic!("expected a run invocation");
        };
        assert!(!config.memory);
        assert!(!config.no_memory, "nothing was asked for");

        let Invocation::Run(config) =
            parse(vec!["--memory".to_string(), "hi".to_string()]).unwrap()
        else {
            panic!("expected a run invocation");
        };
        assert!(config.memory);

        let Invocation::Run(config) = parse(vec![
            "--memory".to_string(),
            "--no-memory".to_string(),
            "hi".to_string(),
        ])
        .unwrap() else {
            panic!("expected a run invocation");
        };
        assert!(!config.memory);
        assert!(config.no_memory, "--no-memory wins and is not undoable");
    }

    #[test]
    fn tracks_an_explicit_working_directory() {
        let Invocation::Run(config) =
            parse(vec!["-C".to_string(), ".".to_string(), "hi".to_string()]).unwrap()
        else {
            panic!("expected a run invocation");
        };
        assert!(config.cwd_explicit);
        let Invocation::Run(config) = parse(vec!["hi".to_string()]).unwrap() else {
            panic!("expected a run invocation");
        };
        assert!(!config.cwd_explicit);
    }

    #[test]
    fn rejects_unknown_options() {
        let error = parse(vec!["--nope".to_string()]).unwrap_err();
        assert!(error.to_string().contains("unknown option"));
    }

    #[test]
    fn version_and_help_short_circuit() {
        assert!(matches!(
            parse(vec!["--help".to_string()]),
            Ok(Invocation::Help)
        ));
        assert!(matches!(
            parse(vec!["-V".to_string()]),
            Ok(Invocation::Version)
        ));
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

    fn run_with(args: &[&str], settings: &Settings) -> Config {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        match parse_with_settings(args, settings).unwrap() {
            Invocation::Run(config) => *config,
            other => panic!("expected a run invocation, got {other:?}"),
        }
    }

    #[test]
    fn settings_supply_defaults_for_every_option() {
        let settings = Settings {
            no_mcp: Some(true),
            allow_risk: Some("high".to_string()),
            allow_hosts: Some(vec!["example.com".to_string()]),
            allow_dirs: Some(vec!["D:////db".to_string()]),
            mode: Some("json".to_string()),
            session_dir: Some("D:////sessions".to_string()),
            no_session: Some(true),
            verbose: Some(true),
            system_prompt: Some("be terse".to_string()),
            components: Some("D:////components".to_string()),
            tools: Some(vec!["read".to_string()]),
            ..Settings::default()
        };
        let config = run_with(&[], &settings);
        assert!(config.no_mcp);
        assert_eq!(config.allow_risk, RiskLevel::High);
        assert_eq!(config.allow_hosts, vec!["example.com".to_string()]);
        assert_eq!(config.read_roots, vec![PathBuf::from("D:////db")]);
        assert_eq!(config.mode, Mode::Json);
        assert_eq!(config.session_dir, Some(PathBuf::from("D:////sessions")));
        assert_eq!(config.session, SessionChoice::None);
        assert!(config.verbose);
        assert_eq!(config.system_prompt.as_deref(), Some("be terse"));
        assert_eq!(
            config.components_dir,
            Some(PathBuf::from("D:////components"))
        );
    }

    #[test]
    fn command_line_overrides_scalars_and_appends_lists() {
        let settings = Settings {
            allow_hosts: Some(vec!["a.example".to_string()]),
            allow_risk: Some("low".to_string()),
            ..Settings::default()
        };
        let config = run_with(
            &["--allow-host", "b.example", "--allow-risk", "high"],
            &settings,
        );
        assert_eq!(
            config.allow_hosts,
            vec!["a.example".to_string(), "b.example".to_string()]
        );
        assert_eq!(config.allow_risk, RiskLevel::High);
    }

    #[test]
    fn tool_selectors_replace_the_configured_list() {
        let settings = Settings {
            tools: Some(vec!["read".to_string(), "grep".to_string()]),
            exclude_tools: Some(vec!["bash".to_string()]),
            ..Settings::default()
        };
        let config = run_with(&["-t", "find"], &settings);
        // `-t` replaces the configured set; a configured exclusion still holds.
        assert_eq!(
            config.tools,
            ToolSelection::classify(vec!["find".to_string(), "-bash".to_string()])
        );
    }

    #[test]
    fn invalid_settings_values_are_reported() {
        let settings = Settings {
            allow_risk: Some("extreme".to_string()),
            ..Settings::default()
        };
        let error = parse_with_settings(Vec::<String>::new(), &settings).unwrap_err();
        assert!(error.to_string().contains("allow_risk"));
        let settings = Settings {
            mode: Some("xml".to_string()),
            ..Settings::default()
        };
        let error = parse_with_settings(Vec::<String>::new(), &settings).unwrap_err();
        assert!(error.to_string().contains("unknown mode"));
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
