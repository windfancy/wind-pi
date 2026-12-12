//! The four memory layers end to end: one evaluation in, three files out,
//! a prompt that carries them, and the guarantees the layers rest on.
//!
//! The unit tests beside each module check one function; this file checks the
//! path a real turn takes — parse the model's reply, apply it, read it back
//! from disk, inject it — against a throwaway project directory. Nothing here
//! calls a provider.
//!
//! Acceptance items (A1-A10 of the memory plan):
//!
//! - A1/A2: facts land in L3 and are not injected until accepted
//! - A3/A4: L1 (session) and L2 (day) are written, merged, and deduplicated
//! - A5: the prompt carries L3, then L1, then L2, each inside its budget
//! - A6: a `--no-memory` run refuses to write and injects nothing
//! - A7: a credential never reaches any layer, and the refusal is recorded
//! - A8: applying the same evaluation twice changes nothing
//! - A9: two processes writing one store keep both facts
//! - A10: the cursor advances only when every write succeeded
//! - A11: `memory-auto-write = false` keeps the review queue and drops L1/L2
//! - A12: a long transcript is windowed into the evaluation prompt
//! - A16: a second evaluation reads only the messages the first one did not see
//!
//! The evaluator is the only extractor: a compaction, an ended session and a
//! finished one-shot run all reach it (see `docs/memory.md`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use wind_pi::ai::types::Message;
use wind_pi::context::{append_system_sections_with_layers, LayerSections, SystemSections};
use wind_pi::memory::{eval, store, EvalCursor, Memory, MemoryPaths, MemoryScope};
use wind_pi::resources::Resources;
use wind_pi::tools::ToolRegistry;

const CHILD_ENV: &str = "WIND_PI_MEMORY_CHILD_DIR";
/// The child must write a *different* fact each round, or the store's own
/// deduplication would hide a lost write behind a legitimate merge.
const CHILD_TEXT_ENV: &str = "WIND_PI_MEMORY_CHILD_TEXT";

/// The reply shape the evaluator prompt asks for, containing one of everything.
const REPLY: &str = r#"{"long_term":[
  {"op":"add","text":"this project builds with cargo test --workspace","kind":"convention","tags":["build"]},
  {"op":"add","text":"cargo fmt is broken on this machine","kind":"experience","tags":["tooling"]}],
 "session":{"goal":"fix the console input","decisions":["clear 0x200 instead of decoding VT"],
   "open_questions":["does conhost still deliver ESC?"],"outcome":"tests green"},
 "daily":{"highlights":["0x200 was the leak"],"decisions":["ports over patches"]},
 "skip":[{"what":"task state","reason":"not durable"}]}"#;

/// A store in a directory of its own, wiped first so runs do not accumulate.
fn project(name: &str) -> (PathBuf, MemoryPaths) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp")
        .join("memory-layers")
        .join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("test dir");
    let paths = MemoryPaths::new(&root, &root.join("config"));
    (root, paths)
}

fn evaluate(paths: &MemoryPaths, session_id: &str, turn: usize) {
    let evaluation = eval::parse_evaluation(REPLY, 8).expect("reply parses");
    let mut cursor = store::read_cursor(paths);
    eval::apply(paths, &evaluation, &mut cursor, session_id, turn, 12, true).expect("apply");
}

/// Builds the prompt the way the interface does: L3 plus the L1/L2 sections.
fn prompt(paths: &MemoryPaths, memory: &Memory, session_id: &str) -> String {
    let summary = store::read_session(paths, session_id).map(|summary| {
        (store::render_session_summary(&summary), 400)
    });
    let days = store::read_day(paths, &store::today());
    let daily = (!days.highlights.is_empty()).then(|| (store::render_days(&[days]), 400));
    let resources = Resources::default();
    let tools = ToolRegistry::new(Vec::new());
    let mut prompt = String::from("base");
    append_system_sections_with_layers(
        &mut prompt,
        SystemSections {
            resources: &resources,
            tools: &tools,
            memory,
            memory_budget: 4_000,
            query: None,
            context_tokens: 0,
            layers: LayerSections {
                session: summary,
                daily,
            },
        },
    );
    prompt
}

