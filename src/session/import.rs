//! `wind-pi sessions import`: copies a JSONL session directory into a database.
//!
//! The import is idempotent: a session id already in the database is skipped,
//! so running it twice is safe and a partial import can be resumed. The header
//! and every entry are written verbatim, which is what keeps `export` byte for
//! byte identical to the file backend.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};

use super::{SessionStore, SqliteStore, read_session};

pub const HELP: &str = "\
wind-pi sessions import [--from <dir>] [--into <db>] [--dry-run]

Copies every JSONL session in a directory into one SQLite database.

  --from <dir>   session directory (default: <cwd>/sessions)
  --into <db>    database file (default: <dir>/sessions.db)
  --dry-run      report what would be imported without writing
  -h, --help     this text

An existing session id is skipped, so importing twice is safe.
";

/// What one import run did.
#[derive(Debug, Default)]
pub struct Report {
    pub imported: usize,
    pub skipped: usize,
    pub failed: Vec<(PathBuf, String)>,
}

/// Parses `sessions import …` arguments. `None` means help was requested.
pub fn parse_args(args: &[String]) -> Result<Option<Command>> {
    let cwd = std::env::current_dir().context("could not determine the working directory")?;
    let mut from: Option<PathBuf> = None;
    let mut into: Option<PathBuf> = None;
    let mut dry_run = false;

    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        index += 1;
        match argument {
            "-h" | "--help" => return Ok(None),
            "--dry-run" => dry_run = true,
            "--from" => {
                from = Some(PathBuf::from(args.get(index).context("--from needs a path")?));
                index += 1;
            }
            "--into" => {
                into = Some(PathBuf::from(args.get(index).context("--into needs a path")?));
                index += 1;
            }
            other => bail!("unknown argument: {other}\n\n{HELP}"),
        }
    }

    let from = from.unwrap_or_else(|| cwd.join("sessions"));
    let into = into.unwrap_or_else(|| from.join("sessions.db"));
    Ok(Some(Command {
        from,
        into,
        dry_run,
    }))
}

#[derive(Debug, Clone)]
pub struct Command {
    pub from: PathBuf,
    pub into: PathBuf,
    pub dry_run: bool,
}

/// Runs the import and prints a summary. Returns the process exit code.
pub fn run(command: Command) -> Result<i32> {
    if !command.from.is_dir() {
        bail!("no session directory at {}", command.from.display());
    }
    if command.dry_run && !command.into.exists() {
        bail!(
            "{} does not exist yet; run without --dry-run to create it",
            command.into.display()
        );
    }
    let store = SqliteStore::open(&command.into)
        .with_context(|| format!("could not open {}", command.into.display()))?;

    let mut report = Report::default();
    for path in session_files(&command.from)? {
        let modified = modified_ms(&path);
        let (header, entries) = match read_session(&path) {
            Ok(parsed) => parsed,
            Err(error) => {
                report.failed.push((path, format!("{error:#}")));
                continue;
            }
        };
        if command.dry_run {
            if store.load(&header.id).is_ok() {
                report.skipped += 1;
            } else {
                report.imported += 1;
                println!("would import {} ({} entries)", header.id, entries.len());
            }
            continue;
        }
        match store.import(&header, &entries, modified) {
            Ok(true) => report.imported += 1,
            Ok(false) => report.skipped += 1,
            Err(error) => report.failed.push((path, format!("{error:#}"))),
        }
    }

    println!(
        "{} {} session(s), skipped {}, failed {}",
        if command.dry_run { "would import" } else { "imported" },
        report.imported,
        report.skipped,
        report.failed.len()
    );
    for (path, error) in &report.failed {
        eprintln!("wind-pi: {}: {error}", path.display());
    }
    Ok(if report.failed.is_empty() { 0 } else { 1 })
}

/// Every `.jsonl` file directly inside `dir`, in name order.
fn session_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for item in std::fs::read_dir(dir)
        .with_context(|| format!("could not read {}", dir.display()))?
    {
        let path = item?.path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("jsonl") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The file's modification time, used so the imported listing keeps the order
/// the directory had.
fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{EntryData, SessionEntry, SESSION_VERSION, SessionHeader};

    fn write_jsonl(dir: &Path, header: &SessionHeader, entries: &[SessionEntry]) -> PathBuf {
        let path = dir.join(format!("{}.jsonl", header.id));
        let mut text = serde_json::to_string(header).unwrap();
        text.push('\n');
        for entry in entries {
            text.push_str(&serde_json::to_string(entry).unwrap());
            text.push('\n');
        }
        std::fs::write(&path, text).unwrap();
        path
    }

    fn header(id: &str, cwd: &str) -> SessionHeader {
        SessionHeader {
            kind: "session".to_string(),
            version: SESSION_VERSION,
            id: id.to_string(),
            timestamp: "2026-01-01T00:00:00.000Z".to_string(),
            cwd: cwd.to_string(),
            parent_session: None,
            leaf_id: None,
        }
    }

    fn entry(id: &str) -> SessionEntry {
        SessionEntry {
            id: id.to_string(),
            parent_id: None,
            timestamp: "2026-01-01T00:00:01.000Z".to_string(),
            data: EntryData::Label {
                label: format!("label {id}"),
            },
        }
    }

    #[test]
    fn imports_jsonl_and_skips_the_second_run() {
        let dir = crate::test_support::temp_dir("import-sessions");
        let db = dir.join("sessions.db");
        write_jsonl(&dir, &header("abc-1", "/work"), &[entry("e1"), entry("e2")]);

        let first = run(Command {
            from: dir.clone(),
            into: db.clone(),
            dry_run: false,
        })
        .unwrap();
        assert_eq!(first, 0);

        let store = SqliteStore::open(&db).unwrap();
        let loaded = store.load(&"abc-1".to_string()).unwrap();
        assert_eq!(loaded.entries.len(), 2);

        let second = run(Command {
            from: dir.clone(),
            into: db.clone(),
            dry_run: false,
        })
        .unwrap();
        assert_eq!(second, 0);
        assert_eq!(
            SqliteStore::open(&db)
                .unwrap()
                .load(&"abc-1".to_string())
                .unwrap()
                .entries
                .len(),
            2
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_reports_without_writing() {
        let dir = crate::test_support::temp_dir("import-dry-run");
        let db = dir.join("sessions.db");
        write_jsonl(&dir, &header("abc-2", "/work"), &[entry("e1")]);

        SqliteStore::open(&db).unwrap();
        let code = run(Command {
            from: dir.clone(),
            into: db.clone(),
            dry_run: true,
        })
        .unwrap();
        assert_eq!(code, 0);
        assert!(
            SqliteStore::open(&db)
                .unwrap()
                .find("/work", "abc-2")
                .is_err(),
            "dry run must not import"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_file_is_reported_but_does_not_stop_the_run() {
        let dir = crate::test_support::temp_dir("import-broken");
        let db = dir.join("sessions.db");
        write_jsonl(&dir, &header("abc-3", "/work"), &[entry("e1")]);
        std::fs::write(dir.join("broken.jsonl"), "{not json\n").unwrap();

        let code = run(Command {
            from: dir.clone(),
            into: db.clone(),
            dry_run: false,
        })
        .unwrap();
        assert_eq!(code, 1, "one failure means a non-zero exit");
        assert_eq!(
            SqliteStore::open(&db)
                .unwrap()
                .load(&"abc-3".to_string())
                .unwrap()
                .entries
                .len(),
            1
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
