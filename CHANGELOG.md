# Changelog

All notable changes to wind-pi are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions use
`major.minor.patch` and the binary is versioned from `Cargo.toml`.

## [Unreleased]

### Added

- Layered memory has an interface and a command line. The settings panel gained
  a sixth page, `Memory`, with eleven keys (`memory-enabled`, `memory-auto-write`,
  `memory-inject-daily`, `memory-eval-mode`, `memory-eval-every-turns`,
  `memory-inject-tokens`, `memory-long-term-tokens`, `memory-inject-chars`,
  `memory-session-tokens`, `memory-daily-tokens`, `memory-days-to-inject`), all
  reachable through `wind-pi config get/set memory-*` as well, so nothing about
  the four layers needs a hand-edited `config.json`. `memory-inject-chars` is the
  legacy character budget made settable: writing it clears the two token keys
  that outrank it, so the row cannot accept a number that changes nothing.
- `/memory long|session|day [date]|stats|recall <text>|note <text>|eval-now`
  read and edit each layer: L1 renders the summary the next prompt injects, L2
  renders one day (today by default), `stats` prints sizes against budgets,
  `recall` searches all three, `note` appends a hand-written highlight, and
  `eval-now` runs the evaluator once even when the mode or the turn interval
  would have skipped it. `/session summary [edit]` is the same L1 entry point
  under the session panel; `edit` goes through `$VISUAL`/`$EDITOR`, and a
  malformed L1 JSON edit is refused instead of silently dropping the summary
  on the next load.
- `wind-pi memory day [YYYY-MM-DD]|stats|recall <text>` do the same without the
  interface, using the same `store` functions and the same day key
  (`store::today()`), so the two cannot disagree about which day a summary
  belongs to. The L1 verbs (`memory sessions`, `memory session <id>`) are not
  here: they were a second door to what `/session list` and `/session summary`
  already answer, and the store is reached by session id from the panel.

- A failed evaluation is now visible and self-healing. The cursor already did
  not advance on failure, so the next boundary retried the same messages — but
  nothing showed that a task's memory was never written, which looked exactly
  like a task with nothing worth remembering. Failures are recorded in
  `state.json`'s `retry_queue` (one line per session, at most five, dropped after
  24 hours), printed as `retry N task(s) failed` by `/memory stats` and
  `wind-pi memory stats`, and cleared as soon as that session writes successfully.
- `/memory accept` records the accepted ids in today's L2 `## Promoted` section,
  so the day file answers "when was this long-term fact accepted" — a date the
  candidate's own source string never carried.
- The L1 summary injected into the prompt now includes `key_turns`; keywords stay
  out of the prompt (they are an index, and the layer budget is the scarcest
  thing here) but are shown by `/memory session` and matched by recall.

- `tests/memory_layers.rs` holds the four layers to an acceptance matrix
  (A1-A10): one evaluation in, three files out, and the prompt carrying them.
  It runs the real path — parse the reply, apply it, read it back from disk,
  inject it — against a throwaway project, with no provider call. It covers the
  candidate gates (L3 waits for review), L1/L2 merge and dedupe, section order
  in the prompt, `--no-memory` writing nothing, credentials filtered out of
  every layer with the refusal kept in `skips.jsonl`, idempotent re-application,
  a cursor that only advances when every write succeeded, and two operating
  system processes writing one store. The cross-process case is adversarial on
  purpose: the child reads the store, waits for the parent to write, then writes
  from its now-stale snapshot, so a replace-instead-of-merge write loses the
  parent's fact. `docs/memory.md` maps each item to its test.

- `/session` is now the session panel: `list`, `resume`, `<id>`, `continue`,
  `new`, `rename <name>`, `clone`, `export [path]`, `import <path>`, `share`,
  and `instances`. Only a known word is a subcommand: anything else, spaces
  included, is an id or a session file, so
  `/session C:\Users\me\my sessions\a.jsonl` still resolves. Typing `/session `
  completes all ten forms, which is what makes the panel discoverable, and
  `/help` now groups sessions and branches instead of listing them flat. A bare
  subcommand that needs an argument (`/session import`, `/session rename`)
  explains itself; `/session rename` with no argument prints the name.

### Changed

- There is one extractor now. `/compact`, `/session new` and the end of a
  one-shot run all call the layered evaluator instead of the old
  `memory::extract`, which asked the same question in a second provider call and
  staged a second, overlapping batch of candidates into the same review queue.
  A compaction runs the evaluator on the *compacted* transcript, on the
  `CompactionDone` event, so the turns that were just dropped still get
  summarised. The evaluator's prompt is windowed like the old extractor's was
  (head and tail inside `context_budget / 8`) — that budget was computed and
  then discarded, so a long session could fail the call outright.

