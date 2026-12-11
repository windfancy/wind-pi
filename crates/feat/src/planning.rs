//! One assembly point for the optional plan-driven execution stack.
//!
//! Both front ends (the one-shot CLI and the TUI) call `assemble` with their
//! own host handles. The function turns those into the three injected pieces
//! the agent loop needs; it is generic over nothing and names only base
//! domain types and kernel ports, so feat stays below the session and tool
//! implementations.

use std::sync::{Arc, Mutex};

use wind_pi_base::plan::{GoalOutcome, Plan, PlanVerdict};
use wind_pi_base::session::SessionManager;
use wind_pi_base::tools::{ToolContext, ToolRegistry};
use wind_pi_kern::ports::planner::{Objective, PlannerPort, PlanFuture};

use crate::goal_loop::GoalLoop;
use crate::plan_driver::{DelegatePlanDriver, PlanDriver};
use crate::verifier::{ToolVerifier, VerifierPort};

/// A planner that always fails, used when no planner face is installed. The
/// goal loop is disabled in that case, so `replan` is never actually called;
/// this only satisfies the type.
pub struct NoPlanner;

impl PlannerPort for NoPlanner {
    fn plan<'a>(&'a self, _objective: &'a Objective) -> PlanFuture<'a> {
        Box::pin(async { Err("no planner is installed".to_string()) })
    }
    fn replan<'a>(&'a self, _previous: &'a str, _feedback: &'a str) -> PlanFuture<'a> {
        Box::pin(async { Err("no planner is installed".to_string()) })
    }
}

/// The three pieces assembled for one run.
pub struct PlanningStack {
    pub driver: Arc<tokio::sync::Mutex<PlanDriver>>,
    pub goal_loop: Arc<tokio::sync::Mutex<GoalLoop>>,
    pub has_plan: bool,
}

/// Builds the planning stack. The session is optional (`--no-session`), so
/// every closure degrades to a no-op or an in-memory snapshot in that case.
pub fn assemble(
    session: Option<Arc<Mutex<SessionManager>>>,
    tools: Arc<ToolRegistry>,
    tool_context: ToolContext,
    planner: Arc<dyn PlannerPort>,
    max_revisions: u32,
    goal_enabled: bool,
) -> PlanningStack {
    let has_plan = session
        .as_ref()
        .and_then(|manager| manager.lock().ok())
        .and_then(|manager| manager.plan())
        .is_some();

    let driver_port = Arc::new(DelegatePlanDriver::new(
        {
            let session = session.clone();
            move || {
                session
                    .as_ref()
                    .and_then(|manager| manager.lock().ok())
                    .and_then(|manager| manager.plan())
                    .map(Ok)
            }
        },
        {
            let session = session.clone();
            move |plan: &Plan, node_id: &str| -> Result<(), String> {
                let Some(session) = session.as_ref() else {
                    return Ok(());
                };
                let mut manager = session
                    .lock()
                    .map_err(|_| "the session lock is poisoned".to_string())?;
                if let Some(node) = plan.node(node_id) {
                    // Incremental entry: replay applies it over the snapshot.
                    manager
                        .record_plan_node(node)
                        .map_err(|error| error.to_string())?;
                }
                if let Some(notice) = manager.take_fork_notice() {
                    eprintln!(
                        "wind-pi: note: another instance changed session {}; continued in {}",
                        notice.from, notice.to
                    );
                }
                Ok(())
            }
        },
        {
            let session = session.clone();
            move |verdict: &PlanVerdict| -> Result<(), String> {
                if let Some(session) = session.as_ref()
                    && let Ok(mut manager) = session.lock()
                {
                    manager
                        .record_verdict(verdict)
                        .map_err(|error| error.to_string())?;
                }
                Ok(())
            }
        },
        {
            let session = session.clone();
            move |outcome: &GoalOutcome| -> Result<(), String> {
                if let Some(session) = session.as_ref()
                    && let Ok(mut manager) = session.lock()
                {
                    manager
                        .record_goal_outcome(outcome)
                        .map_err(|error| error.to_string())?;
                }
                Ok(())
            }
        },
    ));

    let verifier: Arc<dyn VerifierPort> = Arc::new(ToolVerifier::new(tools, tool_context));

    let driver = PlanDriver::new(driver_port.clone(), verifier.clone());
    let mut goal_loop =
        GoalLoop::new(planner, driver_port, verifier, max_revisions, goal_enabled);
    if let Some(plan) = driver.plan().cloned() {
        goal_loop.seed(&plan);
    }

    PlanningStack {
        driver: Arc::new(tokio::sync::Mutex::new(driver)),
        goal_loop: Arc::new(tokio::sync::Mutex::new(goal_loop)),
        has_plan,
    }
}