#[test]
fn a_second_evaluation_only_reads_the_new_messages() {
    let (_root, paths) = project("incremental");
    let session_id = "sess-incremental";
    let mut messages: Vec<Message> = (0..4)
        .map(|index| Message::User {
            content: format!("m{index}"),
            images: Vec::new(),
            timestamp: 0,
        })
        .collect();

    // A fresh session starts at the beginning and the cursor records the
    // absolute length, not the size of this batch.
    let mut cursor = store::read_cursor(&paths);
    assert_eq!(
        eval::new_messages(&cursor, session_id, &messages).len(),
        4,
        "a new session reads the whole transcript"
    );
    cursor.last_session_id = session_id.to_string();
    cursor.last_message_index = messages.len();
    store::write_cursor(&paths, &cursor).expect("cursor");

    // A boundary with nothing new after it has nothing to evaluate.
    assert!(eval::new_messages(&cursor, session_id, &messages).is_empty());

    // Two more messages: only those two are new.
    for index in 4..6 {
        messages.push(Message::User {
            content: format!("m{index}"),
            images: Vec::new(),
            timestamp: 0,
        });
    }
    let fresh = eval::new_messages(&cursor, session_id, &messages);
    assert_eq!(fresh.len(), 2, "only the tail is new");
    assert_eq!(
        eval::count_user_turns(&messages),
        6,
        "`turn` mode counts user turns"
    );

    // Compaction shrinks the transcript; the stale index must not slice past
    // the end and hand the evaluator an empty window.
    messages.truncate(2);
    assert_eq!(
        eval::new_messages(&cursor, session_id, &messages).len(),
        2,
        "a shrunk transcript is read again from the top"
    );
}

#[test]
fn a_turn_lands_in_every_layer_and_the_prompt_carries_them_in_order() {
    let (_root, paths) = project("four-layers");
    let session_id = "sess-four-layers";

    evaluate(&paths, session_id, 3);

    // A2: L3 candidates wait for review, and the prompt does not see them yet.
    let staged = Memory::load(paths.clone());
    assert_eq!(staged.pending().len(), 2, "both adds are staged");
    assert!(
        staged.prompt_section_grouped(4_000).is_none(),
        "a candidate is not injected before it is accepted"
    );

    // A3/A4: L1 and L2 are written directly; a session patch is not a candidate.
    let summary = store::read_session(&paths, session_id).expect("session summary");
    assert_eq!(summary.goal, "fix the console input");
    assert_eq!(summary.outcome, "tests green");
    assert!(summary.decisions.iter().any(|line| line.contains("0x200")));
    let day = store::read_day(&paths, &store::today());
    assert!(day.highlights.iter().any(|line| line.contains("0x200 was the leak")));
    assert_eq!(day.sessions.len(), 1);

    // A1: accepted facts survive a reload and reach the prompt.
    let mut memory = Memory::load(paths.clone());
    memory.accept_all().expect("accept");
    let memory = Memory::load(paths.clone());
    assert_eq!(memory.entries().len(), 2);
    assert!(memory.pending().is_empty());

    // A5: L3, then L1, then L2 — each in its own section.
    let prompt = prompt(&paths, &memory, session_id);
    for needle in [
        "cargo test --workspace",
        "fix the console input",
        "0x200 was the leak",
    ] {
        assert!(prompt.contains(needle), "prompt is missing {needle:?}: {prompt}");
    }
    let fact = prompt.find("<memory>").expect("L3 section");
    let session = prompt.find("<session-memory>").expect("L1 section");
    let daily = prompt.find("<daily-memory>").expect("L2 section");
    assert!(fact < session, "L3 must precede L1");
    assert!(session < daily, "L1 must precede L2");
}

#[test]
fn applying_the_same_evaluation_twice_changes_nothing() {
    let (_root, paths) = project("idempotent");
    let session_id = "sess-idempotent";

    evaluate(&paths, session_id, 3);
    let first = Memory::load(paths.clone());
    assert_eq!(first.pending().len(), 2);

    // The second turn re-reads the same context and proposes the same facts.
    evaluate(&paths, session_id, 4);
    let second = Memory::load(paths.clone());
    assert_eq!(second.pending().len(), 2, "a restated candidate is dropped");

    let day = store::read_day(&paths, &store::today());
    assert_eq!(
        day.highlights
            .iter()
            .filter(|line| line.contains("0x200 was the leak"))
            .count(),
        1,
        "a repeated highlight is one line"
    );
    assert_eq!(
        day.sessions.len(),
        1,
        "the same session is one row in the day file"
    );
    let summary = store::read_session(&paths, session_id).expect("summary");
    assert_eq!(summary.goal, "fix the console input");
    assert_eq!(
        summary.decisions.len(),
        1,
        "a repeated decision is not appended twice"
    );
}

