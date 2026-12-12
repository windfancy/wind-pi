//! A plan: the ordered steps one run intends to take, and where each stands.
//!
//! The plan is persisted as session entries, not as a side file: replaying the
//! entries rebuilds it, so `--resume` recovers "node 3 was running" instead of
//! guessing from the transcript. The nodes are steps of the same agent, not
//! sub-agents: they run one at a time, in order (see `docs/sessions.md`).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// What kind of step a node is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    /// Runs tools.
    Step,
    /// Waits for a human decision before the plan continues.
    Approval,
    /// Verifies something and fails when it does not hold.
    Check,
}

/// Where one node stands.
///
/// `Running` is what a crash leaves behind; on load the caller demotes it back
/// to `Ready`, because the step has to be redone (a half-finished tool call is
/// not resumable either — the loop drops those).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Pending,
    Ready,
    Running,
    Blocked,
    Done,
    Failed,
    Skipped,
}

impl NodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

/// How a node or the whole goal is verified: objective evidence first, the
/// model's own report is never enough on its own.
///
/// The command text is domain data written in the plan; running it is a
/// generic capability in the feature layer (through the built-in bash tool and
/// the shared risk gate), never an external program the host delegates to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Acceptance {
    /// Run a command and judge by exit code (and optional stdout substring).
    Command {
        command: String,
        #[serde(default = "default_exit")]
        expect_exit: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdout_contains: Option<String>,
    },
    /// An artifact must exist, optionally above a minimum size.
    Artifact {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_bytes: Option<u64>,
    },
    /// Left to a later Check node or to a human; this node does not self-certify.
    Deferred,
    /// Needs an explicit human decision.
    Manual,
}

fn default_exit() -> i32 {
    0
}

/// The evidence one verification produced, kept with the node so a replay
/// rebuilds not just "done" but "why it counts as done".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyEvidence {
    pub passed: bool,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default)]
    pub elapsed_ms: u64,
}

/// One done-condition the analyzer proposed, with the objective check that
/// proves it. `acceptance` is optional in the reply: a condition the model can
/// only state in prose falls back to `Deferred` and cannot self-certify.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriterionSpec {
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Acceptance>,
}

/// Structured goal analysis produced before decomposition, so that "what
/// counts as done" exists before any step is planned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ObjectiveAnalysis {
    #[serde(default)]
    pub restated: String,
    #[serde(default)]
    pub constraints: Vec<String>,
    #[serde(default)]
    #[serde(alias = "criteria_prose")]
    pub definition_of_done: Vec<String>,
    #[serde(default)]
    pub risks: Vec<String>,
    /// Done-conditions bound to an objective check. When non-empty these drive
    /// goal judgement; `definition_of_done` stays as human-readable prose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub criteria: Vec<CriterionSpec>,
}

/// One criterion derived from `definition_of_done` and bound to evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalCriterion {
    pub id: String,
    pub text: String,
    pub acceptance: Acceptance,
    /// A skipped or unverified required criterion counts as unmet, so a plan
    /// whose steps all settled can never be mistaken for an achieved goal.
    #[serde(default = "default_true")]
    pub is_required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerifyEvidence>,
}

fn default_true() -> bool {
    true
}

/// The feedback carried into `PlannerPort::replan`. The objective is fixed:
/// only the method may change, otherwise the goal drifts to fit the failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplanFeedback {
    pub objective: String,
    pub revision: u32,
    pub unmet: Vec<String>,
    #[serde(default)]
    pub evidence: Vec<VerifyEvidence>,
    #[serde(default)]
    pub tried: Vec<String>,
}

/// Why a goal run stopped. `Achieved` means every required criterion passed,
/// not merely that every node settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GoalOutcome {
    Achieved,
    Unreachable { reason: String },
    BudgetExhausted { reason: String },
    NeedHuman { reason: String },
}

/// Quantified summary of one plan run, persisted as a session entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanVerdict {
    pub objective: String,
    pub total: usize,
    pub done: usize,
    pub skipped: usize,
    pub failed: usize,
    pub passed_checks: usize,
    pub total_checks: usize,
    pub total_attempts: u32,
    pub elapsed_ms: u64,
    pub tokens: u64,
}

