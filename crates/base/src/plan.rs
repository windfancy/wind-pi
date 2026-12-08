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
}

impl Plan {
    pub fn new(objective: impl Into<String>, nodes: Vec<PlanNode>) -> Self {
        let mut plan = Self {
            objective: objective.into(),
            revision: 0,
            nodes,
        };
        plan.settle();
        plan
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
        self.nodes.iter().find(|node| node.status == NodeStatus::Ready)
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
}
