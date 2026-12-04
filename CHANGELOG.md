# Changelog

All notable changes to wind-pi are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions use
`major.minor.patch` and the binary is versioned from `Cargo.toml`.

## [Unreleased]

### Added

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
- Model catalog generated from pi provider metadata
  (`scripts/gen-models.mjs`) with pricing; `/session` and the footer show an
  estimated cost.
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

- The mouse toggle is `F4` instead of `Ctrl+T`; the current state is always
  shown at the left of the status line (`mouse on  F4` / `mouse off  F4`)
  instead of appearing only while capture was on.
- An unlisted model no longer silently uses a 128k window. With
  `context_tokens` unset, pruning and compaction follow the model catalog;
  unknown models keep pruning and compaction off until a window is configured.
  Set `context_tokens` (settings) or `--context-tokens` to override.

### Fixed

- Keys stopped working while a turn was running: the terminal was put in
  `?1003` (all motion) mode, so every pointer move arrived as an event, and the
  loop redrew the whole frame per event. Keystrokes queued behind hundreds of
  motion events, which looked like PageUp dying while half-parsed sequences
  landed in the input. Mouse reporting now stops at `?1002` (motion only while
  a button is held), and only events that change the screen request a redraw.
- The transcript was re-wrapped from scratch every frame for the scrollbar
  geometry, which made long sessions progressively slower; the line count is
  now cached per width and invalidated when the transcript changes.
- Mouse capture started enabled even though the docs promise the opposite, so
  a fresh session could not drag-select text with the terminal. It now starts
  off and only turns on through `F4`.
- The mouse toggle flipped the capture state twice (once in the key handler,
  once in the event loop) and the two cancelled out, so after the first press
  the wheel could never be turned back on and the terminal and the interface
  disagreed about the current mode.
- The footer showed `mouse_mode` instead of the state that actually drives the
  terminal, so the hint could claim capture was on while it was off.
- Events already queued when capture is switched are now dropped instead of
  being replayed against the new mode.
- `--no-builtin-tools` no longer disables WASM components.
- The config directory is chosen by probing an actual file write, and session
  storage falls back to `<cwd>/.wind-pi/sessions` when the preferred directory
  rejects writes.
- `--exclude-tools` typos no longer pass without a warning.
