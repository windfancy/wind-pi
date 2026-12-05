# Changelog

All notable changes to wind-pi are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions use
`major.minor.patch` and the binary is versioned from `Cargo.toml`.

## [Unreleased]

### Added

- The executable's own directory is the default config home: `config.json`,
  `skills/`, `prompt-templates/`, `components/`, `sessions/`, `models.json` and
  `keybindings.json` all sit beside the binary, so a copied program directory is
  a complete install. Cargo build directories (`target/debug`,
  `target/release`, `target/debug/deps`) are skipped, so `cargo run` and
  `cargo test` never write configuration or sessions into build output where
  `cargo clean` would remove them.
- Every behavioural command-line option can now be saved in `config.json`, so it
  does not have to be repeated: tool selection, component/MCP switches, skills
  and templates, system prompts, scope and permission (`allow_hosts`,
  `allow_dirs`, `allow_risk`, `proxies`, `listen_any`, `net_probe`,
  `component_limits`, `approve`), session dir/output mode, and interface flags.
  Precedence is command line > environment > project settings > global settings
  > built-in default.
- `src/settings/spec.rs` is the single registry of configurable values (48 keys
  in 5 groups). The settings panel and `wind-pi config` read and write through
  it, so a new option is added once and cannot drift between the two.
- `wind-pi config keys [group]` lists every key with its type, current value, and
  default; `wind-pi config show` prints the set values per group.
- `wind-pi config set` accepts every key, including comma-separated lists
  (`allow-host example.com,*.internal`), `id:instances:memory_mb` component
  limits, and `""` to clear a value. The singular spellings used by the flags
  (`allow-host`, `allow-dir`, `proxy`, `skill`, `prompt-template`) are aliases.
- The settings panel is now paginated into Model / Tools / Scope / Session /
  Interface; `Tab`/`Shift-Tab` change page, `Up`/`Down` move the field, and each
  empty field shows what it expects.
- `--tools` accepts `+name` to add and `-name` to remove a tool, plus `*`/`?`
  patterns, so the default set can be extended instead of replaced. Component
  ids and provider-safe names both match.
- `--no-builtin-tools` disables only the built-in tools and keeps WASM
  components; `--no-tools` still disables everything.
- A tool pattern that matches nothing prints a warning instead of failing
  silently (`--exclude-tools` included).
- `/tree` checkouts survive a restart: the session header records the active
  leaf (`leafId`) until the next append makes the last entry the leaf again.
- `scripts/dist.sh` builds and packages a release with docs and SHA256SUMS;
  `--check` verifies an existing artifact.
- CI covers macOS and verifies the packaged artifact.
- `ask_question` tool with a TUI question panel; scripted, JSON, and RPC runs
  get an error result instead of blocking.
- Steering and follow-up queues: Enter steers a running turn, Alt+Enter queues
  a follow-up, Alt+Up takes the newest message back. RPC adds `steer` and
  `follow_up` commands.
- JSON mode emits `message_update` text and thinking deltas.
- Per-tool result summaries: read shows lines read, bash the exit code, edit the
  replacement count, grep/find the match count, ls the entry count.
- Skills (`/skill:<name>`), prompt templates (`/<name>`), theme JSON files, and
  `keybindings.json` with pi-compatible action ids; `/reload` rescans.
- MCP stdio client: configured servers register `mcp__<server>__<tool>`; a
  failing server only warns.
- Project trust: project settings, MCP servers, WASM components, and resources
  load only after `--approve` or `/trust`; decisions live in `trust.json`.
- First-run setup wizard: pick a domestic vendor, a model, an API key, and a
  work dir; it only runs on an interactive terminal and skips fields that are
  already configured.
- `wind-pi config` subcommand (`show` / `path` / `list` / `get` / `set` /
  `setup`) to inspect and change the vendor, model, key, and work dir without
  editing `config.json`. `config set provider` also retargets `base_url` and
  falls back to that vendor's first model.
- `settings.workdir` and `WIND_PI_WORKDIR`: the default working directory when
  `-C/--cwd` is absent; the process directory moves with it so tools and
  project settings agree. The TUI settings panel gained a `Work dir` field.
- Compact-and-retry: a context-overflow response compacts once and retries the
  turn.
- `--context-tokens`, `--skill`, `--prompt-template`, `--no-skills`,
  `--no-prompt-templates`, `--no-themes`, `--theme`, `--no-mcp`,
  `--approve`, and `--no-approve` flags.
