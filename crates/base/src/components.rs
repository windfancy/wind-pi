//! Per-component resource limits, shared by configuration and the host.

/// The per-component ceiling a run may set (`--component-limit`).
#[derive(Debug, Clone, Copy, Default)]
pub struct ComponentLimit {
    pub instances: usize,
    pub memory_mb: u64,
}
