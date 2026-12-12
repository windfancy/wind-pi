//! The 12-face plugin loader: registrations, versions, probes and draining.
//!
//! A carrier (WASM or process) provides an [`Extension`] and the registrations
//! its `init` returned; this module validates the face names and versions,
//! fills the kernel registry, probes each face once, and drains a plugin before
//! it is replaced.

use std::sync::Arc;

use wind_pi_kern::ports::API_VERSION;
use wind_pi_kern::{Extension, Registry, Slot, SlotState};

/// The 12 faces a plugin may export.
pub const FACES: [&str; 12] = [
    "tool",
    "provider",
    "store",
    "context",
    "compactor",
    "planner",
    "reflector",
    "budget",
    "channel",
    "renderer",
    "command",
    "hook",
];

/// One `init` result entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub kind: String,
    pub handle: u32,
    pub priority: u32,
    pub version: String,
}

impl Registration {
    pub fn new(
        kind: impl Into<String>,
        handle: u32,
        priority: u32,
        version: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            handle,
            priority,
            version: version.into(),
        }
    }
}

/// Why a registration was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    UnknownFace(String),
    /// The component asks for a contract newer than this host.
    ContractMismatch {
        kind: String,
        wanted: String,
        host: String,
    },
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownFace(kind) => write!(formatter, "unknown plugin face: {kind}"),
            Self::ContractMismatch { kind, wanted, host } => write!(
                formatter,
                "face {kind} wants contract {wanted}, this host provides {host}"
            ),
        }
    }
}

impl std::error::Error for LoadError {}

/// What loading one plugin produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loaded {
    /// Faces that passed validation and the probe.
    pub faces: Vec<String>,
    /// Faces that registered but failed their probe; calls fall back.
    pub failed: Vec<(String, String)>,
}

/// Fills the registry from one plugin's registrations, then probes each face.
pub fn load(
    registry: &mut Registry,
    id: &str,
    extension: Arc<dyn Extension>,
    registrations: Vec<Registration>,
) -> Result<Loaded, LoadError> {
    let mut faces = Vec::new();
    for registration in registrations {
        if !FACES.contains(&registration.kind.as_str()) {
            return Err(LoadError::UnknownFace(registration.kind));
        }
        if !host_supports(&registration.version) {
            return Err(LoadError::ContractMismatch {
                kind: registration.kind,
                wanted: registration.version,
                host: API_VERSION.to_string(),
            });
        }
        let slot = Slot::new(
            registration.kind.clone(),
            id,
            registration.priority,
            registration.handle,
            extension.clone(),
        );
        faces.push(registration.kind);
        registry.install(slot);
    }

    let mut failed = Vec::new();
    for kind in &faces {
        let Some(method) = probe_method(kind) else {
            continue;
        };
        let Some(slot) = registry.resolve(kind) else {
            continue;
        };
        if slot.id != id {
            continue;
        }
        if let Err(error) = slot.invoke(method, "") {
            failed.push((kind.clone(), error));
        }
    }
    for (kind, reason) in &failed {
        registry.fail_face(kind, id, &format!("{kind} probe failed: {reason}"));
    }
    Ok(Loaded { faces, failed })
}

/// Stops routing new calls to a plugin; returns the slots marked.
pub fn drain(registry: &mut Registry, id: &str) -> usize {
    registry.obsolesce(id)
}

/// The no-side-effect probe method of one face, when it has one.
fn probe_method(kind: &str) -> Option<&'static str> {
    match kind {
        "tool" => Some("tool-summary"),
        "renderer" => Some("renderer-priority"),
        "hook" => Some("hook-priority"),
        _ => None,
    }
}

/// Whether a declared face version is not newer than the host's.
fn host_supports(version: &str) -> bool {
    fn parts(text: &str) -> Option<(u64, u64, u64)> {
        let mut pieces = text.split('.');
        let major = pieces.next()?.parse().ok()?;
        let minor = pieces.next()?.parse().ok()?;
        let patch = pieces.next()?.parse().ok()?;
        pieces.next().is_none().then_some((major, minor, patch))
    }
    let Some(wanted) = parts(version) else {
        return false;
    };
    let Some(host) = parts(API_VERSION) else {
        return false;
    };
    wanted <= host
}

