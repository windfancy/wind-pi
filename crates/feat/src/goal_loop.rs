//! The goal loop: judge whether the objective is met and, if not, ask the
//! planner for a different method.
//!
//! This is the piece that turns a plan runner into a goal-driven agent. It is
//! deliberately a plain struct in the feature layer: it owns the decision
//! policy (achieved / unreachable / replan) but delegates both the replan
//! request and the state storage to injection points. `PlannerPort::replan` is
//! reused from the kernel — it already exists and already has a WIT face.

use std::sync::Arc;

use anyhow::Result;
use wind_pi_base::plan::{GoalCriterion, GoalOutcome, Plan, ReplanFeedback};
use wind_pi_kern::ports::planner::PlannerPort;

use crate::plan_driver::PlanDriverPort;
use crate::verifier::VerifierPort;

/// What the loop decided after one run settled.
#[derive(Debug, Clone, PartialEq)]
pub enum GoalDecision {
    Continue,
    Replan { feedback: ReplanFeedback },
    Finish { outcome: GoalOutcome },
}

pub struct GoalLoop {
    planner: Arc<dyn PlannerPort>,
    driver: Arc<dyn PlanDriverPort>,
    verifier: Arc<dyn VerifierPort>,
    max_revisions: u32,
    enabled: bool,
    /// The raw JSON of the current plan, fed back to the replanner.
    previous: String,
    /// The original analysis, kept so a replanned plan can rebuild the same
    /// criteria. `parse_plan` never carries `analysis`, so without this a
    /// replan would produce a plan with no definition of done.
    analysis: Option<wind_pi_base::plan::ObjectiveAnalysis>,
    /// Criterion ids that were unmet on the previous evaluation, for progress
    /// detection.
    last_unmet: Vec<String>,
}

impl GoalLoop {
    pub fn new(
        planner: Arc<dyn PlannerPort>,
        driver: Arc<dyn PlanDriverPort>,
        verifier: Arc<dyn VerifierPort>,
        max_revisions: u32,
        enabled: bool,
    ) -> Self {
        Self {
            planner,
            driver,
            verifier,
            max_revisions,
            enabled,
            previous: String::new(),
            analysis: None,
            last_unmet: Vec::new(),
        }
    }

