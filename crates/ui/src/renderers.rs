//! The built-in renderers behind the `renderer` port.
//!
//! Rendering is data: a renderer turns text into rows of styled spans, and the
//! interface maps the semantic colors to its theme. Replacing the markdown
//! renderer (with a plugin's, or a newer built-in) does not touch the TUI.

use std::sync::{Arc, OnceLock};

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};

use wind_pi_kern::ports::renderer::{RenderTarget, RendererPort, Row, Span, View};

/// Renders Markdown: headings, emphasis, code blocks, lists, quotes.
///
/// Diff code fences mark additions and removals with the `diff-add` and
/// `diff-remove` color tokens.
pub struct MarkdownRenderer;

impl RendererPort for MarkdownRenderer {
    fn matches(&self, target: &RenderTarget) -> bool {
        target.kind == "markdown"
    }

    fn priority(&self) -> u32 {
        10
    }

    fn render(&self, target: &RenderTarget, _width: u16) -> View {
        render_markdown(&target.text)
    }
}

/// The fallback: one row per line, no styling. It matches every target, so a
/// face always renders even when no specialized renderer claims it.
pub struct PlainRenderer;

impl RendererPort for PlainRenderer {
    fn matches(&self, _target: &RenderTarget) -> bool {
        true
    }

    fn priority(&self) -> u32 {
        0
    }

    fn render(&self, target: &RenderTarget, _width: u16) -> View {
        View {
            rows: target
                .text
                .lines()
                .map(|line| Row {
                    spans: vec![span(line, Some("text"))],
                    indent: 0,
                })
                .collect(),
        }
    }
}

/// The renderer set: the highest priority match renders one target.
pub struct Renderers {
    renderers: Vec<Arc<dyn RendererPort>>,
}

impl Renderers {
    /// Keeps the given renderers, highest priority first.
    pub fn new(renderers: Vec<Arc<dyn RendererPort>>) -> Self {
        let mut renderers = renderers;
        renderers.sort_by_key(|renderer| std::cmp::Reverse(renderer.priority()));
        Self { renderers }
    }

    /// The built-in set: markdown, then the plain fallback.
    pub fn builtin() -> Self {
        Self::new(vec![Arc::new(MarkdownRenderer), Arc::new(PlainRenderer)])
    }

    pub fn render(&self, kind: &str, text: &str, width: u16) -> View {
        let target = RenderTarget {
            kind: kind.to_string(),
            text: text.to_string(),
        };
        self.renderers
            .iter()
            .find(|renderer| renderer.matches(&target))
            .map(|renderer| renderer.render(&target, width))
            .unwrap_or_default()
    }
}

/// The process-wide set; assembly may install one before the first frame.
static RENDERERS: OnceLock<Renderers> = OnceLock::new();

/// The set the interface draws with: whatever assembly installed, else the
/// built-ins.
pub fn default_renderers() -> &'static Renderers {
    RENDERERS.get_or_init(Renderers::builtin)
}

/// Replaces the set before the first frame.
///
/// Assembly calls this once the registry is built (`faces: {renderer: ...}`
/// may add a plugin in front of the built-ins). Returns `false` when the set
/// was already in use, which means something drew before assembly finished —
/// the built-ins then stay for the process.
pub fn install(set: Renderers) -> bool {
    RENDERERS.set(set).is_ok()
}

/// The built-ins plus the `renderer` face from the registry, highest priority
/// first. Called by assembly.
pub fn with_faces(faces: &wind_pi_kern::Registry) -> Renderers {
    let mut renderers: Vec<Arc<dyn RendererPort>> =
        vec![Arc::new(MarkdownRenderer), Arc::new(PlainRenderer)];
    if let Some(face) = faces.resolve_typed_arc::<dyn RendererPort>("renderer") {
        renderers.push(face);
    }
    Renderers::new(renderers)
}

/// The built-in set used by the interface.
pub fn builtin() -> Renderers {
    Renderers::builtin()
}

fn span(text: impl Into<String>, color: Option<&str>) -> Span {
    Span {
        text: text.into(),
        color: color.map(str::to_string),
        bold: false,
        dim: false,
        italic: false,
    }
}

/// The styling state while parsing Markdown.
#[derive(Clone, Copy)]
struct Look {
    color: Option<&'static str>,
    bold: bool,
    italic: bool,
}

const TEXT: Look = Look {
    color: Some("text"),
    bold: false,
    italic: false,
};

