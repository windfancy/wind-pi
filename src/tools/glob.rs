//! Glob matching shared by the find and grep tools.

use anyhow::{Context, Result};
use regex::Regex;

/// A compiled glob for relative paths.
///
/// Patterns without `/` match the file name at any depth, like pi; patterns
/// with `/` match the whole relative path. `**/` matches zero or more
/// directories, `*` stays within one segment, and `?` matches one character.
pub struct PathGlob {
    regex: Regex,
    file_name_only: bool,
}

impl PathGlob {
    pub fn new(pattern: &str) -> Result<Self> {
        let regex = Regex::new(&glob_to_regex(pattern))
            .with_context(|| format!("invalid glob pattern: {pattern}"))?;
        Ok(Self {
            regex,
            file_name_only: !pattern.contains('/'),
        })
    }

    pub fn is_match(&self, relative: &str) -> bool {
        let target = if self.file_name_only {
            relative.rsplit('/').next().unwrap_or(relative)
        } else {
            relative
        };
        self.regex.is_match(target)
    }
}

fn glob_to_regex(pattern: &str) -> String {
    let mut out = String::from("^");
    let mut characters = pattern.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '*' => {
                if characters.peek() == Some(&'*') {
                    characters.next();
                    if characters.peek() == Some(&'/') {
                        characters.next();
                        out.push_str("(?:.*/)?");
                    } else {
                        out.push_str(".*");
                    }
                } else {
                    out.push_str("[^/]*");
                }
            }
            '?' => out.push_str("[^/]"),
            '.' | '+' | '(' | ')' | '|' | '^' | '$' | '[' | ']' | '{' | '}' | '\\' => {
                out.push('\\');
                out.push(character);
            }
            other => out.push(other),
        }
    }
    out.push('$');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_patterns_match_file_names_at_any_depth() {
        let glob = PathGlob::new("*.rs").unwrap();
        assert!(glob.is_match("main.rs"));
        assert!(glob.is_match("src/tools/read.rs"));
        assert!(!glob.is_match("src/main.ts"));
    }

    #[test]
    fn double_star_matches_zero_directories() {
        let glob = PathGlob::new("**/*.ts").unwrap();
        assert!(glob.is_match("a.ts"));
        assert!(glob.is_match("src/a.ts"));
        assert!(glob.is_match("src/deep/a.ts"));
    }

    #[test]
    fn single_star_stays_in_one_segment() {
        let glob = PathGlob::new("src/*.rs").unwrap();
        assert!(glob.is_match("src/main.rs"));
        assert!(!glob.is_match("src/tools/read.rs"));
    }

    #[test]
    fn question_mark_matches_one_character() {
        let glob = PathGlob::new("a?.txt").unwrap();
        assert!(glob.is_match("ab.txt"));
        assert!(!glob.is_match("abc.txt"));
    }
}