/// The state a face resolves to after loading.
pub fn slot_state(registry: &Registry, kind: &str) -> Option<SlotState> {
    registry.resolve(kind).map(|slot| slot.state().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Recorder {
        calls: Mutex<Vec<String>>,
        fail: Option<String>,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail: None,
            }
        }

        fn failing(reason: &str) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                fail: Some(reason.to_string()),
            }
        }
    }

    impl Extension for Recorder {
        fn invoke(
            &self,
            kind: &str,
            _handle: u32,
            method: &str,
            _payload: &str,
        ) -> Result<String, String> {
            self.calls
                .lock()
                .expect("calls")
                .push(format!("{kind}/{method}"));
            match &self.fail {
                Some(reason) => Err(reason.clone()),
                None => Ok("ok".to_string()),
            }
        }
    }

    fn registration(kind: &str, version: &str) -> Registration {
        Registration::new(kind, 0, 10, version)
    }

    #[test]
    fn a_plugin_fills_its_faces_and_is_probed_once() {
        let mut registry = Registry::new();
        let recorder = Arc::new(Recorder::new());
        let loaded = load(
            &mut registry,
            "git-guard",
            recorder.clone(),
            vec![registration("tool", "1.0.0"), registration("hook", "1.0.0")],
        )
        .expect("load");
        assert_eq!(loaded.faces, vec!["tool", "hook"]);
        assert!(loaded.failed.is_empty());
        assert_eq!(registry.resolve("tool").unwrap().id, "git-guard");
        let calls = recorder.calls.lock().expect("calls").clone();
        assert!(
            calls.contains(&"tool/tool-summary".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"hook/hook-priority".to_string()),
            "{calls:?}"
        );
    }

    #[test]
    fn an_unknown_face_is_rejected() {
        let mut registry = Registry::new();
        let error = load(
            &mut registry,
            "bad",
            Arc::new(Recorder::new()),
            vec![registration("ghost", "1.0.0")],
        )
        .expect_err("unknown face");
        assert_eq!(error, LoadError::UnknownFace("ghost".to_string()));
        assert!(registry.resolve("ghost").is_none());
    }

    #[test]
    fn a_newer_contract_is_rejected() {
        let mut registry = Registry::new();
        let error = load(
            &mut registry,
            "future",
            Arc::new(Recorder::new()),
            vec![registration("tool", "2.0.0")],
        )
        .expect_err("future contract");
        assert!(matches!(error, LoadError::ContractMismatch { .. }));
        assert!(registry.resolve("tool").is_none());
    }

    #[test]
    fn a_failed_probe_marks_the_face_and_keeps_the_rest() {
        let mut registry = Registry::new();
        let recorder = Arc::new(Recorder::failing("no answer"));
        let loaded = load(
            &mut registry,
            "broken",
            recorder,
            vec![
                registration("tool", "1.0.0"),
                registration("store", "1.0.0"),
            ],
        )
        .expect("load");
        assert_eq!(
            loaded.failed,
            vec![("tool".to_string(), "no answer".to_string())]
        );
        assert!(
            registry.resolve("tool").is_none(),
            "the failed face falls back"
        );
        assert!(registry.resolve("store").is_some(), "the other face stays");
        assert_eq!(slot_state(&registry, "store"), Some(SlotState::Ready));
    }

    #[test]
    fn draining_stops_new_calls() {
        let mut registry = Registry::new();
        let recorder = Arc::new(Recorder::new());
        load(
            &mut registry,
            "old",
            recorder,
            vec![registration("tool", "1.0.0")],
        )
        .expect("load");
        assert_eq!(drain(&mut registry, "old"), 1);
        assert!(registry.resolve("tool").is_none());
        assert_eq!(slot_state(&registry, "tool"), None);
    }

    #[test]
    fn versions_are_compared_numerically() {
        assert!(host_supports("1.0.0"));
        assert!(!host_supports("1.1.0"));
        assert!(!host_supports("2.0.0"));
        assert!(!host_supports("1.0"));
        assert!(!host_supports("x.y.z"));
        assert_eq!(FACES.len(), 12);
    }

    #[test]
    fn a_higher_priority_plugin_answers_the_face() {
        let mut registry = Registry::new();
        load(
            &mut registry,
            "low",
            Arc::new(Recorder::new()),
            vec![Registration::new("tool", 0, 1, "1.0.0")],
        )
        .expect("low");
        load(
            &mut registry,
            "high",
            Arc::new(Recorder::new()),
            vec![Registration::new("tool", 0, 5, "1.0.0")],
        )
        .expect("high");
        assert_eq!(registry.resolve("tool").unwrap().id, "high");
        assert_eq!(drain(&mut registry, "high"), 1);
        assert_eq!(registry.resolve("tool").unwrap().id, "low");
    }
}