- `memory-auto-write` now governs what its name says: whether a finished task
  writes L1/L2. It used to gate the *injection* of the L2 section instead, so
  turning it off kept writing day summaries while silently dropping them from
  the prompt — the opposite of the label. Injection has its own key now,
  `memory-inject-daily` (a kill switch; L2 is recall-only), and `eval::apply`
  takes a `write_layers` flag the callers fill from the setting.

- `memory-long-term-tokens` was a dead key: only its own get/set read it, while
  the L3 budget came from `memory-inject-tokens`. Both names now address one
  number (`long_term_tokens`, with `inject_tokens` kept as the older spelling);
  either key writes both fields, either key reads the same value back, and
  `budget_tokens()` prefers the canonical one. `inject-chars` still converts at
  4 characters per token when neither is set.

- `eval_mode = turn` now fires inside a run. The only trigger used to be the end
  of the task, with `is_end` hardcoded to true, which made `turn` behave exactly
  like `task` and left `eval-every-turns` with nothing to space out. Each
  assistant message that still carries tool calls is a turn boundary, so a long
  run is summarised while it happens instead of only at the end. Evaluations are
  single-flight: a second one cannot start while the first is reading the store,
  and the claim is released even when an evaluation returns early.

- `/memory recall <text>` does more than search: it also asks for the L1/L2
  sections in the next request. Daily memory is no longer injected on ordinary
  turns — a day summary is cheap per line but not free per request — so recall
  is the door, `memory-inject-daily` is the veto, and the door closes again once
  the prompt is rebuilt. The one-shot mode has no recall command, so it writes
  L2 without ever injecting it; `docs/memory.md` says so.

- The session verbs have one entry point: `/new`, `/name`, `/clone`, `/export`,
  `/import`, `/share` and `/instances` are gone, leaving `/session new`,
  `/session rename`, `/session clone`, `/session export`, `/session import`,
  `/session share` and `/session instances`. `/resume` stays — it is what the
  picker is known by, and it runs the same action as `/session resume`.
  `keybindings.json` ids are unchanged (`cmd.new` still binds, it now submits
  `/session new`), so an existing keybindings file keeps working. A retired
  command typed anyway points at its panel form instead of being sent to the
  model as a prompt, which is what an unrecognised `/word <args>` used to do.

- `/session <id>`: switch to a named session without going through the picker.
  The id is resolved by the store's `find`, so an id prefix works and the eight
  characters `/session list` prints are enough; the target's transcript, name,
  and system prompt are restored, and the session being left is released and
  the new one announced so another instance sees the handover. Switching to the
  session already in use says so instead of silently doing nothing. `/session`
  with no argument and `/session list` now mention the new form, and the list
  gained an id column.

- `/memory on|off`: the cross-session store can be switched during a session
  instead of only at startup. Off stops injection and writes at once (the
  prompt is rebuilt), keeps the loaded entries so `/memory` still lists them,
  and stages no candidates. A run with `--no-memory` stays blocked, and `/cd`
  and `/reload` keep the switch as it was. `Config` gains `no_memory` so
  "off, but switchable" and "off for this run" are no longer the same state.

- `/memory find <text>` and `/memory edit <id> <text>`: search the store, and
  reword a fact without losing its id and its session trace. `/memory` also
  shows how long ago each fact was last injected (`unused Nd`), so a stale one
  can be found instead of remembered by luck.

- `wind-pi memory list|pending|find|accept|reject|forget|paths`: the whole store
  from the command line, for scripts, CI, and the one-shot mode. It shares the
  `Memory` type with the TUI, so the two cannot disagree about what a candidate
  is.

- The one-shot mode (`wind-pi "..."`) now stages memory candidates when the run
  ends. It had no slash command, so it could read memory but never contribute.

- Memory budgets are measured in **tokens** (`wind_pi_base::tokens`, also used
  for the shared section budget). A CJK character is about one token, so the old
  character budget let a Chinese store take four times the context it promised.
  `memory.inject_tokens` is the new key; `inject_chars` is converted at four
  characters per token and kept for old files.

- The `<memory>` section is now sent newest first, and its section budget is
  reserved: the skill list (recallable) gives up its room before the memory
  facts do, while placement still follows priority.

- Memory writes take a cross-process lease and merge what another instance added
  before rewriting, so two wind-pi instances in one checkout no longer lose each
  other's facts. Deletions are recorded so a merge cannot resurrect them.

- The review queue is bounded: 32 candidates at most (oldest dropped) and any
  candidate older than 14 days is dropped when the store loads. A queue nobody
  reads otherwise grows forever.

- Extraction windows a long transcript to half the context budget, keeping the
  opening and the end. Handing a whole long session to the extractor used to
  overflow the request and fail with a provider error.

### Fixed

