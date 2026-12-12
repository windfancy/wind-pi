//! Turns a plan into per-turn state transitions.
//!
//! The plan itself is a plain domain type (`wind_pi_base::plan::Plan`); the
//! driver is the piece that was missing — it advances nodes at turn boundaries
//! and reports each change through an injected port, so the loop never touches
//! a session directly and the layering test stays green.
//!
//! Two traits live here rather than in kern: they are host injection points,
//! not plugin faces. Kernel depends only on serde_json and must not see `Plan`,
//! `Acceptance` or `VerifyEvidence`.

use std::sync::Arc;

use anyhow::{Result, bail};
use wind_pi_base::plan::{NodeKind, NodeStatus, Plan};
use wind_pi_base::types::StopReason;

use crate::verifier::VerifierPort;

/// The host-side store for plan state. Implemented in the root crate by
/// bridging to `SessionManager`; tests use an in-memory fake.
pub trait PlanDriverPort: Send + Sync {
    /// Rebuild the current plan from the authoritative session entries.
    fn snapshot(&self) -> Option<Result<Plan, String>>;
    /// Persist one node after it changed. The host implementation must also
    /// surface `take_fork_notice()` so a concurrent fork cannot silently move
    /// the plan to another session.
    fn record(&self, plan: &Plan, node_id: &str) -> Result<(), String>;
    /// Persist a quantified verdict for a finished run.
    fn record_verdict(&self, verdict: &wind_pi_base::plan::PlanVerdict) -> Result<(), String>;
    /// Persist the terminal goal outcome.
    fn record_goal_outcome(&self, outcome: &wind_pi_base::plan::GoalOutcome) -> Result<(), String>;
}

/// A generic host bridge: the assembler supplies closures that capture its
/// session handle. This keeps the storage concern in the host while the trait
/// and the driver stay in the feature layer — no duplicate bridge per front
/// end, and feat never names `SessionManager`.
type SnapshotFn = Box<dyn Fn() -> Option<Result<Plan, String>> + Send + Sync>;
type RecordFn = Box<dyn Fn(&Plan, &str) -> Result<(), String> + Send + Sync>;
type VerdictFn = Box<dyn Fn(&wind_pi_base::plan::PlanVerdict) -> Result<(), String> + Send + Sync>;
type OutcomeFn = Box<dyn Fn(&wind_pi_base::plan::GoalOutcome) -> Result<(), String> + Send + Sync>;

pub struct DelegatePlanDriver {
    snapshot_fn: SnapshotFn,
    record_fn: RecordFn,
    verdict_fn: VerdictFn,
    outcome_fn: OutcomeFn,
}

impl DelegatePlanDriver {
    pub fn new(
        snapshot_fn: impl Fn() -> Option<Result<Plan, String>> + Send + Sync + 'static,
        record_fn: impl Fn(&Plan, &str) -> Result<(), String> + Send + Sync + 'static,
        verdict_fn: impl Fn(&wind_pi_base::plan::PlanVerdict) -> Result<(), String>
        + Send
        + Sync
        + 'static,
        outcome_fn: impl Fn(&wind_pi_base::plan::GoalOutcome) -> Result<(), String>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            snapshot_fn: Box::new(snapshot_fn),
            record_fn: Box::new(record_fn),
            verdict_fn: Box::new(verdict_fn),
            outcome_fn: Box::new(outcome_fn),
        }
    }
}

impl PlanDriverPort for DelegatePlanDriver {
    fn snapshot(&self) -> Option<Result<Plan, String>> {
        (self.snapshot_fn)()
    }
    fn record(&self, plan: &Plan, node_id: &str) -> Result<(), String> {
        (self.record_fn)(plan, node_id)
    }
    fn record_verdict(&self, verdict: &wind_pi_base::plan::PlanVerdict) -> Result<(), String> {
        (self.verdict_fn)(verdict)
    }
    fn record_goal_outcome(&self, outcome: &wind_pi_base::plan::GoalOutcome) -> Result<(), String> {
        (self.outcome_fn)(outcome)
    }
}

/// One turn's facts, handed to the driver after tool results were written.
pub struct TurnOutcome<'a> {
    pub turn: usize,
    pub stop_reason: StopReason,
    pub tool_calls: usize,
    pub tool_errors: usize,
    pub assistant_text: &'a str,
    pub used_tokens: u64,
    pub elapsed_ms: u64,
}

/// What the loop should do after the driver consumed a turn.
#[derive(Debug, Clone, PartialEq)]
pub enum DriverDecision {
    /// Keep running turns; the plan has more ready nodes.
    Continue,
    /// Every node settled; the caller may now ask the goal loop to judge.
    AllDone {
        verdict: wind_pi_base::plan::PlanVerdict,
    },
    /// A high-risk step needs a human decision before continuing.
    NeedApproval {
        node_id: String,
        tool: String,
        risk: String,
    },
}

