//! Configurable keybindings.
//!
//! `<agent-dir>/keybindings.json` maps action ids to one key or a list of keys.
//! Action ids follow pi (`app.tools.expand`, `app.model.cycleForward`, ...), so
//! an existing keybindings file keeps working. Unknown ids and unparsable keys
//! are reported, and the defaults stay in place for them.

use std::collections::HashMap;
use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

/// An application action that can be bound to a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Interrupt,
    Quit,
    ToolsExpand,
    ModelForward,
    ModelBackward,
    ThinkingCycle,
    MouseToggle,
    TranscriptClear,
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
            Self::MouseToggle => "app.mouse.toggle",
            Self::TranscriptClear => "app.transcript.clear",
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
            Action::MouseToggle,
            Action::TranscriptClear,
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
        for part in text.split('+').map(str::trim).filter(|part| !part.is_empty()) {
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

/// The stroke table, defaults plus `keybindings.json` overrides.
#[derive(Debug, Clone)]
pub struct KeyBindings {
    map: HashMap<Action, Vec<KeyStroke>>,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self::defaults()
    }
}

impl KeyBindings {
    pub fn defaults() -> Self {
        let mut map = HashMap::new();
        let parse = |text: &str| KeyStroke::parse(text).expect("default strokes parse");
        map.insert(Action::Interrupt, vec![parse("esc")]);
        map.insert(Action::Quit, vec![parse("ctrl+d")]);
        map.insert(Action::ToolsExpand, vec![parse("ctrl+o")]);
        map.insert(Action::ModelForward, vec![parse("ctrl+p")]);
        map.insert(Action::ModelBackward, vec![parse("ctrl+shift+p")]);
        map.insert(Action::ThinkingCycle, vec![parse("shift+tab")]);
        // F4 rather than Ctrl+T: Ctrl+T is shell history handling in some
        // terminals and is easy to hit while typing.
        map.insert(Action::MouseToggle, vec![parse("f4")]);
        map.insert(Action::TranscriptClear, vec![parse("ctrl+l")]);
        map.insert(Action::ScrollPageUp, vec![parse("pageup")]);
        map.insert(Action::ScrollPageDown, vec![parse("pagedown")]);
        map.insert(Action::ScrollLineUp, vec![parse("ctrl+up")]);
        map.insert(Action::ScrollLineDown, vec![parse("ctrl+down")]);
        map.insert(Action::QueueTakeBack, vec![parse("alt+up")]);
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
            let Some(action) = Action::parse(id) else {
                warnings.push(format!("unknown keybinding action: {id}"));
                continue;
            };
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
                bindings.map.remove(&action);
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
            bindings.map.insert(action, strokes);
        }
        (bindings, warnings)
    }

    pub fn matches(&self, action: Action, key: &KeyEvent) -> bool {
        self.map
            .get(&action)
            .is_some_and(|strokes| strokes.iter().any(|stroke| stroke.matches(key)))
    }

    /// One line per action, for `/hotkeys`.
    pub fn describe(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .map
            .iter()
            .map(|(action, strokes)| {
                let keys = strokes
                    .iter()
                    .map(KeyStroke::describe)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("  {:<28} {keys}", action.id())
            })
            .collect();
        lines.sort();
        lines
    }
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
    let modifiers = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT);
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
    fn mouse_toggle_defaults_to_f4() {
        let bindings = KeyBindings::defaults();
        assert!(bindings.matches(
            Action::MouseToggle,
            &KeyEvent::new(KeyCode::F(4), KeyModifiers::NONE)
        ));
        assert!(!bindings.matches(
            Action::MouseToggle,
            &KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL)
        ));
        let described = bindings
            .describe()
            .into_iter()
            .find(|line| line.contains("app.mouse.toggle"))
            .expect("mouse toggle listed");
        assert!(described.contains("f4"), "{described}");
    }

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
        assert!(!bindings.matches(Action::Quit, &KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL)));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("app.nope"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
