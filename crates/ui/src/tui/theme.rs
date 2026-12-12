//! Color themes for the TUI.

use std::path::Path;

use ratatui::style::Color;
use serde::Deserialize;

use wind_pi_base::settings::Settings;

/// Named colors used by every TUI component.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub accent: Color,
    pub text: Color,
    pub dim: Color,
    pub error: Color,
    pub user: Color,
    pub tool: Color,
    pub code: Color,
    pub diff_add: Color,
    pub diff_remove: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    /// Resolves a theme by name; unknown names yield `None`.
    pub fn named(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "" | "dark" | "system" | "default" => Some(Self::dark()),
            "light" => Some(Self::light()),
            "none" | "plain" | "mono" => Some(Self::none()),
            _ => None,
        }
    }

    /// Resolves a built-in name, a theme file path, or `<config>/themes/<name>.json`.
    pub fn resolve(value: &str) -> Result<Self, String> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(Self::dark());
        }
        if let Some(theme) = Self::named(value) {
            return Ok(theme);
        }
        let path = Path::new(value);
        if path.is_file() {
            return Self::from_file(path);
        }
        let candidate = wind_pi_base::settings::Settings::default_path()
            .parent()
            .map(|dir| dir.join("themes").join(format!("{value}.json")));
        if let Some(candidate) = candidate.filter(|candidate| candidate.is_file()) {
            return Self::from_file(&candidate);
        }
        Err(format!(
            "unknown theme: {value} (use dark, light, none, a name under themes/, or a .json path)"
        ))
    }

    /// Resolves the configured theme; an unknown value falls back to dark.
    pub fn from_settings(settings: &Settings) -> Self {
        settings
            .theme
            .as_deref()
            .and_then(|value| Self::resolve(value).ok())
            .unwrap_or_default()
    }

    /// Loads a JSON theme. Missing fields keep their dark-theme value.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        let file: ThemeFile = serde_json::from_str(&text)
            .map_err(|error| format!("could not parse {}: {error}", path.display()))?;
        let base = Self::dark();
        Ok(Self {
            accent: file.accent.map_or(base.accent, |value| parse_color(&value)),
            text: file.text.map_or(base.text, |value| parse_color(&value)),
            dim: file.dim.map_or(base.dim, |value| parse_color(&value)),
            error: file.error.map_or(base.error, |value| parse_color(&value)),
            user: file.user.map_or(base.user, |value| parse_color(&value)),
            tool: file.tool.map_or(base.tool, |value| parse_color(&value)),
            code: file.code.map_or(base.code, |value| parse_color(&value)),
            diff_add: file
                .diff_add
                .map_or(base.diff_add, |value| parse_color(&value)),
            diff_remove: file
                .diff_remove
                .map_or(base.diff_remove, |value| parse_color(&value)),
        })
    }

    pub fn names() -> &'static [&'static str] {
        &["dark", "light", "none"]
    }

    pub fn dark() -> Self {
        Self {
            accent: Color::Cyan,
            text: Color::Reset,
            dim: Color::DarkGray,
            error: Color::Red,
            user: Color::Green,
            tool: Color::Cyan,
            code: Color::Yellow,
            diff_add: Color::Green,
            diff_remove: Color::Red,
        }
    }

    pub fn light() -> Self {
        Self {
            accent: Color::Blue,
            text: Color::Black,
            dim: Color::Gray,
            error: Color::Red,
            user: Color::Green,
            tool: Color::Blue,
            code: Color::Magenta,
            diff_add: Color::Green,
            diff_remove: Color::Red,
        }
    }

    pub fn none() -> Self {
        Self {
            accent: Color::Reset,
            text: Color::Reset,
            dim: Color::Reset,
            error: Color::Reset,
            user: Color::Reset,
            tool: Color::Reset,
            code: Color::Reset,
            diff_add: Color::Reset,
            diff_remove: Color::Reset,
        }
    }
}

/// A theme JSON file; every field is optional.
#[derive(Debug, Deserialize)]
struct ThemeFile {
    accent: Option<String>,
    text: Option<String>,
    dim: Option<String>,
    error: Option<String>,
    user: Option<String>,
    tool: Option<String>,
    code: Option<String>,
    #[serde(rename = "diffAdd")]
    diff_add: Option<String>,
    #[serde(rename = "diffRemove")]
    diff_remove: Option<String>,
}

/// Parses `#RRGGBB`, `R,G,B`, or a ratatui color name; unknown names are reset.
fn parse_color(value: &str) -> Color {
    let value = value.trim();
    if let Some(hex) = value.strip_prefix('#')
        && hex.len() == 6
        && let (Ok(red), Ok(green), Ok(blue)) = (
            u8::from_str_radix(&hex[0..2], 16),
            u8::from_str_radix(&hex[2..4], 16),
            u8::from_str_radix(&hex[4..6], 16),
        )
    {
        return Color::Rgb(red, green, blue);
    }
    if let [red, green, blue] = value
        .split(',')
        .filter_map(|part| part.trim().parse::<u8>().ok())
        .collect::<Vec<_>>()
        .as_slice()
    {
        return Color::Rgb(*red, *green, *blue);
    }
    match value.to_ascii_lowercase().as_str() {
        "reset" | "default" => Color::Reset,
        "black" => Color::Black,
        "red" => Color::Red,
        "green" => Color::Green,
        "yellow" => Color::Yellow,
        "blue" => Color::Blue,
        "magenta" => Color::Magenta,
        "cyan" => Color::Cyan,
        "gray" | "grey" => Color::Gray,
        "darkgray" | "darkgrey" => Color::DarkGray,
        "white" => Color::White,
        _ => Color::Reset,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_named_themes() {
        assert_eq!(Theme::named("dark").unwrap().accent, Color::Cyan);
        assert_eq!(Theme::named("light").unwrap().accent, Color::Blue);
        assert_eq!(Theme::named("none").unwrap().accent, Color::Reset);
        assert!(Theme::named("bogus").is_none());
    }

    #[test]
    fn loads_a_theme_file_with_defaults() {
        let dir = crate::test_support::temp_dir("theme-file");
        let path = dir.join("accent.json");
        std::fs::write(&path, r##"{"accent":"#112233","error":"red"}"##).unwrap();
        let theme = Theme::from_file(&path).unwrap();
        assert_eq!(theme.accent, Color::Rgb(0x11, 0x22, 0x33));
        assert_eq!(theme.error, Color::Red);
        assert_eq!(theme.text, Theme::dark().text);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