impl PlanVerdict {
    /// Share of steps that settled (done or skipped).
    pub fn completion_rate(&self) -> f64 {
        if self.total == 0 {
            return 1.0;
        }
        (self.done + self.skipped) as f64 / self.total as f64
    }

    /// Share of objective checks that passed.
    pub fn pass_rate(&self) -> f64 {
        if self.total_checks == 0 {
            return 1.0;
        }
        self.passed_checks as f64 / self.total_checks as f64
    }
}

/// The session-level state, derived from the nodes rather than stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Idle,
    Running,
    Blocked,
    Done,
    Failed,
}

/// What a blocked node is waiting for, kept whole so the panel can be rebuilt
/// after a restart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockedPayload {
    /// The tool whose call needs approval, when the block is a tool call.
    pub tool: String,
    pub risk: String,
    #[serde(default)]
    pub arguments: serde_json::Value,
    /// The question text, when the block is an `ask_question` instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
}

/// One step of a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanNode {
    pub id: String,
    pub title: String,
    pub kind: NodeKind,
    pub status: NodeStatus,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default = "default_attempts")]
    pub max_attempts: u32,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<BlockedPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    /// Objective check run for a Check node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Acceptance>,
    /// Evidence from the last check, replayed with the node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerifyEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<u64>,
}

fn default_attempts() -> u32 {
    2
}

/// A plan and where its nodes stand.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub objective: String,
    /// How many times the plan has been replaced; capped by the caller.
    #[serde(default)]
    pub revision: u32,
    pub nodes: Vec<PlanNode>,
    /// Structured analysis produced before decomposition, when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<ObjectiveAnalysis>,
    /// One criterion per `definition_of_done` item; all required ones must pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goal_criteria: Vec<GoalCriterion>,
}

impl Plan {
    pub fn new(objective: impl Into<String>, nodes: Vec<PlanNode>) -> Self {
        let mut plan = Self {
            objective: objective.into(),
            revision: 0,
            nodes,
            analysis: None,
            goal_criteria: Vec::new(),
        };
        plan.settle();
        plan
    }

    /// Adds a goal criterion, derived from the analysis' definition of done.
    pub fn with_criterion(mut self, criterion: GoalCriterion) -> Self {
        self.goal_criteria.push(criterion);
        self
    }

    /// True when every required criterion carries a passing verdict. An empty
    /// criteria set is not achieved — without a definition of done there is no
    /// goal to have met.
    pub fn goal_achieved(&self) -> bool {
        !self.goal_criteria.is_empty()
            && self.goal_criteria.iter().all(|criterion| {
                !criterion.is_required
                    || criterion
                        .verdict
                        .as_ref()
                        .is_some_and(|evidence| evidence.passed)
            })
    }

    pub fn node(&self, id: &str) -> Option<&PlanNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    /// The node with this id, for a caller replaying a change entry.
    pub fn node_mut(&mut self, id: &str) -> Option<&mut PlanNode> {
        self.nodes.iter_mut().find(|node| node.id == id)
    }

    /// Promotes every pending node whose dependencies settled to `Ready`.
    ///
    /// Deterministic on purpose: replaying the entries runs it too, so the
    /// stored statuses and the rebuilt ones agree.
    pub fn settle(&mut self) {
        let settled: HashSet<String> = self
            .nodes
            .iter()
            .filter(|node| matches!(node.status, NodeStatus::Done | NodeStatus::Skipped))
            .map(|node| node.id.clone())
            .collect();
        let promote: Vec<String> = self
            .nodes
            .iter()
            .filter(|node| {
                node.status == NodeStatus::Pending
                    && node
                        .depends_on
                        .iter()
                        .all(|dependency| settled.contains(dependency))
            })
            .map(|node| node.id.clone())
            .collect();
        for id in promote {
            if let Some(node) = self.node_mut(&id) {
                node.status = NodeStatus::Ready;
            }
        }
    }

    /// The next node to run: the first ready one, in plan order.
    pub fn next_ready(&self) -> Option<&PlanNode> {
        self.nodes
            .iter()
            .find(|node| node.status == NodeStatus::Ready)
    }

    pub fn start(&mut self, id: &str) {
        if let Some(node) = self.node_mut(id)
            && node.status == NodeStatus::Ready
        {
            node.status = NodeStatus::Running;
        }
    }

