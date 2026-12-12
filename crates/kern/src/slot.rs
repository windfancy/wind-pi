//! One slot per exported face, and the carrier interface behind it.
//!
//! A carrier (a built-in adapter, the WASM adapter, the process adapter)
//! implements [`Extension::invoke`] once. The kernel never sees an encoding:
//! `(kind, method)` is translated inside the carrier.

use std::any::Any;
use std::sync::Arc;

/// Wraps a trait object so it can be stored as `Any` and downcast back by its
/// trait type (not by the concrete implementation). Callers ask for
/// `dyn BudgetPort`, never for `RuleBudget`.
struct Typed<T: ?Sized + Send + Sync + 'static>(Arc<T>);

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
    fn invoke(
        &self,
        kind: &str,
        handle: u32,
        method: &str,
        payload: &str,
    ) -> Result<String, String>;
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
    /// Optional strongly-typed view of the same carrier, for kernel call sites
    /// that want `&dyn BudgetPort` instead of a JSON payload.
    typed: Option<Arc<dyn Any + Send + Sync>>,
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
            typed: None,
            state: SlotState::Ready,
        }
    }

    /// Attaches a strongly-typed view. `T` is the trait object type shared by
    /// built-in and external implementations (`dyn StorePort`, ...).
    pub fn with_typed<T: ?Sized + Send + Sync + 'static>(mut self, port: Arc<T>) -> Self {
        self.typed = Some(Arc::new(Typed(port)));
        self
    }

    /// Borrows the typed view, if this slot carries one.
    pub fn typed<T: ?Sized + Send + Sync + 'static>(&self) -> Option<&T> {
        let holder = self.typed.as_ref()?.downcast_ref::<Typed<T>>()?;
        Some(&holder.0)
    }

    /// Clones the `Arc` of the typed view, for call sites that spawn tasks.
    pub fn typed_arc<T: ?Sized + Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let holder = self.typed.as_ref()?.downcast_ref::<Typed<T>>()?;
        Some(Arc::clone(&holder.0))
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

    trait EchoPort: Send + Sync {
        fn word(&self) -> &'static str;
    }
    struct EchoImpl;
    impl EchoPort for EchoImpl {
        fn word(&self) -> &'static str {
            "echo"
        }
    }

    #[test]
    fn a_typed_view_is_borrowed_by_trait_type() {
        let port: Arc<dyn EchoPort> = Arc::new(EchoImpl);
        let slot = slot(0).with_typed(port);
        assert_eq!(slot.typed::<dyn EchoPort>().unwrap().word(), "echo");
        assert!(slot.typed::<dyn Extension>().is_none());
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
