//! `compactor` port: summary generation and the retained-message window.
//!
//! `summarize` is asynchronous on the Rust side (it asks a provider), while
//! the WIT face stays synchronous; the carrier bridges the wait. See the
//! same pattern in [`super::provider`].

use std::future::Future;
use std::pin::Pin;

pub type SummarizeFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

pub trait CompactorPort: Send + Sync {
    fn summarize<'a>(&'a self, request: &'a CompactRequest) -> SummarizeFuture<'a>;
    fn retain(&self, messages: &[String], keep_recent: u64) -> Vec<String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactRequest {
    /// The conversation rendered for summarisation.
    pub summary: String,
}