    pub fn complete(&mut self, id: &str, result: impl Into<String>) {
        if let Some(node) = self.node_mut(id) {
            node.status = NodeStatus::Done;
            node.blocked = None;
            node.result = Some(result.into());
        }
        self.settle();
    }

    /// Records a failure: retried while attempts remain, then skipped.
    ///
    /// Skipping rather than failing the whole plan is deliberate: one dead step
    /// should not throw away the work the others did.
    pub fn fail(&mut self, id: &str, reason: impl Into<String>) {
        let reason = reason.into();
        if let Some(node) = self.node_mut(id) {
            node.attempt += 1;
            node.result = Some(reason);
            node.status = if node.attempt >= node.max_attempts {
                NodeStatus::Skipped
            } else {
                NodeStatus::Ready
            };
        }
        self.settle();
    }

    /// Records that the node is waiting for a human.
    pub fn block(&mut self, id: &str, payload: BlockedPayload) {
        if let Some(node) = self.node_mut(id) {
            node.status = NodeStatus::Blocked;
            node.blocked = Some(payload);
        }
    }

    /// A human answered: the node runs again.
    pub fn resume(&mut self, id: &str) {
        if let Some(node) = self.node_mut(id) {
            node.status = NodeStatus::Ready;
            node.blocked = None;
        }
    }

    /// A human declined, or the step is no longer needed.
    pub fn skip(&mut self, id: &str, reason: impl Into<String>) {
        if let Some(node) = self.node_mut(id) {
            node.status = NodeStatus::Skipped;
            node.blocked = None;
            node.result = Some(reason.into());
        }
        self.settle();
    }

    /// A crash left `Running` behind; the step has to be redone.
    pub fn demote_running(&mut self) {
        for node in &mut self.nodes {
            if node.status == NodeStatus::Running {
                node.status = NodeStatus::Ready;
            }
        }
    }

