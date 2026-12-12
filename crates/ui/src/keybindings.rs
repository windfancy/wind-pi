//! Configurable keybindings.
//!
//! `<agent-dir>/keybindings.json` maps action ids to one key or a list of keys.
//! Action ids are stable strings (`app.tools.expand`, `app.model.cycleForward`,
//! ...), so an existing keybindings file keeps working across releases. Unknown ids and unparsable keys
//! are reported, and the defaults stay in place for them.

use std::collections::HashMap;
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

/// Slash commands that take no argument, exposed as `cmd.<name>`.
///
/// A key has nowhere to put an argument, so `/cd` and `/tools on|off` are not
/// listed. Each entry is `(id, command line, description)`: the session verbs
/// live under `/session`, so `cmd.new` runs `/session new`. Keeping the id as
/// `new` means an existing `keybindings.json` keeps working, and binding one of
/// these ids runs exactly what typing the command line does.
pub const BINDABLE_COMMANDS: &[(&str, &str, &str)] = &[
    ("help", "/help", "show the command list"),
    ("plan", "/plan", "show the current plan"),
    (
        "instances",
        "/session instances",
        "list instances that wrote recently",
    ),
    ("tree", "/tree", "show the session tree"),
    ("tools", "/tools", "list tools"),
    ("components", "/components", "list components"),
    ("memory", "/memory", "show memory"),
    ("skills", "/skills", "list skills and templates"),
    ("compact", "/compact", "compact the transcript now"),
    ("new", "/session new", "start a new session"),
    ("resume", "/session resume", "open the session picker"),
    (
        "reload",
        "/reload",
        "reload settings, resources, and keybindings",
    ),
    ("fork", "/fork", "fork the session at the current leaf"),
    ("clone", "/session clone", "copy the session"),
    ("share", "/session share", "share the session as a gist"),
    ("trust", "/trust", "show the trust state"),
    ("hotkeys", "/hotkeys", "show the current key bindings"),
    ("quit", "/quit", "exit"),
];

/// Whether a slash command can be bound: it takes no argument.
pub fn bindable_command(name: &str) -> Option<&'static str> {
    BINDABLE_COMMANDS
        .iter()
        .find(|(id, _, _)| *id == name)
        .map(|(id, _, _)| *id)
}

/// The command line a `cmd.<name>` id submits.
///
/// Most ids are the command itself (`cmd.plan` → `/plan`); the session verbs are
/// not (`cmd.new` → `/session new`).
pub fn command_line(name: &str) -> Option<&'static str> {
    BINDABLE_COMMANDS
        .iter()
        .find(|(id, _, _)| *id == name)
        .map(|(_, line, _)| *line)
}

/// An application action that can be bound to a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Interrupt,
    Quit,
    ToolsExpand,
    ModelForward,
    ModelBackward,
    ThinkingCycle,
    TranscriptClear,
    ExternalEditor,
    ScrollPageUp,
    ScrollPageDown,
    ScrollLineUp,
    ScrollLineDown,
    QueueTakeBack,
}

impl Action {
    /// The id used in `keybindings.json`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Interrupt => "app.interrupt",
            Self::Quit => "app.quit",
            Self::ToolsExpand => "app.tools.expand",
            Self::ModelForward => "app.model.cycleForward",
            Self::ModelBackward => "app.model.cycleBackward",
            Self::ThinkingCycle => "app.thinking.cycle",
            Self::TranscriptClear => "app.transcript.clear",
            Self::ExternalEditor => "app.editor.external",
            Self::ScrollPageUp => "app.scroll.pageUp",
            Self::ScrollPageDown => "app.scroll.pageDown",
            Self::ScrollLineUp => "app.scroll.lineUp",
            Self::ScrollLineDown => "app.scroll.lineDown",
            Self::QueueTakeBack => "app.queue.takeBack",
        }
    }

    fn parse(id: &str) -> Option<Self> {
        const ALL: [Action; 13] = [
            Action::Interrupt,
            Action::Quit,
            Action::ToolsExpand,
            Action::ModelForward,
            Action::ModelBackward,
            Action::ThinkingCycle,
            Action::TranscriptClear,
            Action::ExternalEditor,
            Action::ScrollPageUp,
            Action::ScrollPageDown,
            Action::ScrollLineUp,
            Action::ScrollLineDown,
            Action::QueueTakeBack,
        ];
        ALL.into_iter().find(|action| action.id() == id)
    }
}