- `eval_mode = turn` never fired inside a run. `should_evaluate` compared
  `turn > last_turn && turn % every == 0` with `turn = last_turn + 1`, and the
  cursor only advanced after a successful write, so `turn` was stuck at 1 and
  the interval could never be reached — the mode silently degraded to `task`.
  The count is now the session's user-turn count, read from the transcript, and
  `turn` evaluates only at a task boundary whose turn count is a multiple of the
  interval. Messages a skipped window carried are not lost: the next evaluation
  reads them.
- Two evaluations in one session sent the whole transcript again. The cursor was
  written (`last_message_index`, `last_session_id`) but never read, so each task
  boundary re-sent every message and paid for it. Evaluation now reads
  `messages[last_message_index..]`, resets when the session changes or when
  compaction shrank the transcript below the old index, and skips the call
  entirely when there is nothing new.
- The turn number in `state.json` kept counting across sessions, because the
  cursor is per project. A cursor left by another session now restarts the
  count instead of continuing it.
- `memory-days-to-inject = 0` still injected one day (`.max(1)`), so the setting
  could not turn L2 off short of `memory-inject-daily`. Zero now means zero,
  and the value is capped at 365 so a typo cannot walk every file ever written.
- `SessionMemory.key_turns` and `keywords` were written by the evaluator and
  merged into the file, but `render_session_summary` never printed them: they
  reached neither the prompt nor `/memory session`, and recall could not find
  them. Key turns are now injected; both are searchable.
- `DailyMemory.promoted` had no producer: the store read and wrote the
  `## Promoted` section but nothing ever appended to it.
- Recall on L1/L2 was one `contains` on the raw string, so
  `/memory recall lease 合并` found nothing unless those words appeared in that
  order. Search now requires every whitespace-separated word, case folded, and
  reads L1's keywords and key-turn notes too.
- The prompt box flickered and looked like it was eating keystrokes while a
  turn ran, and the frame after the turn ended was often missing until the next
  key press. Both came from one line: the 100 ms tick set `redraw = app.running`,
  so the whole frame — every transcript line re-laid out, plus a cursor move and
  a fresh `show_cursor` from ratatui — was rebuilt ten times a second for the
  entire turn, and then not at all once `running` went false, even though
  `mark_dirty` had asked for the last frame. Repaints are now requested by the
  change (`App::take_paint`) and coalesced by the tick, so streaming costs at
  most ten frames a second instead of one per delta, an idle turn (waiting for
  the first token, or on a slow tool) costs none, and the end of a turn is
  always painted. The tick is now only a state check: it still repairs the
  Windows console input mode and still moves the elapsed readout on, and the
  readout is whole seconds because a tenth-of-a-second label is what forced the
  ten repaints a second.
- While a panel owned the keyboard (settings, resume, model picker, tree, an
  approval, a question), the prompt box still looked live and took no input, so
  the interface read as broken. The box is now titled ` prompt (panel open) `
  and dimmed whenever `handle_key` would route every keystroke elsewhere.
- A turn's token and speed readouts in the footer could wait for the next event
  that happened to repaint, because `AssistantMessage` only marked the screen
  dirty when the message carried no tool calls.
- The prompt looked dead after scrolling up during a run: PageUp stopped the
  transcript from following, Enter only queues while a turn is in flight, and
  the queue notice landed off screen — so the box emptied and nothing moved,
  with quitting as the only way out. Enter while scrolled now follows again, and
  the status line says `scrolled (Ctrl+End follows)` whenever it is.
- A run whose task died without sending `PromptDone` left `running` true forever,
  which has the same symptom (Enter only queues). A guard now always reports the
  end of the turn.
- Memory: every writer used the same `memory.jsonl.tmp`, so two instances could
  delete each other's file between the write and the rename. The temp name now
  carries the pid and a sequence, matching `session/jsonl.rs`.
- Memory: a budget smaller than the `<memory>` header injected the header alone.
  Such a section is now dropped whole.
- Memory: candidate ids were unique only within one extraction, so a second
  batch could reuse an id and `accept <id>` could never reach the newer one.
- Memory: `source` never gained the `#<id>` suffix the docs promised, and
  accepting a candidate renamed its id. A fact is now traceable to the
  candidate it came from, and keeps the id a human saw in `/memory pending`.
- Memory: project facts landed in `<cwd>/.wind-pi/`, which every sane
  `.gitignore` excludes wholesale, so "the memory travels with the checkout"
  did not hold. The first project write now leaves a `.wind-pi/.gitignore`
  that keeps the cache out and `memory/` in.

### Removed

- `memory::extract` and the `memory-extract` setting. The layered evaluator
  covers every trigger with one call (and adds redaction, L1/L2 and the skip
  log), so the second extractor was only a way to pay twice for the same
  transcript. Old `config.json` files that still carry `"extract": ...` load
  fine — the field is ignored — but `wind-pi config set memory-extract` now
  reports an unknown key. `max-candidates` stays an internal constant.
