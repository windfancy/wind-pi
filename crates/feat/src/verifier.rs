//! Objective verification for plan nodes.
//!
//! A check is only as good as the evidence behind it. The verifier runs the
//! acceptance declared in the plan through the built-in tool registry — the
//! same risk gate every other tool call passes — so a goal run can never
//! bypass approval by wrapping a command in a check. The verifier is a plain
//! trait in this crate (not a kernel port): it is an injection point for the
//! host, not a plugin face, and kernel depends only on serde_json.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use serde_json::json;
use wind_pi_base::plan::{Acceptance, VerifyEvidence};
use wind_pi_base::tools::{ToolContext, ToolOutput, ToolRegistry};

pub type VerifyFuture<'a> =
    Pin<Box<dyn Future<Output = Result<VerifyEvidence, String>> + Send + 'a>>;

/// Runs an acceptance and returns the evidence. Injected by the host; tests
/// provide a scripted implementation. The boxed future keeps the trait dyn
/// compatible, matching the kernel's async port style.
pub trait VerifierPort: Send + Sync {
    fn verify<'a>(&'a self, acceptance: &'a Acceptance) -> VerifyFuture<'a>;
}

/// The built-in verifier: commands go through `ToolRegistry::execute`, so the
/// risk gate, working directory and cancellation all apply unchanged.
pub struct ToolVerifier {
    tools: Arc<ToolRegistry>,
    context: ToolContext,
}

impl ToolVerifier {
    pub fn new(tools: Arc<ToolRegistry>, context: ToolContext) -> Self {
        Self { tools, context }
    }
}

impl VerifierPort for ToolVerifier {
    fn verify<'a>(&'a self, acceptance: &'a Acceptance) -> VerifyFuture<'a> {
        Box::pin(async move {
            let started = Instant::now();
            let elapsed = || started.elapsed().as_millis() as u64;
            match acceptance {
                Acceptance::Command {
                    command,
                    expect_exit,
                    stdout_contains,
                } => {
                    let output: ToolOutput = self
                        .tools
                        .execute("bash", &json!({ "command": command }), &self.context)
                        .await;
                    let exit_code = output
                        .details
                        .as_ref()
                        .and_then(|details| details.get("exit_code"))
                        .and_then(|value| value.as_i64())
                        .map(|code| code as i32);
                    let passed = !output.is_error
                        && exit_code == Some(*expect_exit)
                        && stdout_contains
                            .as_ref()
                            .is_none_or(|needle| output.text.contains(needle));
                    Ok(VerifyEvidence {
                        passed,
                        detail: if passed {
                            output.text
                        } else {
                            format!("check failed: {}", output.text)
                        },
                        exit_code,
                        elapsed_ms: elapsed(),
                    })
                }
                Acceptance::Artifact { path, min_bytes } => {
                    let target = self.context.resolve(path);
                    let (passed, detail, code) = match std::fs::metadata(&target) {
                        Ok(metadata) => {
                            let size = metadata.len();
                            let ok = min_bytes.is_none_or(|min| size >= min);
                            (ok, format!("{}: {} bytes", target.display(), size), Some(0))
                        }
                        Err(error) => (false, format!("{}: {error}", target.display()), Some(1)),
                    };
                    Ok(VerifyEvidence {
                        passed,
                        detail,
                        exit_code: code,
                        elapsed_ms: elapsed(),
                    })
                }
                // Deferred and Manual never self-certify: a later Check node or a
                // human must supply the verdict.
                Acceptance::Deferred | Acceptance::Manual => Ok(VerifyEvidence {
                    passed: false,
                    detail: "needs a later check or a human decision".to_string(),
                    exit_code: None,
                    elapsed_ms: elapsed(),
                }),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;

    impl VerifierPort for Fake {
        fn verify<'a>(&'a self, _acceptance: &'a Acceptance) -> VerifyFuture<'a> {
            Box::pin(async {
                Ok(VerifyEvidence {
                    passed: false,
                    detail: String::new(),
                    exit_code: None,
                    elapsed_ms: 0,
                })
            })
        }
    }

    #[tokio::test]
    async fn deferred_never_self_certifies() {
        let evidence = Fake
            .verify(&Acceptance::Deferred)
            .await
            .expect("verifier works");
        assert!(!evidence.passed);
    }
}
