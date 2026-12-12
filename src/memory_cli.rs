//! The `memory` subcommand: review the cross-session store without an agent.
//!
//! The interactive interface has `/memory`, but the store is a plain file in the
//! checkout and CI, scripts and the one-shot mode have no slash command. This is
//! the same set of operations over the same [`Memory`] type, so the two can
//! never disagree about what a candidate is.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::memory::{store, Memory, MemoryPaths, MemoryScope};
use wind_pi_base::types::now_millis;

pub const HELP: &str = "\
Usage: wind-pi memory <command> [args]

Commands:
  list              every stored fact (L3), with its id, scope and age
  pending           candidates the model proposed and nobody reviewed
  find <text>       facts whose text or tags contain <text>
  accept <id...|all>  move candidates into the store
  reject <id...|all>  drop candidates
  forget <id...>      delete stored facts
  day [YYYY-MM-DD]  one day summary (L2), today by default
  stats             sizes and budgets of all four layers
  recall <text>     search L1, L2 and L3 for <text>
  paths             where the project and global stores live
";

/// One `memory` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCommand {
    List,
    Pending,
    Find(String),
    Accept(Vec<String>),
    Reject(Vec<String>),
    Forget(Vec<String>),
    Paths,
    Day(Option<String>),
    Stats,
    Recall(String),
}

/// Parses `wind-pi memory [command] [args]`.
pub fn parse_args(args: &[String]) -> Result<Option<MemoryCommand>> {
    let command = args.first().map(String::as_str).unwrap_or("list");
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    let ids = || -> Result<Vec<String>> {
        if rest.is_empty() {
            bail!("this command needs an id (or `all`)");
        }
        Ok(rest.clone())
    };
    Ok(Some(match command {
        "list" | "l3" | "" => MemoryCommand::List,
        "pending" => MemoryCommand::Pending,
        "paths" => MemoryCommand::Paths,
        "stats" => MemoryCommand::Stats,
        "session" => bail!(
            "`memory session` is gone: open it with /session <id> in the TUI, \
             then `/session summary` shows what it remembers"
        ),
        "sessions" => bail!(
            "`memory sessions` is gone: `/session list` lists the recent sessions in the TUI"
        ),
        "day" | "daily" | "l2" => MemoryCommand::Day(rest.first().cloned()),
        "recall" => {
            let needle = rest.join(" ");
            if needle.trim().is_empty() {
                bail!("memory recall needs text to look for");
            }
            MemoryCommand::Recall(needle)
        }
        "find" => {
            let needle = rest.join(" ");
            if needle.trim().is_empty() {
                bail!("memory find needs text to look for");
            }
            MemoryCommand::Find(needle)
        }
        "accept" => MemoryCommand::Accept(ids()?),
        "reject" => MemoryCommand::Reject(ids()?),
        "forget" => MemoryCommand::Forget(ids()?),
        "help" | "-h" | "--help" => return Ok(None),
        other => bail!("unknown memory command: {other}\n\n{HELP}"),
    }))
}

