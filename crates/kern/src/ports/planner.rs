//! `planner` port: the once-per-session plan (static or recursive).
//!
//! Both methods are asynchronous on the Rust side (they ask a provider); the
//! WIT face stays synchronous and the carrier bridges the wait.

use std::future::Future;
use std::pin::Pin;

pub type PlanFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

pub trait PlannerPort: Send + Sync {
    fn plan<'a>(&'a self, objective: &'a Objective) -> PlanFuture<'a>;
    fn replan<'a>(&'a self, previous: &'a str, feedback: &'a str) -> PlanFuture<'a>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Objective {
    pub text: String,
}
