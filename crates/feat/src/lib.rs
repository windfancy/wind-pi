//! The feature layer: the policies the kernel calls but does not implement.

pub mod agent;
pub mod budget;
pub mod context;
pub mod goal_loop;
pub mod memory;
pub mod plan_driver;
pub mod planner;
pub mod planning;
pub mod prompt;
pub mod reflect;
pub mod resources;
pub mod share;
pub mod verifier;

#[cfg(test)]
pub(crate) mod test_support;
