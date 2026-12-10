//! A component that answers the `renderer` face.
//!
//! Rendering is data: rows of styled spans, never terminal drawing. This one
//! claims `diff` targets, marks added and removed lines with semantic color
//! tokens, and clips to the width the host passes in.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "renderer-plugin",
    generate_all,
});

use exports::wind_pi::plugin::init::Registration;
use exports::wind_pi::plugin::renderer::RenderTarget;
use wind_pi::plugin::types::{Row, Span, View};

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "renderer".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

/// Clips by characters, not bytes: a UTF-8 boundary in the middle of a CJK
/// glyph would produce invalid text.
fn clip(text: &str, width: u16) -> String {
    let limit = width as usize;
    if limit == 0 {
        return String::new();
    }
    text.chars().take(limit).collect()
}

impl exports::wind_pi::plugin::renderer::Guest for Component {
    fn renderer_matches(_handle: u32, target: RenderTarget) -> bool {
        target.kind == "diff"
    }

    fn renderer_priority(_handle: u32) -> u32 {
        50
    }

    fn renderer_render(_handle: u32, target: RenderTarget, width: u16) -> View {
        let rows = target
            .text
            .lines()
            .map(|line| {
                let color = if line.starts_with('+') {
                    Some("diff-add".to_string())
                } else if line.starts_with('-') {
                    Some("diff-del".to_string())
                } else {
                    None
                };
                Row {
                    spans: vec![Span {
                        text: clip(line, width),
                        dim: color.is_none(),
                        color,
                        bold: false,
                        italic: false,
                    }],
                    indent: 0,
                }
            })
            .collect();
        View { rows }
    }
}

export!(Component);
