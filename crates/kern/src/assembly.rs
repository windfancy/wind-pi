//! Fills the registry from a manifest.
//!
//! The manifest names the plugin that answers each core face and the extra
//! components to load; a [`Loader`] turns one component id into its slots,
//! already probed. This is the only place that decides what answers each face,
//! so a built-in and an external plugin take the same path.

use crate::registry::Registry;
use crate::slot::Slot;

/// One plugin the manifest enables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentSpec {
    pub id: String,
    pub priority: u32,
    pub enabled: bool,
}

impl ComponentSpec {
    pub fn enabled(id: impl Into<String>, priority: u32) -> Self {
        Self {
            id: id.into(),
            priority,
            enabled: true,
        }
    }
}

/// The parsed manifest: one plugin per core face, plus extra components.
///
/// Parsing (TOML, JSON) lives above the kernel; the kernel only sees this
/// structure, so the manifest format can change without touching the assembly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    /// Face (`tool`, `provider`, ...) to the plugin that answers it by default.
    pub core: Vec<(String, String)>,
    pub components: Vec<ComponentSpec>,
}

/// Turns one component id into its exported slots, or explains why it could not.
pub trait Loader {
    fn load(&self, spec: &ComponentSpec) -> Result<Vec<Slot>, String>;
}

/// What one assembly produced.
pub struct Assembled {
    pub registry: Registry,
    /// Components that failed to load, with the reason. The faces they would
    /// have answered fall back to whatever else answers them.
    pub warnings: Vec<String>,
}

/// Builds the registry: enabled components first, then core defaults.
///
/// A core face whose plugin is also listed as a component is loaded once, with
/// the component's spec: the explicit entry is the configuration, the core
/// entry only names the default.
pub fn build(manifest: &Manifest, loader: &dyn Loader) -> Assembled {
    let mut registry = Registry::new();
    let mut warnings = Vec::new();

    let load =
        |spec: &ComponentSpec, registry: &mut Registry, warnings: &mut Vec<String>| match loader
            .load(spec)
        {
            Ok(slots) => {
                for slot in slots {
                    registry.install(slot);
                }
            }
            Err(error) => warnings.push(format!("{}: {error}", spec.id)),
        };

    for component in manifest.components.iter().filter(|spec| spec.enabled) {
        load(component, &mut registry, &mut warnings);
    }
    for (_, id) in &manifest.core {
        if !manifest
            .components
            .iter()
            .any(|component| &component.id == id)
        {
            load(
                &ComponentSpec::enabled(id.clone(), 0),
                &mut registry,
                &mut warnings,
            );
        }
    }

    Assembled { registry, warnings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::Extension;
    use std::sync::Arc;

    struct Stub;

    impl Extension for Stub {
        fn invoke(
            &self,
            _kind: &str,
            _handle: u32,
            method: &str,
            _payload: &str,
        ) -> Result<String, String> {
            Ok(method.to_string())
        }
    }

    fn slot(kind: &str, id: &str) -> Slot {
        Slot::new(kind, id, 0, 0, Arc::new(Stub))
    }

    /// A loader that knows two good ids and fails everything else.
    struct Table;

    impl Loader for Table {
        fn load(&self, spec: &ComponentSpec) -> Result<Vec<Slot>, String> {
            match spec.id.as_str() {
                "builtin.tool" => Ok(vec![slot("tool", "builtin.tool")]),
                "builtin.static" => Ok(vec![slot("planner", "builtin.static")]),
                other => Err(format!("no such plugin: {other}")),
            }
        }
    }

    #[test]
    fn core_faces_and_components_fill_one_registry() {
        let manifest = Manifest {
            core: vec![
                ("planner".to_string(), "builtin.static".to_string()),
                ("tool".to_string(), "builtin.tool".to_string()),
            ],
            components: vec![ComponentSpec::enabled("git-guard", 5)],
        };
        let assembled = build(&manifest, &Table);
        assert_eq!(
            assembled.registry.resolve("tool").unwrap().id,
            "builtin.tool"
        );
        assert_eq!(
            assembled.registry.resolve("planner").unwrap().id,
            "builtin.static"
        );
        assert_eq!(assembled.warnings.len(), 1);
        assert!(assembled.warnings[0].contains("git-guard"));
    }

    #[test]
    fn a_disabled_component_is_not_loaded() {
        let manifest = Manifest {
            core: Vec::new(),
            components: vec![ComponentSpec {
                id: "builtin.tool".to_string(),
                priority: 0,
                enabled: false,
            }],
        };
        let assembled = build(&manifest, &Table);
        assert!(assembled.registry.is_empty());
        assert!(assembled.warnings.is_empty());
    }

    #[test]
    fn a_core_plugin_listed_as_a_component_loads_once() {
        struct Counting(std::sync::atomic::AtomicUsize);

        impl Loader for Counting {
            fn load(&self, spec: &ComponentSpec) -> Result<Vec<Slot>, String> {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Table.load(spec)
            }
        }

        let manifest = Manifest {
            core: vec![("tool".to_string(), "builtin.tool".to_string())],
            components: vec![ComponentSpec::enabled("builtin.tool", 9)],
        };
        let counting = Counting(std::sync::atomic::AtomicUsize::new(0));
        let assembled = build(&manifest, &counting);
        assert_eq!(counting.0.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            assembled.registry.resolve("tool").unwrap().priority,
            0,
            "the loader's slot carries its priority"
        );
    }
}
