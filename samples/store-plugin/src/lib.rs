//! A component that answers the `store` face.
//!
//! An in-memory backend is enough to prove the adapter: entries stay JSONL
//! lines, and the version check is the same compare-and-swap the host enforces.

wit_bindgen::generate!({
    path: "../../wit/plugin",
    world: "store-plugin",
    generate_all,
});

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use exports::wind_pi::plugin::init::Registration;
use exports::wind_pi::plugin::store::{
    InstanceRow, SessionData, SessionHeader, SessionSummary, StoreError,
};

fn db() -> &'static Mutex<BTreeMap<String, SessionData>> {
    static DB: OnceLock<Mutex<BTreeMap<String, SessionData>>> = OnceLock::new();
    DB.get_or_init(|| Mutex::new(BTreeMap::new()))
}

struct Component;

impl exports::wind_pi::plugin::init::Guest for Component {
    fn init(_config: String) -> Result<Vec<Registration>, String> {
        Ok(vec![Registration {
            kind: "store".to_string(),
            handle: 0,
            priority: 10,
            version: "1.0.0".to_string(),
        }])
    }
}

impl exports::wind_pi::plugin::store::Guest for Component {
    fn store_create(_handle: u32, header: SessionHeader) -> Result<String, StoreError> {
        let mut sessions = db().lock().expect("db");
        // `StoreError` has no "already exists" variant, so a collision is
        // reported as an I/O failure rather than silently overwriting.
        if sessions.contains_key(&header.id) {
            return Err(StoreError::Io);
        }
        let id = header.id.clone();
        sessions.insert(
            id.clone(),
            SessionData {
                header,
                entries: Vec::new(),
                leaf: None,
                version: 0,
            },
        );
        Ok(id)
    }

    fn store_load(_handle: u32, id: String) -> Result<SessionData, StoreError> {
        db()
            .lock()
            .expect("db")
            .get(&id)
            .cloned()
            .ok_or(StoreError::NotFound)
    }

    fn store_append(
        _handle: u32,
        id: String,
        entry: String,
        expect_version: u64,
    ) -> Result<u64, StoreError> {
        let mut sessions = db().lock().expect("db");
        let data = sessions.get_mut(&id).ok_or(StoreError::NotFound)?;
        if data.version != expect_version {
            return Err(StoreError::VersionConflict);
        }
        data.entries.push(entry);
        data.version += 1;
        Ok(data.version)
    }

    fn store_set_leaf(
        _handle: u32,
        id: String,
        leaf: Option<String>,
        expect_version: u64,
    ) -> Result<u64, StoreError> {
        let mut sessions = db().lock().expect("db");
        let data = sessions.get_mut(&id).ok_or(StoreError::NotFound)?;
        if data.version != expect_version {
            return Err(StoreError::VersionConflict);
        }
        data.leaf = leaf;
        data.version += 1;
        Ok(data.version)
    }

    fn store_list(_handle: u32, _cwd: String) -> Result<Vec<SessionSummary>, StoreError> {
        // The sample keeps no cwd, so it lists every session it holds.
        Ok(db()
            .lock()
            .expect("db")
            .iter()
            .map(|(id, data)| SessionSummary {
                id: id.clone(),
                label: id.clone(),
                name: data.header.parent_session.clone(),
                messages: data.entries.len() as u64,
                updated_at: data.version,
            })
            .collect())
    }

    fn store_delete(_handle: u32, id: String) -> Result<(), StoreError> {
        db()
            .lock()
            .expect("db")
            .remove(&id)
            .map(|_| ())
            .ok_or(StoreError::NotFound)
    }

    fn store_instances(_handle: u32) -> Vec<InstanceRow> {
        Vec::new()
    }
}

export!(Component);