    /// The session-level state, derived from the nodes.
    pub fn status(&self) -> PlanStatus {
        if self
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::Blocked)
        {
            return PlanStatus::Blocked;
        }
        if self
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::Running)
        {
            return PlanStatus::Running;
        }
        if self
            .nodes
            .iter()
            .all(|node| matches!(node.status, NodeStatus::Done | NodeStatus::Skipped))
        {
            return PlanStatus::Done;
        }
        if self
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::Failed)
            && self
                .nodes
                .iter()
                .all(|node| node.status != NodeStatus::Ready)
        {
            return PlanStatus::Failed;
        }
        if self
            .nodes
            .iter()
            .any(|node| node.status == NodeStatus::Ready)
        {
            return PlanStatus::Running;
        }
        PlanStatus::Idle
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, depends_on: &[&str]) -> PlanNode {
        PlanNode {
            id: id.to_string(),
            title: format!("step {id}"),
            kind: NodeKind::Step,
            status: NodeStatus::Pending,
            attempt: 0,
            max_attempts: 2,
            depends_on: depends_on.iter().map(|id| id.to_string()).collect(),
            tool_hint: None,
            blocked: None,
            result: None,
            acceptance: None,
            verdict: None,
            started_at_ms: None,
            finished_at_ms: None,
        }
    }

    fn payload() -> BlockedPayload {
        BlockedPayload {
            tool: "bash".to_string(),
            risk: "high".to_string(),
            arguments: serde_json::json!({ "command": "id" }),
            question: None,
        }
    }

    #[test]
    fn dependencies_gate_readiness() {
        let mut plan = Plan::new("objective", vec![node("a", &[]), node("b", &["a"])]);
        assert_eq!(plan.node("a").unwrap().status, NodeStatus::Ready);
        assert_eq!(plan.node("b").unwrap().status, NodeStatus::Pending);
        assert_eq!(plan.next_ready().unwrap().id, "a");

        plan.start("a");
        plan.complete("a", "done");
        assert_eq!(plan.node("b").unwrap().status, NodeStatus::Ready);
        assert_eq!(plan.next_ready().unwrap().id, "b");
    }

    #[test]
    fn a_failure_retries_then_skips() {
        let mut plan = Plan::new("objective", vec![node("a", &[])]);
        plan.start("a");
        plan.fail("a", "first failure");
        assert_eq!(plan.node("a").unwrap().status, NodeStatus::Ready);
        assert_eq!(plan.node("a").unwrap().attempt, 1);

        plan.start("a");
        plan.fail("a", "second failure");
        assert_eq!(plan.node("a").unwrap().status, NodeStatus::Skipped);
        assert_eq!(plan.status(), PlanStatus::Done, "skipped counts as settled");
    }

    #[test]
    fn a_blocked_node_carries_what_the_panel_needs() {
        let mut plan = Plan::new("objective", vec![node("a", &[])]);
        plan.start("a");
        plan.block("a", payload());
        assert_eq!(plan.status(), PlanStatus::Blocked);
        let blocked = plan.node("a").unwrap().blocked.clone().unwrap();
        assert_eq!(blocked.tool, "bash");
        assert_eq!(blocked.arguments["command"], "id");

        plan.resume("a");
        assert_eq!(plan.node("a").unwrap().status, NodeStatus::Ready);
        assert!(plan.node("a").unwrap().blocked.is_none());
    }

    #[test]
    fn a_running_node_is_redone_after_a_crash() {
        let mut plan = Plan::new("objective", vec![node("a", &[])]);
        plan.start("a");
        plan.demote_running();
        assert_eq!(plan.node("a").unwrap().status, NodeStatus::Ready);
        assert_eq!(plan.status(), PlanStatus::Running);
    }

    #[test]
    fn a_finished_plan_reports_done() {
        let mut plan = Plan::new("objective", vec![node("a", &[]), node("b", &["a"])]);
        plan.start("a");
        plan.complete("a", "ok");
        plan.start("b");
        plan.complete("b", "ok");
        assert_eq!(plan.status(), PlanStatus::Done);
        assert!(plan.next_ready().is_none());
    }

    #[test]
    fn settling_is_deterministic_for_replay() {
        let plan = Plan::new("objective", vec![node("a", &[]), node("b", &["a"])]);
        let mut replayed = plan.clone();
        replayed.settle();
        assert_eq!(plan, replayed);
    }

    fn criterion(id: &str, required: bool, passed: Option<bool>) -> GoalCriterion {
        GoalCriterion {
            id: id.to_string(),
            text: format!("criterion {id}"),
            acceptance: Acceptance::Artifact {
                path: "out".to_string(),
                min_bytes: None,
            },
            is_required: required,
            verdict: passed.map(|ok| VerifyEvidence {
                passed: ok,
                detail: "test".to_string(),
                exit_code: None,
                elapsed_ms: 0,
            }),
        }
    }

    #[test]
    fn a_goal_needs_criteria_and_all_required_passing() {
        let plan = Plan::new("o", vec![node("a", &[])]);
        assert!(
            !plan.goal_achieved(),
            "no definition of done is not achieved"
        );
        let plan = plan
            .with_criterion(criterion("a", true, Some(true)))
            .with_criterion(criterion("b", false, None));
        assert!(
            plan.goal_achieved(),
            "optional unmet criterion does not block"
        );
        let blocked = plan.clone().with_criterion(criterion("c", true, None));
        assert!(
            !blocked.goal_achieved(),
            "unverified required criterion blocks"
        );
        let failed = plan
            .clone()
            .with_criterion(criterion("d", true, Some(false)));
        assert!(!failed.goal_achieved(), "failed required criterion blocks");
    }

    #[test]
    fn a_skipped_step_does_not_satisfy_its_criterion() {
        let mut plan = Plan::new("o", vec![node("a", &[])]);
        plan.start("a");
        plan.complete("a", "skipped by model claim");
        // Even though the node settled, without a passing verdict the goal is unmet.
        let plan = plan.with_criterion(criterion("a", true, None));
        assert_eq!(plan.status(), PlanStatus::Done);
        assert!(
            !plan.goal_achieved(),
            "settled steps are not a verified goal"
        );
    }

    #[test]
    fn old_plan_json_without_new_fields_still_deserializes() {
        let json = r#"{"objective":"o","revision":0,"nodes":[{"id":"a","title":"A","kind":"step","status":"pending","attempt":0,"max_attempts":2,"depends_on":[]}]}"#;
        let plan: Plan = serde_json::from_str(json).expect("old plan round-trips");
        assert!(plan.analysis.is_none());
        assert!(plan.goal_criteria.is_empty());
        assert!(plan.nodes[0].acceptance.is_none());
        assert!(plan.nodes[0].verdict.is_none());
    }
}
