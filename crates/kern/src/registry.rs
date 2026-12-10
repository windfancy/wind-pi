//! The slot registry: what a call resolves to, per face.
//!
//! Resolution is deterministic: ready slots first, highest priority first, then
//! by id. A failed or obsolescent slot is skipped, so a crashed plugin falls
//! back to whatever else answers the face instead of failing the call.

use std::collections::BTreeMap;

use crate::slot::Slot;

// All installed slots, grouped by face.
#[derive(Default)]
pub struct Registry {
    slots: BTreeMap<String, Vec<Slot>>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a slot. A newer slot with the same face and id replaces the old
    /// one, which is what an upgrade does.
    pub fn install(&mut self, slot: Slot) {
        let kind = slot.kind().to_string();
        let entry = self.slots.entry(kind).or_default();
        entry.retain(|existing| existing.id != slot.id);
        entry.push(slot);
        entry.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
    }

    /// The slot a call for `kind` goes to, if any answers it.
    pub fn resolve(&self, kind: &str) -> Option<&Slot> {
        self.slots
            .get(kind)?
            .iter()
            .find(|slot| slot.is_ready())
    }

    /// The strongly-typed view of the slot answering `kind`, when it has one.
    /// `T` is the port trait (`dyn StorePort`, `dyn BudgetPort`, ...), never a
    /// concrete implementation, so a plugin can replace a built-in unseen.
    pub fn resolve_typed<T: ?Sized + Send + Sync + 'static>(&self, kind: &str) -> Option<&T> {
        self.resolve(kind)?.typed::<T>()
    }

    /// Owned handle to the typed view, for spawned tasks that outlive the
    /// registry borrow.
    pub fn resolve_typed_arc<T: ?Sized + Send + Sync + 'static>(
        &self,
        kind: &str,
    ) -> Option<std::sync::Arc<T>> {
        self.resolve(kind)?.typed_arc::<T>()
    }

    /// Marks every slot of `id` obsolescent; returns how many.
    pub fn obsolesce(&mut self, id: &str) -> usize {
        self.for_owner(id, |slot| slot.obsolesce())
    }

    /// Marks every slot of `id` failed; returns how many.
    pub fn fail(&mut self, id: &str, reason: &str) -> usize {
        self.for_owner(id, |slot| slot.fail(reason))
    }

    /// Marks one owner's slot on one face failed; returns how many.
    pub fn fail_face(&mut self, kind: &str, id: &str, reason: &str) -> usize {
        let mut failed = 0;
        if let Some(slots) = self.slots.get_mut(kind) {
            for slot in slots.iter_mut().filter(|slot| slot.id == id) {
                slot.fail(reason);
                failed += 1;
            }
        }
        failed
    }

    /// Removes every slot of `id`; returns how many.
    pub fn remove(&mut self, id: &str) -> usize {
        let mut removed = 0;
        for slots in self.slots.values_mut() {
            let before = slots.len();
            slots.retain(|slot| slot.id != id);
            removed += before - slots.len();
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.slots.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The faces that currently have at least one slot.
    pub fn kinds(&self) -> Vec<&str> {
        self.slots
            .iter()
            .filter(|(_, slots)| !slots.is_empty())
            .map(|(kind, _)| kind.as_str())
            .collect()
    }

    fn for_owner(&mut self, id: &str, update: impl Fn(&mut Slot)) -> usize {
        let mut touched = 0;
        for slots in self.slots.values_mut() {
            for slot in slots.iter_mut().filter(|slot| slot.id == id) {
                update(slot);
                touched += 1;
            }
        }
        touched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::Extension;
    use std::sync::Arc;

    struct Echo;

    impl Extension for Echo {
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

    fn slot(kind: &str, id: &str, priority: u32) -> Slot {
        Slot::new(kind, id, priority, 0, Arc::new(Echo))
    }

    #[test]
    fn the_highest_priority_ready_slot_wins() {
        let mut registry = Registry::new();
        registry.install(slot("tool", "low", 1));
        registry.install(slot("tool", "high", 9));
        registry.install(slot("provider", "model", 1));
        assert_eq!(registry.resolve("tool").unwrap().id, "high");
        assert_eq!(registry.resolve("provider").unwrap().id, "model");
        assert!(registry.resolve("renderer").is_none());
        assert_eq!(registry.len(), 3);
        assert_eq!(registry.kinds(), vec!["provider", "tool"]);
    }

    #[test]
    fn a_failed_slot_falls_back_to_the_next_one() {
        let mut registry = Registry::new();
        registry.install(slot("tool", "high", 9));
        registry.install(slot("tool", "low", 1));
        assert_eq!(registry.fail("high", "crashed"), 1);
        assert_eq!(registry.resolve("tool").unwrap().id, "low");
        assert_eq!(registry.fail("missing", "x"), 0);
    }

    #[test]
    fn an_upgrade_replaces_the_slot_with_the_same_id() {
        let mut registry = Registry::new();
        registry.install(slot("tool", "git", 1));
        registry.install(slot("tool", "git", 5));
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.resolve("tool").unwrap().priority, 5);
    }

    #[test]
    fn removing_an_owner_removes_every_face_it_exported() {
        let mut registry = Registry::new();
        registry.install(slot("tool", "git-guard", 1));
        registry.install(slot("hook", "git-guard", 1));
        registry.install(slot("tool", "other", 1));
        assert_eq!(registry.remove("git-guard"), 2);
        assert_eq!(registry.len(), 1);
        assert!(registry.resolve("hook").is_none());
    }

    #[test]
    fn obsolescing_one_owner_leaves_the_rest() {
        let mut registry = Registry::new();
        registry.install(slot("tool", "old", 9));
        registry.install(slot("tool", "new", 1));
        assert_eq!(registry.obsolesce("old"), 1);
        assert_eq!(registry.resolve("tool").unwrap().id, "new");
    }
}
