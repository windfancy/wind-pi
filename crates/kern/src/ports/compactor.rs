//! `compactor` port: summary generation and the retained-message window.

pub trait CompactorPort: Send + Sync {
    fn summarize(&self, request: &CompactRequest) -> Result<String, String>;
    fn retain(&self, messages: &[String], keep_recent: u64) -> Vec<String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactRequest {
    /// The conversation rendered for summarisation.
    pub summary: String,
}
