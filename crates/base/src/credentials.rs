//! A credential that can be fetched again when it stops being accepted.
//!
//! `api_key_command` exists because subscriptions and vaults hand out tokens
//! that expire. Running the command once per process covered the common case,
//! but left the long-running surface (RPC, a TUI session open overnight) needing
//! a restart when the token rolled over. [`RefreshingKey`] is the answer: the
//! same command, run again when a provider rejects the key, with a short reuse
//! window so a burst of parallel requests that all fail at once pays for one
//! helper invocation, not one each.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

/// How long a fetched key is reused before the command runs again.
///
/// Parallel turns that all hit 401 at the same moment should refresh once, not
/// once each; a genuine expiry is always further apart than this.
const REUSE_WINDOW: Duration = Duration::from_secs(2);

/// The command from `api_key_command`, and the keys it has produced.
pub struct RefreshingKey {
    command: String,
    cwd: PathBuf,
    /// The key the command produced at startup.
    ///
    /// Requests are only ever refreshed away from this key: anything else in
    /// the model came from the user (an explicit setting, a flag, or a value
    /// typed into the settings panel) and must not be replaced behind their
    /// back.
    initial: String,
    state: Mutex<State>,
    /// Serializes command runs, so a burst of rejected requests runs it once.
    running: tokio::sync::Mutex<()>,
}

#[derive(Debug, Default)]
struct State {
    key: Option<String>,
    fetched_at: Option<Instant>,
}

impl RefreshingKey {
    pub fn new(command: impl Into<String>, cwd: PathBuf, initial: impl Into<String>) -> Self {
        let initial = initial.into();
        Self {
            command: command.into(),
            cwd,
            state: Mutex::new(State {
                key: Some(initial.clone()),
                // No command run yet, so the first rejection always refreshes
                // rather than being served from the reuse window.
                fetched_at: None,
            }),
            initial,
            running: tokio::sync::Mutex::new(()),
        }
    }

    /// The command line, for diagnostics. Its output is never included.
    pub fn command(&self) -> &str {
        &self.command
    }
    /// The key a request should start with.
    ///
    /// A key that is not the helper's own is returned untouched, which is what
    /// makes an explicit `api_key` win even after a refresh happened earlier in
    /// the process.
    pub fn key_for(&self, model_key: &str) -> String {
        if model_key != self.initial {
            return model_key.to_string();
        }
        self.state()
            .key
            .clone()
            .unwrap_or_else(|| model_key.to_string())
    }

    /// Runs the command and returns its first non-empty output line.
    pub async fn fetch(&self) -> Result<String> {
        let key = crate::tools::bash::capture_command(&self.command, &self.cwd).await?;
        let mut state = self.state();
        state.key = Some(key.clone());
        state.fetched_at = Some(Instant::now());
        Ok(key)
    }

    /// Fetches a replacement for `model_key`.
    ///
    /// `None` means "do not retry": the key in flight was not produced by this
    /// helper, so replacing it would override an explicit choice. A key fetched
    /// within [`REUSE_WINDOW`] is returned as is, which is what makes a burst of
    /// simultaneous rejections cheap.
    pub async fn refresh(&self, model_key: &str) -> Result<Option<String>> {
        if model_key != self.initial {
            return Ok(None);
        }
        if let Some(key) = self.recent() {
            return Ok(Some(key));
        }
        let _running = self.running.lock().await;
        // Another request may have refreshed while this one waited.
        if let Some(key) = self.recent() {
            return Ok(Some(key));
        }
        self.fetch().await.map(Some)
    }

    fn recent(&self) -> Option<String> {
        let state = self.state();
        let fetched_at = state.fetched_at?;
        if fetched_at.elapsed() >= REUSE_WINDOW {
            return None;
        }
        state.key.clone()
    }

