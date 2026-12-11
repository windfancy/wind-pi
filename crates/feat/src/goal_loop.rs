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
    max_revisions: u32,
    enabled: bool,
    /// The raw JSON of the current plan, fed back to the replanner.
    previous: String,
    /// Criterion ids that were unmet on the previous evaluation, for progress
    /// detection.
    last_unmet: Vec<String>,
}

impl GoalLoop {
    pub fn new(
        planner: Arc<dyn PlannerPort>,
        driver: Arc<dyn PlanDriverPort>,
        max_revisions: u32,
        enabled: bool,
    ) -> Self {
        Self {
            planner,
            driver,
            max_revisions,
            enabled,
            previous: String::new(),
            last_unmet: Vec::new(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Seeds the replanner with the current plan text. Called once when the
    /// plan is created or adopted.
    pub fn seed(&mut self, plan: &Plan) {
        self.previous = serde_json::to_string(plan).unwrap_or_default();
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
        if plan.revision >= self.max_revisions {
            return GoalDecision::Finish {
                outcome: GoalOutcome::BudgetExhausted {
                    reason: format!("revision {} reached limit {}", plan.revision, self.max_revisions),
                },
            };
        }

        let unmet: Vec<String> = plan
            .goal_criteria
            .iter()
            .filter(|criterion| {
                criterion.is_required
                    && !criterion.verdict.as_ref().is_some_and(|evidence| evidence.passed)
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
    pub async fn replan(&mut self, feedback: &ReplanFeedback, plan_mutator: impl FnOnce(Plan) -> Plan) -> Result<Plan> {
        let text = self
            .planner
            .replan(&self.previous, &serde_json::to_string(feedback)?)
            .await
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut plan = crate::planner::parse_plan(&text, &feedback.objective)?;
        plan.revision = feedback.revision + 1;
        plan = plan_mutator(plan);
        // Force the objective back: replan may change the method, never the goal.
        plan.objective = feedback.objective.clone();
        self.previous = serde_json::to_string(&plan).unwrap_or_default();
        self.last_unmet = feedback.unmet.clone();
        Ok(plan)
    }

    /// Persists a terminal outcome.
    pub fn persist(&self, outcome: &GoalOutcome) {
        self.driver
            .record_goal_outcome(outcome)
            .ok();
    }
}

/// Builds criteria from an analysis' definition of done. Each criterion needs
/// an objective acceptance; when the model only gave prose, Artifact/Deferred
/// is used and the criterion cannot self-certify.
pub fn criteria_from(analysis: &wind_pi_base::plan::ObjectiveAnalysis) -> Vec<GoalCriterion> {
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
    use wind_pi_base::plan::{Acceptance, NodeStatus, PlanNode, VerifyEvidence};
    use wind_pi_kern::ports::planner::{PlanFuture, Objective};
    use wind_pi_base::plan::PlanVerdict;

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

    struct FakeDriver;
    impl PlanDriverPort for FakeDriver {
        fn snapshot(&self) -> Option<Result<Plan, String>> { None }
        fn record(&self, _p: &Plan, _n: &str) -> Result<(), String> { Ok(()) }
        fn record_verdict(&self, _v: &PlanVerdict) -> Result<(), String> { Ok(()) }
        fn record_goal_outcome(&self, _o: &GoalOutcome) -> Result<(), String> { Ok(()) }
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

    fn node() -> PlanNode {
        PlanNode {
            id: "a".into(), title: "A".into(), kind: wind_pi_base::plan::NodeKind::Step,
            status: NodeStatus::Done, attempt: 0, max_attempts: 2, depends_on: Vec::new(),
            tool_hint: None, blocked: None, result: None, acceptance: None, verdict: None,
            started_at_ms: None, finished_at_ms: None,
        }
    }

    #[test]
    fn all_passing_criteria_achieve_the_goal() {
        let mut loop_ = GoalLoop::new(Arc::new(FakePlanner { reply: String::new(), calls: Mutex::new(0) }), Arc::new(FakeDriver), 2, true);
        let plan = Plan::new("o", vec![node()]).with_criterion(criterion("a", true));
        assert_eq!(loop_.evaluate(&plan, false), GoalDecision::Finish { outcome: GoalOutcome::Achieved });
    }

    #[test]
    fn budget_spent_never_replans() {
        let mut loop_ = GoalLoop::new(Arc::new(FakePlanner { reply: String::new(), calls: Mutex::new(0) }), Arc::new(FakeDriver), 2, true);
        let plan = Plan::new("o", vec![node()]).with_criterion(criterion("a", false));
        match loop_.evaluate(&plan, true) {
            GoalDecision::Finish { outcome: GoalOutcome::BudgetExhausted { .. } } => {}
            other => panic!("expected BudgetExhausted, got {other:?}"),
        }
    }

    #[test]
    fn same_unmet_twice_is_unreachable() {
        let mut loop_ = GoalLoop::new(Arc::new(FakePlanner { reply: String::new(), calls: Mutex::new(0) }), Arc::new(FakeDriver), 3, true);
        let plan = Plan::new("o", vec![node()]).with_criterion(criterion("a", false));
        if let GoalDecision::Replan { feedback } = loop_.evaluate(&plan, false) {
            assert_eq!(feedback.unmet, vec!["a".to_string()]);
        } else {
            panic!("first evaluation should replan");
        }
        assert_eq!(loop_.evaluate(&plan, false), GoalDecision::Finish { outcome: GoalOutcome::Unreachable { reason: "no progress across replans: the same criteria remain unmet".into() } });
    }
}
