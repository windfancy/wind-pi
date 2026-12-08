//! The feature layer: the policies the kernel calls but does not implement.

pub mod budget;
pub mod context;
pub mod memory;
pub mod planner;
pub mod agent;
pub mod prompt;
pub mod reflect;
pub mod resources;
pub mod share;

#[cfg(test)]
pub(crate) mod test_support;
