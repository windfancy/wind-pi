//! `renderer` port: rendering as data (rows of styled spans), never terminal
//! drawing, so a renderer can run outside the UI layer.

pub trait RendererPort: Send + Sync {
    fn matches(&self, target: &RenderTarget) -> bool;
    fn priority(&self) -> u32;
    fn render(&self, target: &RenderTarget, width: u16) -> View;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderTarget {
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Span {
    pub text: String,
    /// A semantic color token (`text`, `accent`, `dim`, `code`,
    /// `diff-add`, ...); the interface maps it to its theme.
    pub color: Option<String>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Row {
    pub spans: Vec<Span>,
    pub indent: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct View {
    pub rows: Vec<Row>,
}