/// One parsed key: a code plus the modifiers that must be held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyStroke {
    pub code: KeyCode,
    pub modifiers: KeyModifiers,
}

impl KeyStroke {
    /// Parses `ctrl+shift+p`, `alt+up`, `pageup`, `esc`, and similar forms.
    pub fn parse(text: &str) -> Option<Self> {
        let mut modifiers = KeyModifiers::NONE;
        let mut code = None;
        for part in text
            .split('+')
            .map(str::trim)
            .filter(|part| !part.is_empty())
        {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => modifiers |= KeyModifiers::CONTROL,
                "shift" => modifiers |= KeyModifiers::SHIFT,
                "alt" | "meta" | "option" => modifiers |= KeyModifiers::ALT,
                "esc" | "escape" => code = Some(KeyCode::Esc),
                "enter" | "return" => code = Some(KeyCode::Enter),
                "tab" => code = Some(KeyCode::Tab),
                "backspace" => code = Some(KeyCode::Backspace),
                "delete" | "del" => code = Some(KeyCode::Delete),
                "up" => code = Some(KeyCode::Up),
                "down" => code = Some(KeyCode::Down),
                "left" => code = Some(KeyCode::Left),
                "right" => code = Some(KeyCode::Right),
                "home" => code = Some(KeyCode::Home),
                "end" => code = Some(KeyCode::End),
                "pageup" | "pgup" => code = Some(KeyCode::PageUp),
                "pagedown" | "pgdn" => code = Some(KeyCode::PageDown),
                other => {
                    if let Some(number) = parse_function_key(other) {
                        code = Some(KeyCode::F(number));
                    } else {
                        let mut characters = other.chars();
                        let character = characters.next()?;
                        if characters.next().is_some() {
                            return None;
                        }
                        code = Some(KeyCode::Char(character));
                    }
                }
            }
        }
        Some(Self {
            code: code?,
            modifiers,
        })
    }

    /// Whether `key` presses this stroke. Character keys ignore the case the
    /// terminal reports (shift+p arrives as `Char('P')` on some terminals).
    pub fn matches(&self, key: &KeyEvent) -> bool {
        let (code, modifiers) = normalize(key);
        let (expected_code, expected_modifiers) = match self.code {
            KeyCode::Char(character) => (
                KeyCode::Char(character.to_ascii_lowercase()),
                self.modifiers,
            ),
            other => (other, self.modifiers),
        };
        code == expected_code && modifiers == expected_modifiers
    }

    /// `ctrl+shift+p`-style text for `/hotkeys`.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.modifiers.contains(KeyModifiers::CONTROL) {
            parts.push("ctrl".to_string());
        }
        if self.modifiers.contains(KeyModifiers::ALT) {
            parts.push("alt".to_string());
        }
        if self.modifiers.contains(KeyModifiers::SHIFT) {
            parts.push("shift".to_string());
        }
        let name = match self.code {
            KeyCode::Char(character) => character.to_ascii_lowercase().to_string(),
            KeyCode::F(number) => format!("f{number}"),
            KeyCode::Esc => "esc".to_string(),
            KeyCode::Enter => "enter".to_string(),
            KeyCode::Tab => "tab".to_string(),
            KeyCode::Backspace => "backspace".to_string(),
            KeyCode::Delete => "delete".to_string(),
            KeyCode::Up => "up".to_string(),
            KeyCode::Down => "down".to_string(),
            KeyCode::Left => "left".to_string(),
            KeyCode::Right => "right".to_string(),
            KeyCode::Home => "home".to_string(),
            KeyCode::End => "end".to_string(),
            KeyCode::PageUp => "pageup".to_string(),
            KeyCode::PageDown => "pagedown".to_string(),
            KeyCode::BackTab => "shift+tab".to_string(),
            other => format!("{other:?}").to_ascii_lowercase(),
        };
        parts.push(name);
        parts.join("+")
    }
}

