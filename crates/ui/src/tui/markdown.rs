//! Markdown rendering for assistant messages and tool details.
//!
//! Parsing lives in [`crate::renderers`] behind the `renderer` port; this
//! module maps the semantic color tokens to the current theme and keeps the
//! tool-detail styling. A replaced renderer therefore needs no interface
//! change.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::renderers::default_renderers;
use crate::tui::theme::Theme;
use wind_pi_kern::ports::renderer::View;

/// Renders Markdown as styled lines through the active renderer set.
pub fn render(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    to_lines(default_renderers().render("markdown", text, 0), theme)
}

/// Maps one renderer view to terminal lines.
///
/// This is the only place that knows both worlds: a renderer emits semantic
/// color tokens, the theme decides what they look like.
pub fn to_lines(view: View, theme: &Theme) -> Vec<Line<'static>> {
    view.rows
        .into_iter()
        .map(|row| {
            let spans: Vec<Span<'static>> = row
                .spans
                .into_iter()
                .map(|span| {
                    let mut style = Style::new().fg(color_of(span.color.as_deref(), theme));
                    if span.bold {
                        style = style.add_modifier(Modifier::BOLD);
                    }
                    if span.dim {
                        style = style.add_modifier(Modifier::DIM);
                    }
                    if span.italic {
                        style = style.add_modifier(Modifier::ITALIC);
                    }
                    Span::styled(span.text, style)
                })
                .collect();
            Line::from(spans)
        })
        .collect()
}

fn color_of(token: Option<&str>, theme: &Theme) -> Color {
    match token {
        Some("accent") => theme.accent,
        Some("dim") => theme.dim,
        Some("error") => theme.error,
        Some("user") => theme.user,
        Some("tool") => theme.tool,
        Some("code") => theme.code,
        Some("diff-add") => theme.diff_add,
        Some("diff-remove") => theme.diff_remove,
        _ => theme.text,
    }
}

/// Colors one line of tool output; diff-style +/- lines are highlighted.
pub fn detail_line_style(line: &str, theme: &Theme) -> Style {
    if line.starts_with('+') {
        Style::new().fg(theme.diff_add)
    } else if line.starts_with('-') {
        Style::new().fg(theme.diff_remove)
    } else {
        Style::new().fg(theme.dim)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_headings_lists_and_code() {
        let theme = Theme::dark();
        let lines = render(
            "## Title\n\n- one\n- two\n\n```diff\n+added\n-removed\n```\n",
            &theme,
        );
        assert!(
            lines
                .iter()
                .any(|line| line.spans.iter().any(|span| span.content.contains("Title")))
        );
        assert!(
            lines
                .iter()
                .any(|line| line.spans.iter().any(|span| span.content == "- "))
        );
        let added = lines
            .iter()
            .find(|line| {
                line.spans
                    .iter()
                    .any(|span| span.content.contains("+added"))
            })
            .expect("added diff line");
        assert_eq!(added.spans[0].style.fg, Some(theme.diff_add));
    }

    #[test]
    fn renders_inline_code() {
        let lines = render("run `cargo test` now", &Theme::dark());
        let joined: String = lines[0]
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(joined.contains("cargo test"));
    }

    #[test]
    fn semantic_colors_map_to_the_theme() {
        let theme = Theme::dark();
        let view = View {
            rows: vec![wind_pi_kern::ports::renderer::Row {
                spans: vec![
                    wind_pi_kern::ports::renderer::Span {
                        text: "a".to_string(),
                        color: Some("accent".to_string()),
                        bold: true,
                        dim: false,
                        italic: false,
                    },
                    wind_pi_kern::ports::renderer::Span {
                        text: "b".to_string(),
                        color: Some("diff-remove".to_string()),
                        bold: false,
                        dim: false,
                        italic: false,
                    },
                ],
                indent: 0,
            }],
        };
        let lines = to_lines(view, &theme);
        assert_eq!(lines[0].spans[0].style.fg, Some(theme.accent));
        assert_eq!(lines[0].spans[1].style.fg, Some(theme.diff_remove));
    }
}