/// Runs one command against the store of the current directory.
pub fn run(command: MemoryCommand) -> Result<i32> {
    let cwd = std::env::current_dir().context("could not read the working directory")?;
    let paths = MemoryPaths::for_cwd(&cwd);
    if let MemoryCommand::Paths = command {
        println!("project: {}", paths.project.display());
        println!("global:  {}", paths.global.display());
        return Ok(0);
    }
    // An explicit command means the store is wanted for this invocation, even
    // when the settings leave it off.
    let mut memory = Memory::load(paths.clone());
    let now = now_millis();
    let mut code = 0;
    match command {
        MemoryCommand::Paths => {}
        MemoryCommand::Day(date) => {
            let date = date.unwrap_or_else(store::today);
            let daily = store::read_day(&paths, &date);
            if daily.highlights.is_empty()
                && daily.decisions.is_empty()
                && daily.carried_forward.is_empty()
                && daily.sessions.is_empty()
            {
                println!("nothing recorded for {date}");
            } else {
                print!("{}", store::render_day(&daily));
            }
            println!("\nfile: {}", store::day_path(&paths, &date).display());
        }
        MemoryCommand::Stats => {
            let sessions = store::read_session_index(&paths).len();
            let days = day_file_count(&paths);
            println!("L3 long-term  {} fact(s), {} pending", memory.entries().len(), memory.pending().len());
            println!("L1 sessions   {sessions} summarised");
            println!("L2 days       {days} day file(s)");
            let cursor = store::read_cursor(&paths);
            let waiting = store::pending_retries(&cursor);
            if !waiting.is_empty() {
                let last = waiting.last().expect("non-empty");
                let reason: String = last.reason.chars().take(80).collect();
                println!("evaluator     {} task(s) failed, newest: {reason}", waiting.len());
            }
            println!("project store {}", paths.project.display());
            println!("global store  {}", paths.global.display());
        }
        MemoryCommand::Recall(needle) => {
            let mut hits = 0;
            for entry in memory.find(&needle) {
                println!("  L3  {}  {}", entry.id, entry.text);
                hits += 1;
            }
            for date in day_files(&paths).into_iter().take(30) {
                let daily = store::read_day(&paths, &date);
                if store::matches_text(&store::render_day(&daily), &needle) {
                    println!("  L2  {date}  (day summary)");
                    hits += 1;
                }
            }
            for id in store::read_session_index(&paths) {
                let Some(summary) = store::read_session(&paths, &id) else {
                    continue;
                };
                if store::matches_text(&store::session_search_text(&summary), &needle) {
                    println!("  L1  {id}  (session summary)");
                    hits += 1;
                }
            }
            if hits == 0 {
                println!("nothing matches {needle:?}");
                code = 1;
            }
        }
        MemoryCommand::List => {
            println!("stored: {} fact(s)", memory.entries().len());
            if memory.entries().is_empty() {
                println!(
                    "  none yet; `/remember <text>` or `wind-pi memory accept all` adds facts"
                );
            }
            for entry in memory.entries() {
                println!(
                    "  {}  {}  unused {}d  {}",
                    entry.id,
                    entry.scope.as_str(),
                    entry.unused_days(now),
                    entry.text
                );
            }
            if !memory.pending().is_empty() {
                println!(
                    "pending review: {} (see `wind-pi memory pending`)",
                    memory.pending().len()
                );
            }
        }
        MemoryCommand::Pending => {
            if memory.pending().is_empty() {
                println!("no candidates");
            }
            for entry in memory.pending() {
                println!("  {}  {}  {}", entry.id, entry.text, entry.source);
            }
        }
        MemoryCommand::Find(needle) => {
            let matches = memory.find(&needle);
            if matches.is_empty() {
                println!("nothing matches {needle:?}");
                code = 1;
            }
            for entry in matches {
                println!(
                    "  {}  {}  unused {}d  {}",
                    entry.id,
                    entry.scope.as_str(),
                    entry.unused_days(now),
                    entry.text
                );
            }
        }
        MemoryCommand::Accept(ids) => {
            let targets = resolve(&memory, &ids, |memory| {
                memory
                    .pending()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect()
            });
            if targets.is_empty() {
                println!("no candidates");
            }
            for id in targets {
                match memory.accept(&id)? {
                    Some(entry) => println!("accepted [{}] {}", entry.id, entry.text),
                    None => {
                        println!("no candidate {id}");
                        code = 1;
                    }
                }
            }
        }
        MemoryCommand::Reject(ids) => {
            let targets = resolve(&memory, &ids, |memory| {
                memory
                    .pending()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect()
            });
            if targets.is_empty() {
                println!("no candidates");
            }
            for id in targets {
                if memory.reject(&id)? {
                    println!("rejected {id}");
                } else {
                    println!("no candidate {id}");
                    code = 1;
                }
            }
        }
        MemoryCommand::Forget(ids) => {
            let targets = resolve(&memory, &ids, |memory| {
                memory
                    .entries()
                    .iter()
                    .map(|entry| entry.id.clone())
                    .collect()
            });
            for id in targets {
                if memory.forget(&id)? {
                    println!("forgot {id}");
                } else {
                    println!("no memory entry {id}");
                    code = 1;
                }
            }
        }
    }
    Ok(code)
}

