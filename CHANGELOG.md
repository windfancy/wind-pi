# Changelog

All notable changes to wind-pi are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions use
`major.minor.patch` and the binary is versioned from `Cargo.toml`.

## [Unreleased]

### Added

- Configured models (`model_profiles`, `model_profile`), the thing that was
  missing between "a preset vendor" and "a working request". A profile bundles
  a model name with its provider, endpoint, API key and context window, so
  switching models is one selection instead of editing five fields and losing
  the previous vendor's key. `/models` is now two levels: the configured entries
  (Enter applies the whole bundle, `*` marks the active one), then
  `+ 从预设新建…` which builds an entry from the built-in catalog and drops the
  panel on the API Key row, and `+ 自定义新建…` which saves whatever is on the
  panel under a new name — that is how a local endpoint (vLLM/Ollama) stops
  needing a manual edit of `config.json` before every run. The panel gained a
  `Profile` row: an existing name applies that entry, a new name creates one,
  empty means the unnamed custom slot. `Ctrl+P` cycles entries (the catalog
  remains the fallback while nothing is configured), `-m/--model` accepts an
  entry name, and `wind-pi config profiles` lists them.

- Profiles carry their own API key, so two vendors no longer overwrite each
  other: switching away and back keeps the key. Selecting an entry without a
  key clears the flat `api_key` instead of sending the previous vendor's key to
  a new host. Context windows are per entry too (`context_tokens`), falling back
  to the model catalog; entering one is what makes compaction and pruning work
  for a model the catalog does not know.

- Cross-session memory, off by default (`--memory`, `memory.enabled`):
  `/remember <text>` stores a fact, `/memory` lists, accepts, rejects and
  forgets, and the entries are injected as a `<memory>` section of the system
  prompt. Project facts live in `<cwd>/.wind-pi/memory/memory.jsonl`, global ones
  next to the settings file, both plain JSONL with an id and the session they
  came from. `/compact` and `/new` ask the model for candidates in the
  background; candidates sit in `pending.jsonl` and are never injected until
  someone accepts them, because a wrong memory is worse than a missing one.

