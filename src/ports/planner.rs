//! `planner` port: the once-per-session plan (static or recursive).

pub trait PlannerPort: Send + Sync {
    fn plan(&self, objective: &Objective) -> Result<String, String>;
    fn replan(&self, previous: &str, feedback: &str) -> Result<String, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Objective {
    pub text: String,
}