/// The stroke table, defaults plus `keybindings.json` overrides. Keys are
/// action ids, so a command (`cmd.<name>`) binds the same way a built-in
/// action does.
#[derive(Debug, Clone)]
pub struct KeyBindings {
    map: HashMap<String, Vec<KeyStroke>>,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self::defaults()
    }
}

impl KeyBindings {
    pub fn defaults() -> Self {
        let parse = |text: &str| KeyStroke::parse(text).expect("default strokes parse");
        let mut map = HashMap::new();
        let mut bind = |action: Action, strokes: &[&str]| {
            map.insert(
                action.id().to_string(),
                strokes.iter().map(|text| parse(text)).collect(),
            );
        };
        bind(Action::Interrupt, &["esc"]);
        bind(Action::Quit, &["ctrl+d"]);
        bind(Action::ToolsExpand, &["ctrl+o"]);
        bind(Action::ModelForward, &["ctrl+p"]);
        bind(Action::ModelBackward, &["ctrl+shift+p"]);
        bind(Action::ThinkingCycle, &["shift+tab"]);
        bind(Action::TranscriptClear, &["ctrl+l"]);
        // Ctrl+G rather than a chord: a stroke table has no `ctrl+x ctrl+e`,
        // and this is the key hands-off editors have used for the same job.
        bind(Action::ExternalEditor, &["ctrl+g"]);
        bind(Action::ScrollPageUp, &["pageup"]);
        bind(Action::ScrollPageDown, &["pagedown"]);
        bind(Action::ScrollLineUp, &["ctrl+up"]);
        bind(Action::ScrollLineDown, &["ctrl+down"]);
        bind(Action::QueueTakeBack, &["alt+up"]);
        Self { map }
    }

    /// Loads `<agent-dir>/keybindings.json` over the defaults. A missing file
    /// keeps the defaults; bad entries are reported in the returned warnings.
    pub fn load(path: &Path) -> (Self, Vec<String>) {
        let mut bindings = Self::defaults();
        let mut warnings = Vec::new();
        let Ok(text) = std::fs::read_to_string(path) else {
            return (bindings, warnings);
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            warnings.push(format!("could not parse {}", path.display()));
            return (bindings, warnings);
        };
        let Some(entries) = value.as_object() else {
            warnings.push(format!("{} must contain an object", path.display()));
            return (bindings, warnings);
        };
        for (id, value) in entries {
            if !known_action(id) {
                warnings.push(format!("unknown keybinding action: {id}"));
                continue;
            }
            let texts: Vec<String> = match value {
                Value::String(text) => vec![text.clone()],
                Value::Array(items) => items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect(),
                _ => {
                    warnings.push(format!("{id} must be a key or a list of keys"));
                    continue;
                }
            };
            if texts.is_empty() {
                bindings.map.remove(id);
                continue;
            }
            let mut strokes = Vec::new();
            for text in texts {
                match KeyStroke::parse(&text) {
                    Some(stroke) => strokes.push(stroke),
                    None => warnings.push(format!("{id}: could not parse key {text:?}")),
                }
            }
            if strokes.is_empty() {
                warnings.push(format!("{id}: no usable keys, default kept"));
                continue;
            }
            bindings.map.insert(id.clone(), strokes);
        }
        (bindings, warnings)
    }

    pub fn matches(&self, action: Action, key: &KeyEvent) -> bool {
        self.matches_id(action.id(), key)
    }

    /// Like [`matches`](Self::matches), for an id that may name a command.
    pub fn matches_id(&self, id: &str, key: &KeyEvent) -> bool {
        self.map
            .get(id)
            .is_some_and(|strokes| strokes.iter().any(|stroke| stroke.matches(key)))
    }

    /// The command bound to `key`, if any: the name in a `cmd.<name>` id.
    ///
    /// Sorted so two commands on one key always resolve the same way.
    pub fn command(&self, key: &KeyEvent) -> Option<&str> {
        let mut ids: Vec<&String> = self
            .map
            .iter()
            .filter(|(id, strokes)| {
                id.starts_with("cmd.") && strokes.iter().any(|stroke| stroke.matches(key))
            })
            .map(|(id, _)| id)
            .collect();
        ids.sort();
        ids.first().and_then(|id| id.strip_prefix("cmd."))
    }