fn render_markdown(text: &str) -> View {
    let mut view = View::default();
    let mut look = TEXT;
    let mut spans: Vec<Span> = Vec::new();
    let mut code_lang = String::new();
    let mut in_code = false;

    for event in Parser::new(text) {
        match event {
            Event::Start(Tag::Paragraph) => flush(&mut view, &mut spans),
            Event::End(TagEnd::Paragraph) => flush(&mut view, &mut spans),
            Event::Start(Tag::Heading { .. }) => {
                flush(&mut view, &mut spans);
                look = Look {
                    color: Some("accent"),
                    bold: true,
                    italic: false,
                };
            }
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut view, &mut spans);
                look = TEXT;
            }
            Event::Start(Tag::Strong) => look.bold = true,
            Event::End(TagEnd::Strong) => look.bold = false,
            Event::Start(Tag::Emphasis) => look.italic = true,
            Event::End(TagEnd::Emphasis) => look.italic = false,
            Event::Start(Tag::BlockQuote(..)) => {
                flush(&mut view, &mut spans);
                look = Look {
                    color: Some("dim"),
                    bold: false,
                    italic: false,
                };
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush(&mut view, &mut spans);
                look = TEXT;
            }
            Event::Start(Tag::Item) => {
                flush(&mut view, &mut spans);
                spans.push(span("- ", Some("dim")));
            }
            Event::End(TagEnd::Item) => flush(&mut view, &mut spans),
            Event::Start(Tag::CodeBlock(kind)) => {
                flush(&mut view, &mut spans);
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
                        view.rows.push(Row {
                            spans: vec![span(
                                format!("  {row}"),
                                Some(code_color(row, &code_lang)),
                            )],
                            indent: 0,
                        });
                    }
                } else {
                    spans.push(styled(text.to_string(), look));
                }
            }
            Event::Code(code) => spans.push(span(code.to_string(), Some("accent"))),
            Event::SoftBreak | Event::HardBreak => flush(&mut view, &mut spans),
            Event::Rule => {
                flush(&mut view, &mut spans);
                view.rows.push(Row {
                    spans: vec![span("---", Some("dim"))],
                    indent: 0,
                });
            }
            _ => {}
        }
    }
    flush(&mut view, &mut spans);
    while view.rows.last().is_some_and(|row| row.spans.is_empty()) {
        view.rows.pop();
    }
    view
}

fn styled(text: String, look: Look) -> Span {
    Span {
        text,
        color: look.color.map(str::to_string),
        bold: look.bold,
        dim: false,
        italic: look.italic,
    }
}

fn flush(view: &mut View, spans: &mut Vec<Span>) {
    if !spans.is_empty() {
        view.rows.push(Row {
            spans: std::mem::take(spans),
            indent: 0,
        });
    }
}

/// The color token of one code-block line; diff fences distinguish +/-.
fn code_color(line: &str, lang: &str) -> &'static str {
    if lang == "diff" || lang == "patch" {
        if line.starts_with('+') {
            return "diff-add";
        }
        if line.starts_with('-') {
            return "diff-remove";
        }
    }
    "code"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_prefers_the_higher_priority_renderer() {
        let renderers = Renderers::builtin();
        let view = renderers.render("markdown", "## Title\n", 0);
        assert!(
            view.rows
                .iter()
                .flat_map(|row| &row.spans)
                .any(|span| span.text.contains("Title") && span.color.as_deref() == Some("accent"))
        );
    }

    #[test]
    fn an_unknown_target_falls_back_to_plain() {
        let view = Renderers::builtin().render("json-tree", "a\nb", 0);
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.rows[0].spans[0].text, "a");
        assert_eq!(view.rows[0].spans[0].color.as_deref(), Some("text"));
    }

    #[test]
    fn a_diff_fence_marks_additions_and_removals() {
        let view = render_markdown("```diff\n+added\n-removed\n```\n");
        let colors: Vec<&str> = view
            .rows
            .iter()
            .filter_map(|row| row.spans.first())
            .filter_map(|span| span.color.as_deref())
            .collect();
        assert!(colors.contains(&"diff-add"), "{colors:?}");
        assert!(colors.contains(&"diff-remove"), "{colors:?}");
    }

    #[test]
    fn emphasis_sets_italic_and_strong_sets_bold() {
        let view = render_markdown("*a* **b**\n");
        let spans: Vec<&Span> = view.rows.iter().flat_map(|row| &row.spans).collect();
        assert!(spans.iter().any(|span| span.text == "a" && span.italic));
        assert!(spans.iter().any(|span| span.text == "b" && span.bold));
    }
}