- The contract's three declared-but-unused hooks now do something:
  `core.risk-for` is called before every approval decision (the call's tier is
  the higher of the static one and the component's answer), `concurrency-safe`
  decides whether a tool may share a batch, and `core.prompt-sections` becomes
  a `<component_instructions>` block in the system prompt. All three had been
  declared in `wit/wt/` since the contract was written and never read by the
  host; no component could rely on them.
- Component instructions are rendered once at load (ordered by the component's
  own `order`, empty bodies dropped), deduplicated across the tools of one
  component, and skipped for tools the user disabled with `/tools`. They are
  rebuilt wherever the prompt is: startup, `/cd`, `/reload`, resume and import.
  A component whose `prompt-sections` traps loses its instructions, not the
  component.

- Tool approvals can now be remembered for the session instead of answered one
  call at a time: the panel offers `o` (allow this tool for the rest of the
  session) and `a` (raise the session's risk limit to this call's level, which
  asks a second time before it takes effect). Grants live in `tools::Grants`,
  are injected through `AgentConfig`/`ToolContext`, and never reach
  `config.json`; `/new`, resuming another session, and exiting drop them
  (`/clear` only clears the screen, `/clone` and `/fork` only fork the session
  file). `/tools` shows the current grants.
- A blocked call now reports what it needed, not just that it failed: the tool
  result carries `details.needs_approval` and `details.needed_risk`, and the
  message tells the model to state the authorization it needs instead of
  retrying with other arguments. Non-interactive runs say that no approval
  panel exists rather than implying a denial.
- `RiskLevel::rank()` gives the none→critical scale one ordering, so a session
  ceiling arriving as text can be compared with a component's declared level.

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

- Picking a model from a preset used to write `model` and nothing else, so
  choosing `qwen-plus` while the endpoint still pointed at DeepSeek failed on
  the first request, and there was no way to give the new vendor a key from the
  picker at all. The model, its endpoint, its key and its context window now
  travel together (see the profiles entry above).

- An old flat config (a key and an endpoint, no profiles) migrates into one
  `default` profile when it is loaded, and `config set` on a model-binding key
  writes the change back into the selected profile — otherwise the next start
  would re-apply the entry and silently undo it.

- Resuming a session no longer stacks the injected prompt sections: a session
  file carries the system prompt it was created with (sections included), and
  appending them again after the resume left the model with two `<skills>` and
  two `<memory>` blocks holding different facts. `prompt::append_sections` now
  skips a section whose opening tag is already present.

- A batch of tool calls ran all of its members at once, including the ones
  whose component had declared `concurrency-safe: false`; a plugin with shared
  state (a session, a job directory) could see two calls interleaved. Calls are
  now split into an overlapping group and a serialized one, and the result list
  keeps the model's call order either way.

- A turn that issued several high-risk tool calls at once lost the earlier
  approvals: the TUI kept one pending request, so the second overwrote the
  first, its responder was dropped, and the tool treated that as a denial the
  user never gave. Requests now queue, the panel says how many are waiting, and
  each answer affects only its own call. Ending or aborting the turn denies
  whatever is still queued.
- Aborting a run (`Esc`) cancelled the turn but not a tool waiting for its
  approval, so the tool kept the run alive until the front end happened to
  answer. The run's cancellation token now reaches the wait, and an approval
  request answered before the abort still counts.
- `docs/extensions.md` listed `pwd.*` as high risk; the components declare it
  `low`. The page now names the five tools that really are `high`
  (`scan.sqlmap*`, `tmpl.scan`, `tmpl.workflow`) and says that `medium` never
  prompts.
- Five unit tests wrote into the process temp directory, which the repository
  helper's own comment forbids: antivirus software blocks an unsigned test
  binary from creating directories under `%TEMP%`, so `cargo test` failed on
  such machines for reasons unrelated to the code. They now use
  `test_support::temp_dir` (the wordlist one keeps its "outside" file next to
  the checkout, where the allowed-roots check can see it is outside).

- Mouse reporting is now turned off actively instead of only not being turned
  on. The reporting state lives in the terminal and the input mode lives in the
  Windows console, and both survive the process, so a run killed after an older
  build enabled mouse reporting came back flooded with pointer events. Startup
  and exit now write `?1000l`/`?1002l`/`?1003l`/`?1006l`/`?1015l`, Windows
  clears `ENABLE_MOUSE_INPUT` and `ENABLE_QUICK_EDIT_MODE` for the duration of
  the run (restored on exit; quick-edit is what made one click swallow every
  keystroke until `Esc`), and mouse/focus/release events no longer force a
  redraw - one repaint per pointer event is what made the client look frozen
  and drop typed characters.
- Compaction ran far too late: the threshold was `window - reserve_tokens`,
  which for the 1M-token windows the presets ship with only trips at 98%, while
  the footer gauge already turned red at 80%. It now fires at
  `min(80% of the window, window - reserve_tokens)`, matching the gauge, and a
  reserve larger than the window no longer saturates the threshold to 0 (which
  compacted on every message of a small window).
- Token estimation counted every character as a quarter token, so a Chinese
  transcript looked four times smaller than the provider reported: the footer
  could show 84% while the estimate sat near 20% and compaction never fired.
  ASCII stays at ~4 characters per token; non-ASCII now counts as ~1 token per
  character.
- Pruning (dropping the oldest whole turns so a request still fits) now starts at
  90% instead of 80%, leaving the 80% point to compaction. Old turns are
  summarized rather than dropped silently.
- The input box scrolled by character count while rendering by display column, so
  a line of CJK text (2 columns per character) was clipped without scrolling and
  the newest characters were invisible. It now scrolls by display columns and
  never splits a wide character.

- The transcript was re-wrapped from scratch every frame for the scrollbar
  geometry, which made long sessions progressively slower; the line count is
  now cached per width and invalidated when the transcript changes.
- `--no-builtin-tools` no longer disables WASM components.
- The config directory is chosen by probing an actual file write, and session
  storage falls back to `<cwd>/.wind-pi/sessions` when the preferred directory
  rejects writes.
- `--exclude-tools` typos no longer pass without a warning.