/// Expands `<id...|all>` into ids this store actually has.
fn resolve(memory: &Memory, ids: &[String], known: impl Fn(&Memory) -> Vec<String>) -> Vec<String> {
    if ids.len() == 1 && ids[0] == "all" {
        return known(memory);
    }
    ids.to_vec()
}

/// Day files under `days/`, newest first.
fn day_files(paths: &MemoryPaths) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(store::days_dir(paths)) else {
        return Vec::new();
    };
    let mut dates: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                return None;
            }
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_string)
        })
        .collect();
    dates.sort_unstable();
    dates.reverse();
    dates
}

fn day_file_count(paths: &MemoryPaths) -> usize {
    day_files(paths).len()
}

/// Reads the store for `cwd`, ignoring the run's switches.
///
/// The one-shot mode uses this after a turn: it has no `/memory` command, so
/// staging is all it can do, and the review happens later through either this
/// subcommand or the interactive `/memory`.
pub fn store_for(cwd: &std::path::Path) -> Memory {
    Memory::for_run(MemoryPaths::for_cwd(cwd), true, false)
}

/// Where the project store lives, for the notice the one-shot mode prints.
pub fn project_dir(cwd: &std::path::Path) -> PathBuf {
    MemoryPaths::for_cwd(cwd).project
}

/// The scope the one-shot mode stages into, named so the caller says the same
/// thing the interactive interface does.
pub const ONE_SHOT_SCOPE: MemoryScope = MemoryScope::Project;

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(parse_args(&args(&[])).unwrap(), Some(MemoryCommand::List));
        assert_eq!(
            parse_args(&args(&["pending"])).unwrap(),
            Some(MemoryCommand::Pending)
        );
        assert_eq!(
            parse_args(&args(&["paths"])).unwrap(),
            Some(MemoryCommand::Paths)
        );
        assert_eq!(
            parse_args(&args(&["find", "cargo", "test"])).unwrap(),
            Some(MemoryCommand::Find("cargo test".to_string()))
        );
        assert_eq!(
            parse_args(&args(&["accept", "all"])).unwrap(),
            Some(MemoryCommand::Accept(vec!["all".to_string()]))
        );
        assert_eq!(
            parse_args(&args(&["forget", "m1", "m2"])).unwrap(),
            Some(MemoryCommand::Forget(vec![
                "m1".to_string(),
                "m2".to_string()
            ]))
        );
        assert_eq!(
            parse_args(&args(&["day"])).unwrap(),
            Some(MemoryCommand::Day(None))
        );
        assert_eq!(
            parse_args(&args(&["day", "2026-12-12"])).unwrap(),
            Some(MemoryCommand::Day(Some("2026-12-12".to_string())))
        );
        assert_eq!(
            parse_args(&args(&["stats"])).unwrap(),
            Some(MemoryCommand::Stats)
        );
        assert_eq!(
            parse_args(&args(&["recall", "lease", "merge"])).unwrap(),
            Some(MemoryCommand::Recall("lease merge".to_string()))
        );
        assert_eq!(parse_args(&args(&["--help"])).unwrap(), None);
    }

    #[test]
    fn a_missing_id_and_an_unknown_command_are_refused() {
        assert!(parse_args(&args(&["accept"])).is_err());
        assert!(parse_args(&args(&["find"])).is_err());
        assert!(parse_args(&args(&["nonsense"])).is_err());
        // The session summaries moved to `/session`; the subcommands name it
        // instead of quietly listing something else.
        assert!(parse_args(&args(&["sessions"])).is_err());
        assert!(parse_args(&args(&["session", "abc123"])).is_err());
    }
}