#[test]
fn a_credential_never_reaches_any_layer() {
    let (_root, paths) = project("redacted");
    let reply = r#"{"long_term":[
        {"op":"add","text":"the staging token is sk-live-9f2c41ab77","kind":"fact"}],
      "session":{"goal":"call staging","outcome":"sent the token sk-live-9f2c41ab77"},
      "daily":{"highlights":["password=hunter2 works on staging"]},
      "skip":[]}"#;
    let evaluation = eval::parse_evaluation(reply, 8).expect("reply parses");
    let mut cursor = EvalCursor::default();
    let outcome = eval::apply(&paths, &evaluation, &mut cursor, "sess-secret", 1, 4, true)
        .expect("apply");

    assert_eq!(outcome.staged, 0, "a credential is not a fact");
    assert!(!outcome.skipped.is_empty(), "the refusal is reported");
    let memory = Memory::load(paths.clone());
    assert!(memory.pending().is_empty());
    assert!(memory.prompt_section_grouped(4_000).is_none());

    let day = store::read_day(&paths, &store::today());
    assert!(
        !store::render_day(&day).contains("hunter2"),
        "the day summary is filtered too"
    );
    let audit = std::fs::read_to_string(paths.project.join("skips.jsonl"))
        .expect("the refusal is kept for review");
    assert!(audit.contains("credential"), "audit says why: {audit}");
}

#[test]
fn the_write_switch_stops_layers_without_touching_the_review_queue() {
    let (_root, paths) = project("write-switch");
    let evaluation = eval::parse_evaluation(REPLY, 8).expect("reply parses");
    let mut cursor = EvalCursor::default();
    let outcome =
        eval::apply(&paths, &evaluation, &mut cursor, "sess-write-switch", 1, 6, false)
            .expect("apply");

    // `memory-auto-write = false`: the candidate queue still fills (it is the
    // review list, not a memory layer) and L1/L2 are left alone.
    assert_eq!(outcome.staged, 2);
    assert_eq!(Memory::load(paths.clone()).pending().len(), 2);
    assert!(store::read_session(&paths, "sess-write-switch").is_none());
    assert!(
        !store::day_path(&paths, &store::today()).exists(),
        "no day file is written when auto-write is off"
    );
}

#[test]
fn a_long_transcript_is_windowed_into_the_evaluation_prompt() {
    // Compaction is a trigger now, and so is any long session: both hand the
    // evaluator a transcript that may be far larger than the request window.
    // The prompt keeps the head and the tail and says where it cut, so the call
    // returns an evaluation instead of a provider error.
    let messages: Vec<Message> = (0..400)
        .map(|index| Message::User {
            content: format!("line {index} {}", "x".repeat(40)),
            images: Vec::new(),
            timestamp: index as i64,
        })
        .collect();

    let prompt = eval::build_prompt(&messages, None, None, &[], 8, 200);

    assert!(prompt.contains("line 0 "), "the task statement is kept");
    assert!(prompt.contains("line 399 "), "the conclusions are kept");
    assert!(!prompt.contains("line 200 "), "the middle is what goes");
    assert!(prompt.contains("omitted"), "the cut is visible to the model");
    // Under budget, nothing is cut: a short session is sent whole.
    let short = eval::build_prompt(&messages[..2], None, None, &[], 8, 10_000);
    assert!(short.contains("line 0 ") && short.contains("line 1 "));
    assert!(!short.contains("omitted"));
}