    /// The state lock, ignoring poisoning: the state is two plain fields and a
    /// panic elsewhere must not make the credential unusable.
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl std::fmt::Debug for RefreshingKey {
    /// Redacts the key: the same rule the settings and `Model` follow, so a
    /// stray `dbg!` or an error context cannot leak a live token.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RefreshingKey")
            .field("command", &self.command)
            .field("cwd", &self.cwd)
            .field("key", &"<redacted>")
            .finish()
    }
}

/// The shared handle providers keep.
pub type SharedKey = Arc<RefreshingKey>;

/// One request's credential: the model's key, plus any replacement fetched
/// since the request started.
pub struct RequestKey<'a> {
    refresher: Option<&'a RefreshingKey>,
    /// The key the model carries, which identifies whose key it is.
    base: String,
    current: String,
}

impl<'a> RequestKey<'a> {
    pub fn new(refresher: Option<&'a RefreshingKey>, model_key: &str) -> Self {
        Self {
            refresher,
            base: model_key.to_string(),
            current: refresher
                .map(|refresher| refresher.key_for(model_key))
                .unwrap_or_else(|| model_key.to_string()),
        }
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    /// Replaces the key after a rejection. `false` means no replacement was
    /// possible, so the caller must report the original error.
    pub async fn refresh(&mut self) -> Result<bool> {
        let Some(refresher) = self.refresher else {
            return Ok(false);
        };
        match refresher.refresh(&self.base).await? {
            Some(key) => {
                self.current = key;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper(command: &str) -> RefreshingKey {
        RefreshingKey::new(command, std::env::temp_dir(), "sk-initial")
    }

    #[tokio::test]
    async fn takes_the_first_non_empty_line() {
        let key = helper("echo sk-from-command");
        assert_eq!(key.fetch().await.unwrap(), "sk-from-command");
    }

    #[tokio::test]
    async fn a_failing_command_is_an_error_not_an_empty_key() {
        let key = helper("exit 3");
        let error = key.fetch().await.unwrap_err().to_string();
        assert!(!error.is_empty(), "the failure must explain itself");
    }

    #[tokio::test]
    async fn a_burst_of_rejections_runs_the_command_once() {
        let key = helper("echo sk-refreshed");
        assert_eq!(
            key.refresh("sk-initial").await.unwrap(),
            Some("sk-refreshed".into())
        );
        // A second request that failed with the same base key reuses the
        // replacement instead of running the command again.
        assert_eq!(
            key.refresh("sk-initial").await.unwrap(),
            Some("sk-refreshed".into())
        );
        assert_eq!(key.key_for("sk-initial"), "sk-refreshed");
        assert_eq!(
            RequestKey::new(Some(&key), "sk-initial").current(),
            "sk-refreshed"
        );
    }

    #[tokio::test]
    async fn a_key_the_helper_did_not_produce_is_never_replaced() {
        let key = helper("echo sk-refreshed");
        assert_eq!(key.refresh("sk-typed-by-the-user").await.unwrap(), None);
        assert_eq!(key.key_for("sk-typed-by-the-user"), "sk-typed-by-the-user");
    }

    #[tokio::test]
    async fn past_the_window_the_command_runs_again() {
        let key = helper("echo sk-refreshed");
        assert_eq!(
            key.refresh("sk-initial").await.unwrap(),
            Some("sk-refreshed".into())
        );
        {
            let mut state = key.state();
            if let Some(at) = state.fetched_at.as_mut() {
                *at = Instant::now() - REUSE_WINDOW - Duration::from_millis(10);
            }
        }
        // Still the same value (the command is deterministic), but the command
        // was run again, which is what an actual expiry needs.
        assert_eq!(
            key.refresh("sk-initial").await.unwrap(),
            Some("sk-refreshed".into())
        );
        assert!(
            key.state()
                .fetched_at
                .is_some_and(|at| at.elapsed() < REUSE_WINDOW),
            "the window must be restarted by the second fetch"
        );
    }
}