- `UiEvent::MemoryExtracted` and its render-channel twin: nothing produces the
  event once the extractor is gone, and the evaluator reports staged candidates
  with a notice instead.
- Every top-level entry that duplicated a `/session` subcommand, in one pass.
  `/resume` was the last slash-command alias (`/session resume` is the picker;
  `cmd.resume` in `keybindings.json` now submits that form, so an existing
  keybindings file keeps working), and `-c/--continue`, `--resume`,
  `--session <id|path>`, `--fork <id|path>`, `--name <name>` are gone from the
  command line: each one named a verb `/session` already owns, and a flag that
  can only start a fresh session was the wrong place to pick one. Passing a
  removed flag is an error that points at `/session`, not `unknown option`.
  `wind-pi sessions import` is gone with them (a bulk JSONL→SQLite migration
  whose per-session counterpart is `/session import <path>`); the fresh-database
  notice now suggests `--store jsonl` instead of a command that no longer exists.
  `wind-pi memory sessions|session <id>` goes too, for the same reason.
  Cost, stated plainly: a non-interactive run always starts a new session, and
  requester-side takeover (opening a session another instance holds) is no longer
  reachable — it only ever ran from `--session`/`--resume` at startup, and the
  TUI's switch path never asked.

## [0.3.0] - 2026-12-11

### Added

