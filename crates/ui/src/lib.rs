//! The UI layer: the built-in channels and renderers.
//!
//! Both are faces: the CLI channels write events out, the renderers turn text
//! into styled rows. The TUI front end stays in the root crate for now because
//! it still depends on the configuration and settings layers.

pub mod channel;
pub mod keybindings;
pub mod renderers;
pub mod tui;

#[cfg(test)]
pub(crate) mod test_support;
