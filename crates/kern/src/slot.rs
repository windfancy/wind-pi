//! One slot per exported face, and the carrier interface behind it.
//!
//! A carrier (a built-in adapter, the WASM adapter, the process adapter)
//! implements [`Extension::invoke`] once. The kernel never sees an encoding:
//! `(kind, method)` is translated inside the carrier.

use std::sync::Arc;

/// The face a registration belongs to (`tool`, `provider`, ...).
pub type Kind = &'static str;

/// Where a slot stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotState {
    /// The carrier answered its probe; calls are routed here.
    Ready,
    /// The carrier failed; calls fall back to the face default.
    Failed(String),
    /// A replacement is ready: no new call is routed here until removed.
    Obsolescent,
}

/// What every carrier implements, once.
pub trait Extension: Send + Sync {
    /// Invokes one method on the exported face. `payload` and the reply are the
    /// carrier's encoding (JSON for a process, the component's own values for
    /// WASM); the kernel only passes them through.
    fn invoke(&self, kind: &str, handle: u32, method: &str, payload: &str)
    -> Result<String, String>;
}

/// One exported face of one plugin instance.
pub struct Slot {
    kind: String,
    /// The instance id (`builtin.static`, `git-guard`, ...).
    pub id: String,
    /// Higher wins when several slots answer one face.
    pub priority: u32,
    /// The component's own handle for this face; the host only echoes it.
    pub handle: u32,
    owner: Arc<dyn Extension>,
    state: SlotState,
}

impl Slot {
    pub fn new(
        kind: impl Into<String>,
        id: impl Into<String>,
        priority: u32,
        handle: u32,
        owner: Arc<dyn Extension>,
    ) -> Self {
        Self {
            kind: kind.into(),
            id: id.into(),
            priority,
            handle,
            owner,
            state: SlotState::Ready,
        }
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn state(&self) -> &SlotState {
        &self.state
    }

    pub fn is_ready(&self) -> bool {
        self.state == SlotState::Ready
    }

    /// Records a failed probe or call. The slot stays in the table so the
    /// failure can be reported, but nothing routes to it.
    pub fn fail(&mut self, reason: impl Into<String>) {
        self.state = SlotState::Failed(reason.into());
    }

    /// Stops routing new calls here while in-flight calls finish.
    pub fn obsolesce(&mut self) {
        if self.state != SlotState::Obsolescent {
            self.state = SlotState::Obsolescent;
        }
    }

    /// Calls one method on this face.
    pub fn invoke(&self, method: &str, payload: &str) -> Result<String, String> {
        if !self.is_ready() {
            return Err(format!("slot {} ({}) is not ready", self.id, self.kind));
        }
        self.owner.invoke(&self.kind, self.handle, method, payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Echo;

    impl Extension for Echo {
        fn invoke(
            &self,
            kind: &str,
            handle: u32,
            method: &str,
            payload: &str,
        ) -> Result<String, String> {
            Ok(format!("{kind}/{handle}/{method}:{payload}"))
        }
    }

    fn slot(priority: u32) -> Slot {
        Slot::new("tool", "echo", priority, 7, Arc::new(Echo))
    }

    #[test]
    fn a_ready_slot_forwards_method_and_payload() {
        let slot = slot(0);
        assert!(slot.is_ready());
        assert_eq!(slot.invoke("summary", "x").unwrap(), "tool/7/summary:x");
    }

    #[test]
    fn a_failed_slot_reports_instead_of_calling() {
        let mut slot = slot(0);
        slot.fail("probe timed out");
        assert_eq!(slot.state(), &SlotState::Failed("probe timed out".into()));
        let error = slot.invoke("summary", "").unwrap_err();
        assert!(error.contains("not ready"), "{error}");
    }

    #[test]
    fn an_obsolescent_slot_takes_no_new_calls() {
        let mut slot = slot(0);
        slot.obsolesce();
        assert!(!slot.is_ready());
        assert!(slot.invoke("summary", "").is_err());
        // Obsolescing twice is harmless.
        slot.obsolesce();
        assert_eq!(slot.state(), &SlotState::Obsolescent);
    }
}