- Goal mode (`/goal`, `--goal`): the agent runs until the objective is met
  rather than until the plan runs out. A structured analysis produces the
  definition of done as criteria, each bound to an objective acceptance
  (a command's exit code or an artifact); a `PlanDriver` advances plan nodes
  at turn boundaries, `GoalLoop` runs those checks and writes the evidence
  onto each criterion, and an unmet objective triggers a replan with feedback
  (bounded by `max_revisions`). Judgement uses only objective evidence, so a
  model's claim of completion never counts; prose-only criteria fail honestly
  as unreachable instead of looping. Report-only criteria (Deferred/Manual)
  are never self-certified. The `/goal` command toggles the mode and turns on
  the recursive planner and the analysis pass it depends on.

- `--planner-analyze`: an analysis pass before decomposition that states the
  objective, constraints, risks and the definition of done.

- Cross-process file leases for `edit` and `write`: a lock file next to the
  target (`.<name>.wind-pi.lock`) names its owner, a dead pid is taken over
  immediately, and an unparsable lock expires after 75s. The wait is bounded
  at 5s and the failure is a tool error, so two wind-pi instances can no longer
  interleave a read-modify-write and lose the other's change.

- Takeover requests between instances. Opening a session another instance has
  announced sends `takeover_request` and waits 2s; an accept continues, a
  refusal or a timeout forks, matching the automatic fork a diverged write
  already does. The TUI answers requests every 5s, and releases the old
  announcement and announces the next session when `/new`, `/resume`,
  `/import`, `/clone` or `/fork` switches it. Schema v3 adds `events.payload`
  and migrates on open.

- Skills that match the first task are recalled in full (up to three) into the
  `<skills>` section; the rest stay one line each. Keywords are ASCII words of
  three characters or more, minus stop words, plus CJK two-character windows.
  No match or no task falls back to the name list.

- `cmd.<name>` keybindings: any argument-free slash command (`cmd.plan`,
  `cmd.instances`, `cmd.compact`, ...) binds like a built-in action, in the
  same `keybindings.json` table.

- The `tool` face is now the call site: `tools/port.rs` wraps every built-in
  `Tool` as a `ToolPort`, and the registry lists, gates and calls through the
  port (async call and call-risk, structured details and images preserved), so
  a built-in, a WASM component and an MCP tool answer the same way.

- The `renderer` face is live: `src/renderers.rs` holds a renderer registry
  with the built-in markdown and plain renderers. Rendering is data (rows of
  spans with semantic colors), and the TUI only maps those tokens to its theme,
  so replacing the markdown renderer does not touch interface code.

- `src/channel.rs`: the one-shot CLI channels (text, json, rpc) implement the
  `channel` port. `LineChannel` decides the framing in one place — text writes
  deltas without a newline, json/rpc write one line per event — and the output
  is byte-for-byte what it was.

- `tui/channel.rs`: the TUI side of the same face. Render events encode to one
  `RenderEvent` each and decode back to interface events; `ChannelListener` now
  sends its text, tool and usage events through `TuiChannel`. Approval and
  question requests are host interactions and keep their own path.

- `ai/pull.rs`: the pull-based provider face over the push-based `Provider`
  trait. The loop now opens every stream through the port; the adapter borrows
  the provider, so no runtime, thread or `'static` bound is needed, and every
  event keeps its shape (tool-call deltas, stop reason, usage) in the chunk
  text. Context-overflow retry still works through the same path.

- `RiskPolicy` as a replacement gate policy (`Gate::with_policy`), with
  `CeilingPolicy` as the built-in: `--allow-risk` raised by session grants.

- Contract snapshots: `wit/plugin/` defines the 12 plugin faces, `src/ports/`
  holds the matching traits, and `tests/contract_snapshot.rs` fails when the
  interface set, the method set, or `API_VERSION` drifts.

- Benchmarks for startup latency, append p99 and listing ten thousand
  sessions (`tests/bench.rs`; `cargo test --release --test bench -- --ignored`).

- The three built-in context sources (tool rules, skills, memory) implement
  the `ContextPort` face and are collected in `src/context.rs`; the six
  repeated call sites in `cli.rs` and the TUI are one call.

- `assembly::assemble` is now the single construction point: backend, session,
  tools, provider, resources, memory and the initial system prompt are built in
  one ordered function, and the modes only receive `Assembled`.

- `crates/base` now owns the built-in tools, the input expansion, the file
  lease and the config-directory resolution; the root re-exports `tools`,
  `input`, `lock` and `paths`, and the layer guards scan the base crate.

- Plugins rebuilt against the current contract: risk descriptions now match their
  `risk` field (`cve.scan`, `scan.web-banner`/`outdated`/`robots`/`headers`,
  `tmpl.kb`), and the risk-gate tests use `scan.web-methods` (medium) so they
  still exercise the approval path.

- Hot replacement and load-failure fallback are tested with real components
  (a newer instance replaces the old one, draining it falls back; a component
  missing the face fails to load).

- All 12 faces have WASM adapters and example components: `all-faces` covers
  `tool`/`store`/`context`/`compactor`/`planner`/`reflector`/`budget`/`channel`/
  `renderer`/`command`/`hook`, and `provider` lists models. Pulling a provider
  hot replace and load-failure fallback are tested. Pulling a
  `provider-start` resource stream is not implemented in the adapter; a
  `provider-respond` batch method covers hosts that do not keep a stream.

- The WASM carrier runs the `tool` and `context` worlds end to end:
  `wit/plugin/worlds.wit` defines one world per face, `host/src/plugin_wasm.rs`
  generates the bindings (all 12 compile), links WASI, and wraps a component as
  a kernel `Extension`. `examples/wt-plugin-tool` and
  `examples/wt-plugin-context` in windtoolkit-wit are the example components;
  the other 10 faces still need adapters and examples.

- The 12-face loader is in place (`host/src/plugin.rs`): face validation, a
  numeric contract check against `API_VERSION`, one probe per face with a
  per-face fallback (`Registry::fail_face`) and drain before replacement.

- `crates/ui` holds the whole UI layer now: the one-shot channels, the renderer
  registry, the keybindings and the TUI. `crates/host` holds the WASM and MCP
  carriers plus the component loader. The root crate only keeps the binary, CLI
  parsing, setup and the run assembler.

- `crates/feat` starts the feature layer: the budget policy, the turn reflector,
  the planner and the system-prompt section arbiter moved out of the root crate
  (which re-exports them), so the policies sit below the agent loop.

- `crates/base` is the base layer now: message/event types, the risk level, the
  plan domain, the provider trait and request, compaction, and the whole session
  side (entry shapes, `SessionStore` port, JSONL and SQLite backends, the
  manager). The root crate re-exports every path, so call sites are unchanged.

- The kernel crate gained `Gate` (policy + approval channel, built-in `Ceiling`),
  `Assembly` (manifest + loader, core defaults, failed components reported as
  warnings) and a `turn` loop (pull the stream, run each call through the gate,
  collect replies). S1 is complete: no IO in the kernel, a fake provider and
  tool drive the empty loop, and the root crate still uses its own gate,
  assembly and loop untouched.

- `crates/kern`: the 12 port traits moved out of the root crate, joined by
  `Slot`, `Registry` and `Bus` (priority resolution, failed/obsolescent
  fallback, one-owner removal, an observation bus). The root crate re-exports
  the ports, and two architecture guards keep the kernel free of IO crates and
  business modules.

### Changed

- `--max-turns` no longer fails the run at the limit. It injects a wind-down
  note and gives the model one final turn without tools, so the answer is
  summarised instead of cut off; a tool call in that turn is refused with an
  error result instead of running.

- System-prompt sections (tools, skills, memory) now share one character
  budget (an eighth of the context window): sections are kept by priority and
  dropped whole when they do not fit, and a later section with the same tag
  replaces an earlier one.


## [0.2.0] - 2026-12-07

### Added

- `--planner recursive` turns the objective into a plan before the loop runs
  (default `static`: the model plans implicitly by choosing its next tool call).
  One request produces JSON, and the reply is validated rather than trusted:
  unique ids, known dependencies, no cycles, non-empty titles. A planner failure
  falls back to `static` with a warning instead of failing the run. The plan is
  stored as entries and injected as an outline, so `--resume` reuses it instead
  of paying for another request. The nodes are tracked by hand for now — the
  plan is a reviewable guide, not a state machine driving the loop.

- `--watch-components` reloads components when their directory changes (TUI
  only, off by default). A `notify` watcher reports that the directory moved;
  400ms of quiet folds one editor save into one rescan, and the rescan rebuilds
  only the component tools — built-ins and MCP servers are untouched, and the
  compile cache makes it milliseconds. Tools are diffed by name and every name
  in the new scan is reinstalled, because an upgrade keeps its name. A call
  already running holds its own `Arc<dyn Tool>`, so nothing is torn down
  mid-call; the new list is used from the next request.

- `/instances` lists the processes that wrote through the session database in
  the last five minutes, with their session counts and last write. Every append
  also records one row in `events` and sets `sessions.owner_token`, so the list
  comes from the same transaction as the write rather than a heartbeat file
  that can disagree with it. A database written before this gains the column
  and the table on open. The JSONL backend has no shared state to read and the
  command says so.

- Plans are persisted as session entries (`plan_created`, `plan_node_changed`,
  `plan_replaced`), and `SESSION_VERSION` moved 3 → 4. Replaying the entries
  rebuilds the plan, so `--resume` recovers "node 3 is waiting for approval"
  instead of guessing from the transcript, `fork` carries the plan with the
  entries, and a crash demotes a `running` node back to `ready`. The blocked
  payload keeps the tool, risk, arguments and question, so the approval panel
  can be rebuilt after a restart. `src/agent/plan.rs` is the domain: seven node
  states, dependency settling, retry-then-skip, and a session status derived
  from the nodes (never stored). `/plan` shows the current plan.

- `--store sqlite` (and the `store` setting) keeps sessions in one SQLite
  database instead of a JSONL file per session, and is now the default.
  `--store jsonl` keeps the old layout for greppable, self-contained files and
  for network directories, where WAL is unreliable. The tree, exports and the
  TUI are the same for both, because both implement `SessionStore`. SQLite is
  what makes several instances on one project safe: `sessions.version`
  compares and swaps the active leaf, so a stale writer gets `Diverged` with
  the other leaf instead of silently overwriting it. WAL lets readers and one
  writer coexist; every write is a short `BEGIN IMMEDIATE` transaction with a
  5s `busy_timeout`, so no path waits forever. The stored header and entry
  JSON are kept verbatim, so `export` reproduces the file backend byte for
  byte.

- `wind-pi sessions import [--from <dir>] [--into <db>] [--dry-run]` copies an
  existing JSONL session directory into the database. An id already present is
  skipped, so the import is idempotent and a partial run can be repeated. A
  directory that still holds JSONL sessions gets a warning on the first start
  with an empty database, rather than silently looking like it lost them.

- `Ctrl+G` (`app.editor.external`) hands the prompt to `$VISUAL`, then
  `$EDITOR`, then `vi` (`notepad` on Windows) and puts the result back in the
  input box — it never submits, so Enter stays the only way a prompt leaves the
  interface. The command may carry arguments (`code --wait`). A long prompt is
  the one thing a terminal input box is genuinely bad at, and the trigger was a
  key, not a new dependency or an embedded editor. The temp file lives under the
  system temp directory, is `0600` on Unix, is removed afterwards, and prompts
  over 1 MiB are refused rather than written out. A non-zero editor exit means
  "abandon" (vim's `:cq`), so the prompt is untouched. While the child runs the
  input thread stops reading keys and the terminal is released (raw mode off,
  alternate screen left); the interface repaints from its own state on return.

- `docs/boundaries.md` states what the four gates actually gate: trust decides
  what is loaded from the project, risk decides which calls may run, scope decides
  which targets they may reach, and the WASM sandbox decides what a component can
  touch. It also lists what none of them provide — there is no container, no
  seccomp, no filesystem jail for the built-in tools, and scope is a whitelist,
  not an authorization check.

- Prompt caching for Anthropic: the system prompt is sent as one text block with
  `cache_control: {"type": "ephemeral"}`. The API caches a prefix in the order
  tools → system → messages, so a single breakpoint covers the tool declarations
  too; the transcript stays uncached because it changes every turn. A gateway that
  predates the field answers 400 — only that case (400 mentioning
  `cache_control`) is retried once without the marker, everything else reports
  the real error. Hit counts surface as `cache read` from `cache_read_input_tokens`.

- Job findings are ordered by item index. Workers finish in whatever order they
  get to the items, so `job_poll` used to return them in completion order and a
  caller reading `findings[0]` as "item 0" was right only by luck — the
  concurrency test failed intermittently for exactly that reason.

- `api_key_command` (`api-key-command`): when `api_key` is empty, run one shell
  command and use its first non-empty output line as the key. Subscriptions and
  vaults hand out tokens that expire or should never be copied into a config
  file; this keeps the fetch outside the program without one bespoke OAuth flow
  per vendor. An explicit `api_key` (setting, flag or environment) always wins,
  the command runs once per process with a 5s timeout, its output never reaches
  the logs or the session, and a failure only warns — the run continues and
  reports a missing key where it actually matters.

- A key from `api_key_command` is refreshed when the endpoint stops accepting
  it: `401`/`403` (and Google's `API_KEY_INVALID`, which arrives as a 400)
  triggers one more run of the command and one retry of that request. Without
  it the only fix for an expired token was restarting the process, which made
  the command useless for exactly the long-running sessions it was meant for.
  The retry is bounded to one per request, a burst of parallel rejections shares
  a single command run, and a key the user supplied is never replaced — only a
  request still carrying the helper's own key is refreshed.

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
  `keybindings.json` with stable action ids; `/reload` rescans.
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

- Component compilation is cached. `Component::new` ran Cranelift on every
  start, so installing components made every launch pay for it: seven
  components took about 3 seconds. The precompiled artifact is now written to
  `wasmtime-cache/<sha256>.cwasm` beside the config file and deserialized on
  the next start — 0.24s in the same measurement, with the first start paying
  6s because it also writes the cache. The key is the component's own hash, so
  an upgrade misses instead of loading stale code; a cache that cannot be read
  or written only costs startup time.

- The loop reflects on a turn before giving up (`--reflector rule`, now the
  default; `--reflector none` restores the old behaviour). Three cases the
  model cannot notice by itself: a reply cut off by the output limit with no
  tool call is retried once with a "shorter" note, a stream that broke after
  some text arrived is asked to continue, and the same tool call made twice
  with the same arguments gets one "no progress" note. Each correction happens
  at most once per run, and none of them adds a request when the turn was fine.

- The risk gate covers every tool source. The decision used to live inside
  `WasmTool`, so `bash`, `write`, `edit` and MCP tools never consulted
  `--allow-risk` at all. `ToolRegistry::execute` now asks one `Gate` for every
  call, and `Tool` declares a static `risk()`: `read` / `grep` / `find` / `ls`
  are `low`, `bash` / `write` / `edit` / `powershell` are `medium`,
  `ask_question` is `none`. Default behaviour is unchanged (`--allow-risk`
  defaults to `medium`); `--allow-risk low` finally blocks the tools that
  change the system. Components still raise their own level per call through
  `risk-for`, and `mcp.json` gained a `risk` field (default `medium`, set
  `high` for a server that is arbitrary local code).

- Tool assembly lives in `src/assembly.rs`. The nested `--no-tools` /
  `--no-builtin-tools` / `--no-components` / `--no-mcp` / `--tools` switches and
  the provider construction moved out of the dispatcher, so `cli.rs` reads a
  configuration and calls one builder. `tests/architecture.rs` asserts it stays
  that way, together with the other layering rules: the storage layer and the
  tools never import the interface, and the agent loop imports only the tool
  contract.

- `ToolRegistry` keeps tools in a name-keyed map with registration order and a
  revision counter. `execute` looks the tool up instead of cloning the visible
  list, and `specs()` is rebuilt only after a change — with 40+ component tools
  the old path allocated a full vector per call and per turn.

- A write that loses the compare-and-swap no longer fails. When another
  instance appended to the session first, the store reports `Diverged` with the
  leaf that instance left, and the write continues in a fork of that leaf; the
  interface reports the new session id (TUI notice, stderr in the
  non-interactive modes). Handing the user an error to resolve is exactly the
  moment multi-instance use stops being worth it.

- Sessions persist through a `SessionStore` port (`src/session/store.rs`).
  `JsonlStore` is the file backend and still the default, and the domain in
  `src/session/mod.rs` no longer touches the filesystem, so a database backend
  can be added without changing the entry tree, exports, or the TUI.
  `SessionManager::create_with` / `open_with` take any `Arc<dyn SessionStore>`;
  every existing signature is unchanged, so no call site moved.

- Compaction cuts at a point the transcript format allows. The token budget only
  picks a candidate; a cut that would have started on a `tool_result` now backs
  up to the assistant message that issued the call, and an `assistant` message
  stays with the user turn that prompted it. Both can push the kept window past
  its budget on purpose: an oversized transcript still works, a tool result whose
  call was summarized away is rejected by every provider.

- A compaction summary now ends with the files the work read and changed. The
  list is extracted from the tool calls in code instead of being left to the
  summarizer, because transcript rendering truncates long calls exactly when the
  transcript is largest, and it is parsed back out of the previous summary so it
  accumulates across any number of compactions without a new session field.

- Transient provider failures follow one policy instead of four copies of
  "sleep a second, try once more": up to three attempts, `Retry-After` honored
  when the server sends delta-seconds (capped at 30s), otherwise exponential
  backoff (0.5s doubling, 8s ceiling). 4xx responses are never retried, and each
  attempt re-signs an AWS request instead of replaying stale SigV4 headers.

- The response head has a 90s timeout. It only covers headers: a slow model is
  not a failure, a silent endpoint is. The stream body keeps its idle timeout.

- An interrupted stream no longer discards the turn. Text that already arrived
  is kept, the message is marked `error` (or `aborted` when the user pressed
  Esc) with the provider's reason, and it is appended to the session like any
  other assistant message. Tool calls are dropped instead: a call whose
  arguments may have been cut off must not reach the transcript, or the next
  request carries a `tool_call` that never produces a result and every provider
  rejects that shape. A failure that produced no content at all is still
  reported without appending an empty message.

- The pre-rename compatibility layer is gone: `.pi-rust` config directories,
  `PI_RUST_*` environment variables and the `PI_RUST_HOME` fallback are no
  longer read. There is one config location rule and one variable prefix.

- Documentation and comments describe what the code does instead of comparing it
  with another tool. The roadmap's "gap list" is now a capability boundary: what
  is deliberately not built, why, and what would have to change for a deferred
  item to come back.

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
  of `<unix_ms>_<id>.jsonl`; the header timestamp stays UTC so a session file
  reads the same on any machine.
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

- Session files are created with `create_new` and a colliding name is retried.
  The old path used `std::fs::write`, which truncates: the name carries only a
  second-resolution stamp, so two instances starting together could share a name
  and one would overwrite the other's header.

- `append` writes one buffer. `writeln!` formats the line and the newline as two
  separate writes, which on an `O_APPEND` file lets a second process append
  between them and merge both lines into one unparseable line.

- Reading a session tolerates one torn trailing line, which is what a concurrent
  append looks like from the reader's side, and still refuses a broken line
  anywhere else. Before this, a session another instance was writing could not be
  opened at all.

- The header rewrite uses a unique temporary name. The fixed `.jsonl.tmp` path
  meant a fork and a checkout in one directory could clobber each other's temp
  file and publish the wrong bytes.

- `powershell` calls showed nothing but the tool name. The transcript line is
  built from `summarize_call`, which had a `bash` arm and no `powershell` arm,
  so `→ powershell` was the whole line and the command was visible only after
  `Ctrl+O`; the result summary fell back to "N lines, M bytes" instead of the
  `exit <code>, N lines` that `bash` gets from the same runner. Both now treat
  the two shell tools alike.

- A closed stdout is no longer a panic. `wind-pi --mode json … | head -1` used
  to take the process down with `failed printing to stdout: Broken pipe` and
  exit 101, which contradicts the exit codes the CLI documents and turns a
  normal pipeline into a stack trace. Every stdout write on the JSON, RPC and
  text paths now ignores the write error: a reader that stopped listening ends
  the output, not the process.

- Selecting text with the mouse could still leave the keyboard dead. The console
  guard asked `GetStdHandle(STD_INPUT_HANDLE)` for the input mode, but crossterm
  drives the console through `CONIN$`; when stdin is redirected the standard
  handle is a pipe, `GetConsoleMode` fails, and the cleanup was skipped in
  silence while the interface kept running — so quick-edit stayed on, a drag
  started a selection, and the console swallowed every keystroke until `Esc`.
  The device is now opened by name, the standard handle is only a fallback, and a
  console that refuses is reported in the transcript instead of being ignored.

- The console input mode is window state shared with every process attached to
  it, so anything else could put echo, line input, mouse reporting or quick-edit
  back and the running interface would never notice. The event loop now re-checks
  it on its 100ms tick and repairs it, which also covers a child process that
  restores echo and leaves the console buffering keys until Enter.

- A panic that did not unwind through the terminal guard left focus reporting and
  bracketed paste on, and the next program inherited them — a paste then arrived
  wrapped in `?2004` markers, which a client that does not strip them shows as
  escape debris inside its own prompt. A panic hook now writes the same reset
  sequence the exit path does.

- The thread that reads input exited on the first error, which closed the event
  channel and either quit the interface or left it ignoring every key. A failed
  read is now retried instead of ending the thread.

- A keybinding moved onto a plain character never fired: the character arm sat
  above the action matches, so `k` for line-up scrolled nothing and inserted a
  `k` instead. Character input is matched last. `PageUp`/`PageDown` with the
  completion list open now scroll the transcript like everywhere else, instead of
  being captured by the list.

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