- `/model` and `/models [filter]` open a searchable model picker; `/skills` and
  `/mcp` list loaded resources and server state.
- `/tree` opens an interactive session tree: filter, move, and check out an
  entry; `/fork <id>` branches from a specific entry.
- `/tools [on|off names]` lists and toggles tools, `/components` lists WASM
  components with their risk levels, and `/mcp reload` reconnects servers and
  replaces their tools at runtime.
- `/trust` shows trust state, `/trust on|off` grants or revokes it, and
  `/cd <dir>` changes the working directory.
- `/theme` accepts a theme name under `themes/` or a JSON path, not only the
  three built-in names.
- `.github/workflows/release.yml` builds and publishes tagged releases on three
  platforms.

### Changed

- Run output other than configuration now lives in the working directory instead
  of the config directory. Sessions go to `<cwd>/sessions/` as one flat
  directory (`2026-01-01_09-30-15_a1b2c3d4.jsonl` — local date, time, session id);
  the project they belong to is read from the session header, so listings,
  `--continue` and `--session <id>` still keep projects apart. Component output
  (`raw/` payloads, job checkpoints, `audit.jsonl`, `kv/`, `kb.json`) goes to
  `<cwd>/reports/<YYYY-MM-DD>/<component id>/`. The old per-project
  `--<cwd>--` session folders and `<config>/components-data/` are gone, so a run
  leaves nothing in the config directory except configuration and trust records.
  `--session-dir` / `session-dir` still overrides the session location.

- List options that accumulate (`--allow-host`, `--allow-dir`, `--proxy`,
  `--skill`, `--prompt-template`, `--append-system-prompt`) append to the
  configured list; `-t/--tools` and `-xt/--exclude-tools` replace it, while a
  configured `exclude_tools` keeps applying so `-t` cannot re-enable a blocked
  tool by accident.
- Settings are loaded before argument parsing (project settings only when the
  directory is trusted), and the result is handed to the run instead of being
  reloaded after the work dir changes.
- Saving the settings panel no longer resets options the panel does not show:
  it rewrites only the visible fields on top of the loaded settings.
- The default model scope is mainland-China vendors. `src/providers.rs` now
  holds 11 hand-maintained presets (DeepSeek, Alibaba DashScope, Zhipu, Moonshot,
  Volcengine Ark, Tencent Hunyuan, Baidu Qianfan, iFlytek Spark, SiliconFlow,
  MiniMax, StepFun); all of them speak the OpenAI-compatible API, so one
  provider implementation covers them. Defaults became `deepseek` /
  `deepseek-chat` / `https://api.deepseek.com/v1`.
- The generated foreign model catalog (`src/models_data.rs` +
  `scripts/gen-models.mjs`) is gone; `--list-models` lists the domestic presets,
  and `ModelInfo` lookups match a slash-containing id before stripping a
  `provider/` prefix.
- Session files are named `<YYYYMMDD>-<HHMMSS>-<id>.jsonl` in local time instead
  of `<unix_ms>_<id>.jsonl`; the header timestamp stays UTC for pi compatibility.
- `models.json` is resolved from the config directory like every other file,
  instead of a separate `~/.wind-pi` rule that ignored the new layout.
- An unlisted model no longer silently uses a 128k window. With
  `context_tokens` unset, pruning and compaction follow the model catalog;
  unknown models keep pruning and compaction off until a window is configured.
  Set `context_tokens` (settings) or `--context-tokens` to override.

### Removed

- Mouse capture and everything that existed only for it: the `F4` toggle and the
  `app.mouse.toggle` action, the wheel scroll handler, the
  `?1000/?1002/?1006` escape sequences, the status-line `mouse on/off` label,
  and the queued-event drain after a switch. The program no longer receives
  mouse events at all, so the terminal keeps its native drag-select and copy;
  scrolling uses `PageUp`/`PageDown` (10 lines), `Ctrl+Up`/`Ctrl+Down`
  (3 lines) and `Ctrl+Home`/`Ctrl+End`.

### Fixed

- The transcript was re-wrapped from scratch every frame for the scrollbar
  geometry, which made long sessions progressively slower; the line count is
  now cached per width and invalidated when the transcript changes.
- `--no-builtin-tools` no longer disables WASM components.
- The config directory is chosen by probing an actual file write, and session
  storage falls back to `<cwd>/.wind-pi/sessions` when the preferred directory
  rejects writes.
- `--exclude-tools` typos no longer pass without a warning.