    /// Runs the objective check for every goal criterion that lacks a passing
    /// verdict, writing the evidence back onto the plan. This is the missing
    /// link between "a check produced evidence" and "the goal can be judged":
    /// goal judgement reads `goal_criteria[].verdict`, which only this method
    /// fills. Deferred and Manual criteria are left unproven on purpose.
    pub async fn verify_criteria(&self, plan: &mut Plan) {
        for criterion in &mut plan.goal_criteria {
            if matches!(
                criterion.acceptance,
                wind_pi_base::plan::Acceptance::Deferred | wind_pi_base::plan::Acceptance::Manual
            ) {
                continue;
            }
            match self.verifier.verify(&criterion.acceptance).await {
                Ok(evidence) => criterion.verdict = Some(evidence),
                Err(error) => {
                    criterion.verdict = Some(wind_pi_base::plan::VerifyEvidence {
                        passed: false,
                        detail: format!("verifier error: {error}"),
                        exit_code: None,
                        elapsed_ms: 0,
                    });
                }
            }
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Seeds the replanner with the current plan text. Called once when the
    /// plan is created or adopted.
    pub fn seed(&mut self, plan: &Plan) {
        self.previous = serde_json::to_string(plan).unwrap_or_default();
        if plan.analysis.is_some() {
            self.analysis = plan.analysis.clone();
        }
        self.last_unmet.clear();
    }

    /// Judges the outcome of a settled run.
    ///
    /// `budget_spent` is the wind-down flag from the loop: a plan can never be
    /// re-planned once the turn/token budget is gone, because the new plan
    /// would have no tools left to execute it.
    pub fn evaluate(&mut self, plan: &Plan, budget_spent: bool) -> GoalDecision {
        if !self.enabled {
            return GoalDecision::Continue;
        }
        // Without a definition of done there is no goal to have achieved.
        if plan.goal_criteria.is_empty() {
            return GoalDecision::Finish {
                outcome: GoalOutcome::Unreachable {
                    reason: "plan has no definition of done".to_string(),
                },
            };
        }
        if plan.goal_achieved() {
            return GoalDecision::Finish {
                outcome: GoalOutcome::Achieved,
            };
        }
        if budget_spent {
            return GoalDecision::Finish {
                outcome: GoalOutcome::BudgetExhausted {
                    reason: "turn or token budget spent; no replan in wind-down".to_string(),
                },
            };
        }
        // A criterion that is only prose can never be proven, so replanning
        // cannot help: fail honestly instead of burning revisions.
        let only_prose = plan.goal_criteria.iter().all(|criterion| {
            !criterion.is_required
                || matches!(
                    criterion.acceptance,
                    wind_pi_base::plan::Acceptance::Deferred
                        | wind_pi_base::plan::Acceptance::Manual
                )
        });
        if only_prose {
            return GoalDecision::Finish {
                outcome: GoalOutcome::Unreachable {
                    reason: "no criterion can be verified objectively (analysis gave prose only)"
                        .to_string(),
                },
            };
        }
        if plan.revision >= self.max_revisions {
            return GoalDecision::Finish {
                outcome: GoalOutcome::BudgetExhausted {
                    reason: format!(
                        "revision {} reached limit {}",
                        plan.revision, self.max_revisions
                    ),
                },
            };
        }

        let unmet: Vec<String> = plan
            .goal_criteria
            .iter()
            .filter(|criterion| {
                criterion.is_required
                    && !criterion
                        .verdict
                        .as_ref()
                        .is_some_and(|evidence| evidence.passed)
            })
            .map(|criterion| criterion.id.clone())
            .collect();
        if unmet == self.last_unmet && !unmet.is_empty() {
            return GoalDecision::Finish {
                outcome: GoalOutcome::Unreachable {
                    reason: "no progress across replans: the same criteria remain unmet"
                        .to_string(),
                },
            };
        }

        // Record what we are about to ask for, so a second evaluation with the
        // same unmet set is recognised as no progress even before replan runs.
        self.last_unmet = unmet.clone();
        GoalDecision::Replan {
            feedback: ReplanFeedback {
                objective: plan.objective.clone(), // fixed: only the method may change
                revision: plan.revision,
                unmet,
                evidence: plan
                    .goal_criteria
                    .iter()
                    .filter_map(|criterion| criterion.verdict.clone())
                    .collect(),
                tried: plan
                    .nodes
                    .iter()
                    .filter_map(|node| node.result.clone())
                    .collect(),
            },
        }
    }

    /// Asks the planner for a different method, validates the reply with the
    /// same strict parser, and bumps the revision. The objective is forced back
    /// to the original if a model tries to drift it.
    pub async fn replan(&mut self, feedback: &ReplanFeedback) -> Result<Plan> {
        let text = self
            .planner
            .replan(&self.previous, &serde_json::to_string(feedback)?)
            .await
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut plan = crate::planner::parse_plan(&text, &feedback.objective)?;
        plan.revision = feedback.revision + 1;
        // `parse_plan` never carries the analysis, so rebuild the same goal
        // criteria from the saved analysis. Without this a replanned plan would
        // have no definition of done and the next evaluation would give up.
        if let Some(analysis) = &self.analysis {
            plan.goal_criteria = criteria_from(analysis);
            plan.analysis = Some(analysis.clone());
        }
        // Force the objective back: replan may change the method, never the goal.
        plan.objective = feedback.objective.clone();
        self.previous = serde_json::to_string(&plan).unwrap_or_default();
        self.last_unmet = feedback.unmet.clone();
        Ok(plan)
    }

    /// Persists a terminal outcome.
    pub fn persist(&self, outcome: &GoalOutcome) {
        self.driver.record_goal_outcome(outcome).ok();
    }
}

/// Builds criteria from an analysis. Structured `criteria` (each carrying an
/// objective acceptance) win; a model that only gave prose conditions gets
/// `Deferred` and those criteria can never self-certify, so the goal run will
/// honestly report `Unreachable` instead of claiming success.
pub fn criteria_from(analysis: &wind_pi_base::plan::ObjectiveAnalysis) -> Vec<GoalCriterion> {
    if !analysis.criteria.is_empty() {
        return analysis
            .criteria
            .iter()
            .enumerate()
            .map(|(index, spec)| GoalCriterion {
                id: format!("done-{}", index + 1),
                text: spec.text.clone(),
                acceptance: spec
                    .acceptance
                    .clone()
                    .unwrap_or(wind_pi_base::plan::Acceptance::Deferred),
                is_required: true,
                verdict: None,
            })
            .collect();
    }
    analysis
        .definition_of_done
        .iter()
        .enumerate()
        .map(|(index, text)| GoalCriterion {
            id: format!("done-{}", index + 1),
            text: text.clone(),
            acceptance: wind_pi_base::plan::Acceptance::Deferred,
            is_required: true,
            verdict: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan_driver::PlanDriverPort;
    use std::sync::Mutex;
    use wind_pi_base::plan::PlanVerdict;
    use wind_pi_base::plan::{Acceptance, NodeStatus, PlanNode, VerifyEvidence};
    use wind_pi_kern::ports::planner::{Objective, PlanFuture};

    struct FakePlanner {
        reply: String,
        calls: Mutex<usize>,
    }
    impl PlannerPort for FakePlanner {
        fn plan<'a>(&'a self, _o: &'a Objective) -> PlanFuture<'a> {
            let text = self.reply.clone();
            Box::pin(async move { Ok(text) })
        }
        fn replan<'a>(&'a self, _prev: &'a str, _fb: &'a str) -> PlanFuture<'a> {
            *self.calls.lock().unwrap() += 1;
            let text = self.reply.clone();
            Box::pin(async move { Ok(text) })
        }
    }

    struct FakeVerifier;
    impl crate::verifier::VerifierPort for FakeVerifier {
        fn verify<'a>(&'a self, _a: &Acceptance) -> crate::verifier::VerifyFuture<'a> {
            Box::pin(async {
                Ok(wind_pi_base::plan::VerifyEvidence {
                    passed: false,
                    detail: String::new(),
                    exit_code: None,
                    elapsed_ms: 0,
                })
            })
        }
    }