    /// One line per action, for `/hotkeys`.
    pub fn describe(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .map
            .iter()
            .map(|(id, strokes)| {
                let keys = strokes
                    .iter()
                    .map(KeyStroke::describe)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("  {id:<28} {keys}")
            })
            .collect();
        lines.sort();
        lines
    }
}

/// Whether `id` names an action that can be bound: a built-in action or a
/// command that takes no argument.
fn known_action(id: &str) -> bool {
    Action::parse(id).is_some()
        || id
            .strip_prefix("cmd.")
            .is_some_and(|name| bindable_command(name).is_some())
}

/// Parses `f1`..`f24` into a function-key code. A bare `f` is not a function
/// key: it falls through to the single-character path.
fn parse_function_key(text: &str) -> Option<u8> {
    let digits = text.strip_prefix('f')?;
    let number: u8 = digits.parse().ok()?;
    (1..=24).contains(&number).then_some(number)
}

/// Lowercases character codes and drops non-binding modifiers (CapsLock etc.).
fn normalize(key: &KeyEvent) -> (KeyCode, KeyModifiers) {
    let modifiers =
        key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Char(character) => (KeyCode::Char(character.to_ascii_lowercase()), modifiers),
        // Terminals report shift+tab as BackTab; treat it as Tab with Shift.
        KeyCode::BackTab => (KeyCode::Tab, modifiers | KeyModifiers::SHIFT),
        other => (other, modifiers),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_function_keys() {
        let stroke = KeyStroke::parse("f4").unwrap();
        assert!(stroke.matches(&KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)));
        assert!(!stroke.matches(&KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE)));
        // A bare `f` is still a character key, not F0.
        let bare = KeyStroke::parse("f").unwrap();
        assert!(bare.matches(&KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE)));
        assert!(KeyStroke::parse("f0").is_none());
        assert!(KeyStroke::parse("f25").is_none());
    }

    #[test]
    fn parses_and_matches_strokes() {
        let stroke = KeyStroke::parse("ctrl+shift+p").unwrap();
        assert!(stroke.matches(&KeyEvent::new(
            KeyCode::Char('P'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
        assert!(!stroke.matches(&KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL)));
        let stroke = KeyStroke::parse("pageup").unwrap();
        assert!(stroke.matches(&KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE)));
    }

    #[test]
    fn describes_defaults() {
        let bindings = KeyBindings::defaults();
        assert!(bindings.matches(
            Action::ToolsExpand,
            &KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
        ));
        let lines = bindings.describe();
        assert!(lines.iter().any(|line| line.contains("app.tools.expand")));
        assert!(lines.iter().any(|line| line.contains("ctrl+o")));
    }

    #[test]
    fn a_command_can_be_bound_to_a_key() {
        let dir = crate::test_support::temp_dir("keybindings-command");
        let path = dir.join("keybindings.json");
        std::fs::write(&path, r#"{"cmd.plan": "ctrl+t"}"#).unwrap();
        let (bindings, warnings) = KeyBindings::load(&path);
        assert!(warnings.is_empty(), "{warnings:?}");
        let key = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(bindings.command(&key), Some("plan"));
        assert!(
            bindings
                .describe()
                .iter()
                .any(|line| line.contains("cmd.plan"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unknown_command_warns_and_is_not_bound() {
        let dir = crate::test_support::temp_dir("keybindings-command-bad");
        let path = dir.join("keybindings.json");
        std::fs::write(&path, r#"{"cmd.nope": "ctrl+y"}"#).unwrap();
        let (bindings, warnings) = KeyBindings::load(&path);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("cmd.nope"));
        assert!(
            bindings
                .command(&KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL))
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_overrides_and_bad_entries_warn() {
        let dir = crate::test_support::temp_dir("keybindings");
        let path = dir.join("keybindings.json");
        std::fs::write(
            &path,
            r##"{"app.tools.expand": "ctrl+e", "app.nope": "ctrl+x", "app.quit": []}"##,
        )
        .unwrap();
        let (bindings, warnings) = KeyBindings::load(&path);
        assert!(bindings.matches(
            Action::ToolsExpand,
            &KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL)
        ));
        assert!(!bindings.matches(
            Action::Quit,
            &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)
        ));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("app.nope"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
