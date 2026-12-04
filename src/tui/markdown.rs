//! Markdown rendering for assistant messages and tool details.

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::tui::theme::Theme;

/// Renders Markdown as styled lines: headings, emphasis, code blocks, lists,
/// and quotes. Diff code blocks color added and removed lines.
pub fn render(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    let base = Style::new().fg(theme.text);
    let mut style = base;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut code_lang = String::new();
    let mut in_code = false;

    for event in Parser::new(text) {
        match event {
            Event::Start(Tag::Paragraph) => flush(&mut lines, &mut spans),
            Event::End(TagEnd::Paragraph) => flush(&mut lines, &mut spans),
            Event::Start(Tag::Heading { .. }) => {
                flush(&mut lines, &mut spans);
                style = base.fg(theme.accent).add_modifier(Modifier::BOLD);
            }
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut lines, &mut spans);
                style = base;
            }
            Event::Start(Tag::Strong) => style = style.add_modifier(Modifier::BOLD),
            Event::End(TagEnd::Strong) => style = style.remove_modifier(Modifier::BOLD),
            Event::Start(Tag::Emphasis) => style = style.add_modifier(Modifier::ITALIC),
            Event::End(TagEnd::Emphasis) => style = style.remove_modifier(Modifier::ITALIC),
            Event::Start(Tag::BlockQuote(..)) => {
                flush(&mut lines, &mut spans);
                style = Style::new().fg(theme.dim);
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush(&mut lines, &mut spans);
                style = base;
            }
            Event::Start(Tag::Item) => {
                flush(&mut lines, &mut spans);
                spans.push(Span::styled("- ", Style::new().fg(theme.dim)));
            }
            Event::End(TagEnd::Item) => flush(&mut lines, &mut spans),
            Event::Start(Tag::CodeBlock(kind)) => {
                flush(&mut lines, &mut spans);
                in_code = true;
                code_lang = match kind {
                    CodeBlockKind::Fenced(lang) => lang.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                code_lang.clear();
            }
            Event::Text(text) => {
                if in_code {
                    let mut rows: Vec<&str> = text.split('\n').collect();
                    if rows.len() > 1 && rows.last() == Some(&"") {
                        rows.pop();
                    }
                    for row in rows {
                        lines.push(Line::styled(
                            format!("  {row}"),
                            code_line_style(row, &code_lang, theme),
                        ));
                    }
                } else {
                    spans.push(Span::styled(text.to_string(), style));
                }
            }
            Event::Code(code) => spans.push(Span::styled(
                code.to_string(),
                Style::new().fg(theme.accent),
            )),
            Event::SoftBreak | Event::HardBreak => flush(&mut lines, &mut spans),
            Event::Rule => {
                flush(&mut lines, &mut spans);
                lines.push(Line::styled("---", Style::new().fg(theme.dim)));
            }
            _ => {}
        }
    }
    flush(&mut lines, &mut spans);
    while lines.last().is_some_and(|line| line.spans.is_empty()) {
        lines.pop();
    }
    lines
}

fn flush(lines: &mut Vec<Line<'static>>, spans: &mut Vec<Span<'static>>) {
    if !spans.is_empty() {
        lines.push(Line::from(std::mem::take(spans)));
    }
}

/// Colors one code block line; diff blocks mark additions and removals.
pub fn code_line_style(line: &str, lang: &str, theme: &Theme) -> Style {
    if lang == "diff" || lang == "patch" {
        if line.starts_with('+') {
            return Style::new().fg(theme.diff_add);
        }
        if line.starts_with('-') {
            return Style::new().fg(theme.diff_remove);
        }
    }
    Style::new().fg(theme.code)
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
        assert!(lines.iter().any(|line| line.spans.iter().any(|span| span.content.contains("Title"))));
        assert!(lines.iter().any(|line| line.spans.iter().any(|span| span.content == "- ")));
        let added = lines
            .iter()
            .find(|line| line.spans.iter().any(|span| span.content.contains("+added")))
            .expect("added diff line");
        assert_eq!(added.style.fg, Some(theme.diff_add));
    }

    #[test]
    fn renders_inline_code() {
        let lines = render("run `cargo test` now", &Theme::dark());
        let joined: String = lines[0].spans.iter().map(|span| span.content.as_ref()).collect();
        assert!(joined.contains("cargo test"));
    }
}