#[test]
fn a_no_memory_run_neither_reads_nor_writes() {
    let (_root, paths) = project("locked-off");
    let mut memory = Memory::for_run(paths.clone(), true, true);
    assert!(memory.is_locked_off());
    assert!(!memory.can_enable(), "the switch cannot undo --no-memory");
    assert!(memory.is_disabled());
    assert!(
        memory
            .remember("this must not be written", Vec::new(), "test", MemoryScope::Project)
            .is_err(),
        "a locked store refuses writes"
    );
    assert!(
        !paths.project.join("long-term.jsonl").exists(),
        "nothing was created on disk"
    );
    assert!(memory.prompt_section_grouped(4_000).is_none());
}

#[test]
fn the_cursor_advances_only_when_every_write_succeeded() {
    let (_root, paths) = project("cursor");
    std::fs::create_dir_all(&paths.project).expect("project dir");
    // A file where the day directory belongs: L2 cannot be written, so `apply`
    // must fail before it records the turn as done.
    std::fs::write(paths.project.join("days"), b"not a directory").expect("blocker");
    let evaluation = eval::parse_evaluation(REPLY, 8).expect("reply parses");
    let mut cursor = EvalCursor::default();
    let error = eval::apply(&paths, &evaluation, &mut cursor, "sess-cursor", 7, 21, true);
    assert!(error.is_err(), "a failed L2 write fails the evaluation");

    let on_disk = store::read_cursor(&paths);
    assert_eq!(
        on_disk.last_turn, 0,
        "the cursor must not claim turn 7 was evaluated"
    );
    assert_eq!(on_disk.last_session_id, "");
}

/// Runs only in a child process spawned by the test below.
///
/// The child reads the store *first*, signals readiness, waits for the parent
/// to write, and only then writes its own fact. Its in-memory snapshot is by
/// then stale, which is the lost-update window: a write that replaces the file
/// instead of merging it would drop the parent's fact.
#[test]
fn child_writes_one_fact() {
    let Ok(root) = std::env::var(CHILD_ENV) else {
        return;
    };
    let root = PathBuf::from(root);
    let text = std::env::var(CHILD_TEXT_ENV)
        .unwrap_or_else(|_| "the child process wrote this".to_string());
    let paths = MemoryPaths::new(&root, &root.join("config"));
    let mut memory = Memory::load(paths);
    std::fs::write(root.join("child.ready"), b"ready").expect("ready marker");
    std::thread::sleep(std::time::Duration::from_millis(150));
    memory
        .remember(&text, Vec::new(), "child", MemoryScope::Project)
        .expect("child write");
    std::fs::write(root.join("child.done"), b"done").expect("marker");
}

#[test]
fn two_processes_writing_one_store_keep_both_facts() {
    let (root, paths) = project("two-processes");
    let mut expected = 0;

    for round in 0..3 {
        let _ = std::fs::remove_file(root.join("child.done"));
        let _ = std::fs::remove_file(root.join("child.ready"));
        let child_text = format!("the child wrote this in round {round}");
        let child = Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", "child_writes_one_fact", "--nocapture"])
            .env(CHILD_ENV, &root)
            .env(CHILD_TEXT_ENV, &child_text)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("child spawns");

        // Write while the child holds a snapshot taken before this write.
        wait_for(&root.join("child.ready"));
        let mut memory = Memory::load(paths.clone());
        memory
            .remember(
                &format!("the parent wrote this in round {round}"),
                Vec::new(),
                "parent",
                MemoryScope::Project,
            )
            .expect("parent write");
        drop(memory);

        let status = child.wait_with_output().expect("child finishes").status;
        assert!(status.success(), "the child test binary succeeded");
        assert!(root.join("child.done").exists(), "the child wrote before it exited");
        expected += 2;

        // A fresh read sees both writers: the lease serialises writes and the
        // merge keeps what the other instance added in between.
        let memory = Memory::load(paths.clone());
        assert_eq!(
            memory.entries().len(),
            expected,
            "round {round}: one instance overwrote the other"
        );
        assert!(
            memory
                .entries()
                .iter()
                .any(|entry| entry.text == child_text),
            "the child's fact survived"
        );
        assert!(
            memory
                .entries()
                .iter()
                .any(|entry| entry.text.contains(&format!("round {round}"))
                    && entry.source.contains("parent")),
            "the parent's fact survived the child's stale write"
        );
    }
}

/// Waits for a marker file the child dropped, without polling forever.
fn wait_for(path: &Path) {
    for _ in 0..200 {
        if path.exists() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for {}", path.display());
}