/// Drives plan nodes from turn boundaries without depending on session,
/// provider or tools: verification is injected as a `VerifierPort`.
pub struct PlanDriver {
    port: Arc<dyn PlanDriverPort>,
    verifier: Arc<dyn VerifierPort>,
    plan: Option<Plan>,
    started_ms: u64,
    tokens: u64,
}

impl PlanDriver {
    pub fn new(port: Arc<dyn PlanDriverPort>, verifier: Arc<dyn VerifierPort>) -> Self {
        let plan = match port.snapshot() {
            Some(Ok(plan)) => Some(plan),
            Some(Err(error)) => {
                eprintln!("wind-pi: warning: could not rebuild plan: {error}");
                None
            }
            None => None,
        };
        Self {
            port,
            verifier,
            plan,
            started_ms: now_millis(),
            tokens: 0,
        }
    }

    pub fn plan(&self) -> Option<&Plan> {
        self.plan.as_ref()
    }

    /// The text injected at the start of a turn, naming the current step and
    /// what will count as proof for a check. Empty when no step is ready.
    pub fn begin_turn(&mut self) -> String {
        let Some(plan) = self.plan.as_mut() else {
            return String::new();
        };
        let Some(node) = plan.next_ready().cloned() else {
            return String::new();
        };
        plan.start(&node.id);
        let _ = self.port.record(plan, &node.id);
        let hint = node
            .tool_hint
            .as_deref()
            .map(|hint| format!(" Suggested tool: {hint}."))
            .unwrap_or_default();
        let proof = match &node.acceptance {
            Some(_) => {
                " This step is verified objectively; a claim alone is not enough.".to_string()
            }
            None => String::new(),
        };
        format!(
            "Current plan step '{}': {}.{hint}{proof} Work on this step and say when it is done.",
            node.id, node.title
        )
    }

    /// Consumes one turn and advances node states.
    pub async fn end_turn(&mut self, outcome: TurnOutcome<'_>) -> Result<DriverDecision> {
        self.tokens = self.tokens.saturating_add(outcome.used_tokens);
        let Some(plan) = self.plan.as_mut() else {
            bail!("no plan to advance");
        };
        let running = plan
            .nodes
            .iter()
            .find(|node| node.status == NodeStatus::Running)
            .map(|node| node.id.clone());

        if let Some(id) = running {
            let kind = plan
                .node(&id)
                .map(|node| node.kind)
                .unwrap_or(NodeKind::Step);
            if kind == NodeKind::Check {
                let acceptance = plan
                    .node(&id)
                    .and_then(|node| node.acceptance.clone())
                    .unwrap_or_else(no_acceptance_fallback);
                let evidence = self
                    .verifier
                    .verify(&acceptance)
                    .await
                    .map_err(|error| anyhow::anyhow!(error))?;
                let node = plan.node_mut(&id).expect("node exists");
                node.verdict = Some(evidence.clone());
                node.finished_at_ms = Some(now_millis());
                if evidence.passed {
                    plan.complete(&id, "check passed");
                } else {
                    plan.fail(&id, format!("check failed: {}", evidence.detail));
                }
            } else if outcome.tool_errors > 0
                || matches!(outcome.stop_reason, StopReason::Error | StopReason::Aborted)
            {
                plan.fail(&id, format!("step failed: {}", outcome.assistant_text));
            } else {
                plan.complete(&id, summary(outcome.assistant_text));
            }
            let _ = self.port.record(plan, &id);
        }

        if plan
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::Blocked)
        {
            // A blocked node is expressed by the caller through the approval
            // channel; the driver surfaces the first one for the loop to gate.
            if let Some(node) = plan.nodes.iter().find(|n| n.status == NodeStatus::Blocked) {
                return Ok(DriverDecision::NeedApproval {
                    node_id: node.id.clone(),
                    tool: node.tool_hint.clone().unwrap_or_default(),
                    risk: "high".to_string(),
                });
            }
        }

        if plan.next_ready().is_none() {
            let verdict = self.verdict();
            let _ = self.port.record_verdict(&verdict);
            return Ok(DriverDecision::AllDone { verdict });
        }
        Ok(DriverDecision::Continue)
    }

    /// Adopts a replacement plan after a replan, resetting run statistics for
    /// the new revision while keeping the run-level token counter cumulative.
    pub fn adopt(&mut self, plan: Plan) {
        self.plan = Some(plan);
        self.started_ms = now_millis();
    }

    fn verdict(&self) -> wind_pi_base::plan::PlanVerdict {
        use wind_pi_base::plan::NodeStatus as S;
        let plan = self.plan.as_ref();
        let (total, done, skipped, failed, attempts, checks, passed) = match plan {
            Some(plan) => (
                plan.nodes.len(),
                plan.nodes.iter().filter(|n| n.status == S::Done).count(),
                plan.nodes.iter().filter(|n| n.status == S::Skipped).count(),
                plan.nodes.iter().filter(|n| n.status == S::Failed).count(),
                plan.nodes.iter().map(|n| n.attempt).sum(),
                plan.goal_criteria.len(),
                plan.goal_criteria
                    .iter()
                    .filter(|c| c.verdict.as_ref().is_some_and(|v| v.passed))
                    .count(),
            ),
            None => (0, 0, 0, 0, 0, 0, 0),
        };
        wind_pi_base::plan::PlanVerdict {
            objective: plan.map(|p| p.objective.clone()).unwrap_or_default(),
            total,
            done,
            skipped,
            failed,
            passed_checks: passed,
            total_checks: checks,
            total_attempts: attempts,
            elapsed_ms: now_millis().saturating_sub(self.started_ms),
            tokens: self.tokens,
        }
    }
}