    fn goal_loop(calls: usize, max: u32) -> GoalLoop {
        GoalLoop::new(
            Arc::new(FakePlanner {
                reply: String::new(),
                calls: Mutex::new(calls),
            }),
            Arc::new(FakeDriver),
            Arc::new(FakeVerifier),
            max,
            true,
        )
    }

    struct FakeDriver;
    impl PlanDriverPort for FakeDriver {
        fn snapshot(&self) -> Option<Result<Plan, String>> {
            None
        }
        fn record(&self, _p: &Plan, _n: &str) -> Result<(), String> {
            Ok(())
        }
        fn record_verdict(&self, _v: &PlanVerdict) -> Result<(), String> {
            Ok(())
        }
        fn record_goal_outcome(&self, _o: &GoalOutcome) -> Result<(), String> {
            Ok(())
        }
    }

    /// A verifier that always reports success, proving the wiring from check
    /// to verdict, not the command itself.
    struct PassingVerifier;
    impl crate::verifier::VerifierPort for PassingVerifier {
        fn verify<'a>(&'a self, _a: &Acceptance) -> crate::verifier::VerifyFuture<'a> {
            Box::pin(async {
                Ok(wind_pi_base::plan::VerifyEvidence {
                    passed: true,
                    detail: "ok".into(),
                    exit_code: Some(0),
                    elapsed_ms: 0,
                })
            })
        }
    }

    fn criterion_with(id: &str, acceptance: Acceptance) -> GoalCriterion {
        GoalCriterion {
            id: id.to_string(),
            text: id.to_string(),
            acceptance,
            is_required: true,
            verdict: None,
        }
    }

    fn criterion(id: &str, passed: bool) -> GoalCriterion {
        GoalCriterion {
            id: id.to_string(),
            text: id.to_string(),
            acceptance: Acceptance::Deferred,
            is_required: true,
            verdict: Some(VerifyEvidence {
                passed,
                detail: String::new(),
                exit_code: None,
                elapsed_ms: 0,
            }),
        }
    }

    #[tokio::test]
    async fn verify_criteria_fills_objective_evidence_then_achieves() {
        // The end-to-end link under test: a criterion with a real acceptance
        // gets its verdict written by verify_criteria, and evaluate then reads
        // it as Achieved. Before the fix this never happened.
        let plan = Plan::new("o", vec![node()]).with_criterion(criterion_with(
            "done-1",
            Acceptance::Artifact {
                path: "out".into(),
                min_bytes: None,
            },
        ));
        let mut loop_ = GoalLoop::new(
            Arc::new(FakePlanner {
                reply: String::new(),
                calls: Mutex::new(0),
            }),
            Arc::new(FakeDriver),
            Arc::new(PassingVerifier),
            2,
            true,
        );
        let mut plan = plan;
        assert!(!plan.goal_achieved(), "no verdict yet");
        loop_.verify_criteria(&mut plan).await;
        assert!(plan.goal_achieved(), "evidence written, goal met");
        assert_eq!(
            loop_.evaluate(&plan, false),
            GoalDecision::Finish {
                outcome: GoalOutcome::Achieved
            }
        );
    }

    #[tokio::test]
    async fn replan_keeps_the_saved_analysis_so_criteria_survive() {
        // parse_plan never carries analysis; the replanned plan must still get
        // the same criteria back, or the next evaluation would see no
        // definition of done and give up.
        let reply = r#"{"nodes":[{"id":"b","title":"do b"}]}"#.to_string();
        let analysis = wind_pi_base::plan::ObjectiveAnalysis {
            definition_of_done: vec!["done".into()],
            criteria: vec![wind_pi_base::plan::CriterionSpec {
                text: "done".into(),
                acceptance: Some(Acceptance::Artifact {
                    path: "out".into(),
                    min_bytes: None,
                }),
            }],
            ..Default::default()
        };
        let mut loop_ = GoalLoop::new(
            Arc::new(FakePlanner {
                reply,
                calls: Mutex::new(0),
            }),
            Arc::new(FakeDriver),
            Arc::new(FakeVerifier),
            2,
            true,
        );
        let seeded = Plan::new("o", vec![node()]);
        let seeded = Plan {
            analysis: Some(analysis),
            ..seeded
        };
        loop_.seed(&seeded);
        let feedback = ReplanFeedback {
            objective: "o".into(),
            revision: 0,
            unmet: vec!["done-1".into()],
            evidence: Vec::new(),
            tried: Vec::new(),
        };
        let replanned = loop_.replan(&feedback).await.expect("replan works");
        assert_eq!(replanned.revision, 1);
        assert_eq!(
            replanned.goal_criteria.len(),
            1,
            "criteria rebuilt from saved analysis"
        );
        assert!(replanned.analysis.is_some());
    }

    #[test]
    fn deferred_criteria_never_self_certify() {
        let plan = Plan::new("o", vec![node()])
            .with_criterion(criterion_with("done-1", Acceptance::Deferred));
        assert!(!plan.goal_achieved());
    }

    #[test]
    fn structured_criteria_win_over_prose() {
        use wind_pi_base::plan::{CriterionSpec, ObjectiveAnalysis};
        let analysis = ObjectiveAnalysis {
            definition_of_done: vec!["tests pass".into()],
            criteria: vec![CriterionSpec {
                text: "tests pass".into(),
                acceptance: Some(Acceptance::Command {
                    command: "cargo test".into(),
                    expect_exit: 0,
                    stdout_contains: None,
                }),
            }],
            ..Default::default()
        };
        let criteria = criteria_from(&analysis);
        assert_eq!(criteria.len(), 1);
        assert!(matches!(criteria[0].acceptance, Acceptance::Command { .. }));
    }

    fn node() -> PlanNode {
        PlanNode {
            id: "a".into(),
            title: "A".into(),
            kind: wind_pi_base::plan::NodeKind::Step,
            status: NodeStatus::Done,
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

    #[test]
    fn all_passing_criteria_achieve_the_goal() {
        let mut loop_ = goal_loop(0, 2);
        let plan = Plan::new("o", vec![node()]).with_criterion(criterion("a", true));
        assert_eq!(
            loop_.evaluate(&plan, false),
            GoalDecision::Finish {
                outcome: GoalOutcome::Achieved
            }
        );
    }

    #[test]
    fn budget_spent_never_replans() {
        let mut loop_ = goal_loop(0, 2);
        let plan = Plan::new("o", vec![node()]).with_criterion(criterion("a", false));
        match loop_.evaluate(&plan, true) {
            GoalDecision::Finish {
                outcome: GoalOutcome::BudgetExhausted { .. },
            } => {}
            other => panic!("expected BudgetExhausted, got {other:?}"),
        }
    }

    #[test]
    fn same_unmet_twice_is_unreachable() {
        let mut loop_ = goal_loop(0, 3);
        // A verifiable (non-prose) criterion so only_prose does not short-circuit
        // before the no-progress logic runs.
        let plan = Plan::new("o", vec![node()]).with_criterion(GoalCriterion {
            id: "a".into(),
            text: "a".into(),
            acceptance: Acceptance::Artifact {
                path: "out".into(),
                min_bytes: None,
            },
            is_required: true,
            verdict: Some(VerifyEvidence {
                passed: false,
                detail: String::new(),
                exit_code: None,
                elapsed_ms: 0,
            }),
        });
        if let GoalDecision::Replan { feedback } = loop_.evaluate(&plan, false) {
            assert_eq!(feedback.unmet, vec!["a".to_string()]);
        } else {
            panic!("first evaluation should replan");
        }
        assert_eq!(
            loop_.evaluate(&plan, false),
            GoalDecision::Finish {
                outcome: GoalOutcome::Unreachable {
                    reason: "no progress across replans: the same criteria remain unmet".into()
                }
            }
        );
    }

    #[test]
    fn prose_only_fails_fast_without_replanning() {
        let mut loop_ = goal_loop(0, 3);
        let plan =
            Plan::new("o", vec![node()]).with_criterion(criterion_with("a", Acceptance::Deferred));
        match loop_.evaluate(&plan, false) {
            GoalDecision::Finish {
                outcome: GoalOutcome::Unreachable { .. },
            } => {}
            other => panic!("prose-only should fail fast, got {other:?}"),
        }
    }
}
