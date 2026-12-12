//! Hands the composed prompt to an external editor.
//!
//! A long prompt is genuinely easier to write in the editor the user already
//! knows than in a terminal input box, and the interface has no keybinding
//! chords to spare. `$VISUAL`/`$EDITOR` is the operating system's own answer to
//! "which editor", so no setting is added: a file under the temp directory is
//! filled with the current text, the editor runs on it, and the file is read
//! back.
//!
//! Three rules keep this from being a new trust boundary:
//!
//! - the file is private (0600 on Unix) and removed afterwards;
//! - a non-zero exit means "abort", so a `:cq` in vim leaves the prompt alone
//!   instead of submitting half-written text;
//! - very large prompts are refused instead of being written out, because the
//!   editor is a text box, not a place to review a 100 MB transcript.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

/// How much text may go through the editor. Larger than any prompt a person
/// types by hand, small enough that the temp file is never a surprise.
const MAX_BYTES: usize = 1024 * 1024;

/// Resolves the editor command line.
///
/// `$VISUAL` wins over `$EDITOR`; both may carry arguments (`code --wait`).
/// Without either, the platform's own basic editor is used so the key does
/// something useful rather than reporting a missing variable.
pub fn command_line() -> Vec<String> {
    for name in ["VISUAL", "EDITOR"] {
        if let Ok(value) = std::env::var(name) {
            let parts = split_command(&value);
            if !parts.is_empty() {
                return parts;
            }
        }
    }
    let fallback = if cfg!(windows) { "notepad" } else { "vi" };
    vec![fallback.to_string()]
}

/// Splits a command line into program and arguments.
///
/// Whitespace separates arguments; single or double quotes group them, and a
/// doubled quote inside the same kind of quote is a literal quote. Backslash
/// escaping is deliberately not interpreted — editor commands in the wild are
/// simple, and guessing wrong on a Windows path is worse than not guessing.
pub fn split_command(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match quote {
            Some(open) => {
                if character == open {
                    if characters.peek() == Some(&open) {
                        current.push(open);
                        characters.next();
                    } else {
                        quote = None;
                    }
                } else {
                    current.push(character);
                }
            }
            None => match character {
                '"' | '\'' => {
                    quote = Some(character);
                    started = true;
                }
                character if character.is_whitespace() => {
                    if started {
                        parts.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                character => {
                    current.push(character);
                    started = true;
                }
            },
        }
    }
    if started {
        parts.push(current);
    }
    parts
}

/// Runs the editor on `text` and returns what came back.
///
/// An error means the prompt must be kept as it was: the editor did not start,
/// exited non-zero, or left something unreadable behind.
pub fn edit(text: &str) -> Result<String, String> {
    if text.len() > MAX_BYTES {
        return Err(format!(
            "the prompt is larger than {} KiB; edit it outside the interface",
            MAX_BYTES / 1024
        ));
    }
    let path = temp_path();
    write_private(&path, text)?;
    let result = run(&path);
    let edited = std::fs::read(&path);
    let _ = std::fs::remove_file(&path);
    result?;
    let edited = edited.map_err(|error| format!("could not read the edited prompt: {error}"))?;
    let text = String::from_utf8(edited)
        .map_err(|_| "the editor wrote text that is not UTF-8".to_string())?;
    if text.len() > MAX_BYTES {
        return Err(format!(
            "the edited prompt is larger than {} KiB; it was not taken back",
            MAX_BYTES / 1024
        ));
    }
    Ok(normalize(&text))
}

/// Writes the file so only this user can read it.
fn write_private(path: &PathBuf, text: &str) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn run(path: &PathBuf) -> Result<(), String> {
    let mut parts = command_line();
    let program = parts.remove(0);
    let status = Command::new(&program)
        .args(parts)
        .arg(path)
        .status()
        .map_err(|error| format!("could not start {program}: {error}"))?;
    if !status.success() {
        return Err(match status.code() {
            Some(code) => format!("{program} exited with status {code}; the prompt was kept"),
            None => format!("{program} was terminated; the prompt was kept"),
        });
    }
    Ok(())
}

/// A unique name under the temp directory, carrying the process id so two
/// running interfaces never share a file.
fn temp_path() -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "wind-pi-prompt-{}-{nanos}-{count}.md",
        std::process::id()
    ))
}

/// Undoes what an editor does to a file that is not really a file.
///
/// Editors save `\r\n` on Windows and end the buffer with a newline that was
/// never typed; left in place, that newline would send nothing (the prompt is
/// trimmed anyway) but it would also make a round trip through the editor look
/// like a change.
fn normalize(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    text.strip_suffix('\n').unwrap_or(&text).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_may_carry_arguments() {
        assert_eq!(split_command("code --wait"), vec!["code", "--wait"]);
        assert_eq!(
            split_command("  /usr/bin/vim  -u NONE "),
            vec!["/usr/bin/vim", "-u", "NONE"]
        );
        assert_eq!(split_command(""), Vec::<String>::new());
    }

    #[test]
    fn quotes_group_an_argument_that_contains_spaces() {
        assert_eq!(
            split_command(r#""C:\Program Files\Editor\ed.exe" --wait"#),
            vec![r"C:\Program Files\Editor\ed.exe", "--wait"]
        );
        assert_eq!(split_command("'a b' c"), vec!["a b", "c"]);
        // A doubled quote inside the same kind of quote stays literal.
        assert_eq!(split_command(r#""say ""hi"""#), vec![r#"say "hi""#]);
        // An unterminated quote keeps what was collected rather than dropping it.
        assert_eq!(
            split_command("\"unterminated arg"),
            vec!["unterminated arg"]
        );
    }

    #[test]
    fn a_trailing_newline_and_crlf_are_normalized_away() {
        assert_eq!(normalize("one\r\ntwo\r\n"), "one\ntwo");
        assert_eq!(normalize("one\n"), "one");
        assert_eq!(normalize("one"), "one");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn a_prompt_too_large_for_the_editor_is_refused() {
        let big = "x".repeat(MAX_BYTES + 1);
        let error = edit(&big).unwrap_err();
        assert!(error.contains("larger than"), "{error}");
    }

    #[test]
    fn the_temp_file_is_unique_and_outside_the_project() {
        let first = temp_path();
        let second = temp_path();
        assert_ne!(first, second);
        assert!(first.starts_with(std::env::temp_dir()), "{first:?}");
        assert!(!first.exists());
    }
}