fn summary(text: &str) -> String {
    let first = text.lines().next().unwrap_or("done").trim();
    if first.chars().count() <= 60 {
        first.to_string()
    } else {
        format!("{}...", first.chars().take(60).collect::<String>())
    }
}

fn now_millis() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A check node without an acceptance is rejected by planner validation; this
/// fallback keeps the driver total if a hand-built plan slips through.
pub(crate) fn no_acceptance_fallback() -> wind_pi_base::plan::Acceptance {
    wind_pi_base::plan::Acceptance::Deferred
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use wind_pi_base::plan::{Acceptance, NodeKind, NodeStatus, PlanNode, VerifyEvidence};

    fn node(id: &str, kind: NodeKind) -> PlanNode {
        PlanNode {
            id: id.to_string(),
            title: format!("step {id}"),
            kind,
            status: NodeStatus::Pending,
            attempt: 0,
            max_attempts: 2,
            depends_on: Vec::new(),
            tool_hint: None,
            blocked: None,
            result: None,
            acceptance: None,
            verdict: None,
            started_at_ms: None,
            finished_at_ms: None,
        }
    }

    struct FakePort {
        plan: Mutex<Option<Plan>>,
        records: Mutex<Vec<String>>,
    }

    impl PlanDriverPort for FakePort {
        fn snapshot(&self) -> Option<Result<Plan, String>> {
            self.plan.lock().unwrap().clone().map(Ok)
        }
        fn record(&self, plan: &Plan, node_id: &str) -> Result<(), String> {
            *self.plan.lock().unwrap() = Some(plan.clone());
            self.records.lock().unwrap().push(node_id.to_string());
            Ok(())
        }
        fn record_verdict(&self, _verdict: &wind_pi_base::plan::PlanVerdict) -> Result<(), String> {
            Ok(())
        }
        fn record_goal_outcome(
            &self,
            _outcome: &wind_pi_base::plan::GoalOutcome,
        ) -> Result<(), String> {
            Ok(())
        }
    }

    struct PassingVerifier;
    impl VerifierPort for PassingVerifier {
        fn verify<'a>(&'a self, _a: &'a Acceptance) -> crate::verifier::VerifyFuture<'a> {
            Box::pin(async {
                Ok(VerifyEvidence {
                    passed: true,
                    detail: "ok".into(),
                    exit_code: Some(0),
                    elapsed_ms: 0,
                })
            })
        }
    }

    fn outcome(stop: StopReason, tools: usize) -> TurnOutcome<'static> {
        TurnOutcome {
            turn: 0,
            stop_reason: stop,
            tool_calls: tools,
            tool_errors: 0,
            assistant_text: "did the work",
            used_tokens: 10,
            elapsed_ms: 0,
        }
    }

    #[tokio::test]
    async fn a_step_turn_completes_the_running_node() {
        let plan = Plan::new("o", vec![node("a", NodeKind::Step)]);
        let port = Arc::new(FakePort {
            plan: Mutex::new(Some(plan)),
            records: Mutex::new(Vec::new()),
        });
        let mut driver = PlanDriver::new(port.clone(), Arc::new(PassingVerifier));
        let note = driver.begin_turn();
        assert!(note.contains("step 'a'"), "{note}");
        let decision = driver.end_turn(outcome(StopReason::Stop, 1)).await.unwrap();
        match decision {
            DriverDecision::AllDone { verdict } => assert_eq!(verdict.total, 1),
            other => panic!("expected AllDone, got {other:?}"),
        }
        assert_eq!(
            port.records.lock().unwrap().len(),
            2,
            "start and complete recorded"
        );
    }

    #[tokio::test]
    async fn a_check_uses_objective_evidence() {
        let mut check = node("c", NodeKind::Check);
        check.acceptance = Some(Acceptance::Artifact {
            path: "x".into(),
            min_bytes: None,
        });
        let plan = Plan::new("o", vec![check]);
        let port = Arc::new(FakePort {
            plan: Mutex::new(Some(plan)),
            records: Mutex::new(Vec::new()),
        });
        let mut driver = PlanDriver::new(port, Arc::new(PassingVerifier));
        driver.begin_turn();
        let _ = driver.end_turn(outcome(StopReason::Stop, 0)).await.unwrap();
        assert!(driver.plan().unwrap().node("c").unwrap().verdict.is_some());
        assert_eq!(
            driver.plan().unwrap().node("c").unwrap().status,
            NodeStatus::Done
        );
    }
}
