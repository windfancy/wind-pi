//! Generic TLS identity storage.
//!
//! Components read cert/key bytes through fs_read and register them by name;
//! the host never knows where the files came from or what they are used for.

use base64::Engine;
use serde_json::{json, Value};

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::state::HostState;

fn decode_b64(value: &Value, key: &str) -> Result<Vec<u8>, HostError> {
    let text = value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| HostError::Invalid(format!("missing {key}")))?;
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|error| HostError::Invalid(format!("bad {key}: {error}")))
}

impl HostState {
    pub fn op_tls_identity_set(&mut self, value: &Value) -> Result<String, HostError> {
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| HostError::Invalid("missing name".into()))?;
        let cert = decode_b64(value, "cert_b64")?;
        let key = decode_b64(value, "key_b64")?;
        let identity = crate::wasm::shared::TlsIdentity { cert, key };
        let mut identities = self
            .shared
            .tls_identities
            .lock()
            .map_err(|_| HostError::Runtime("tls identity lock poisoned".into()))?;
        identities.insert(name.to_string(), identity);
        Ok(json!({"name": name, "stored": true}).to_string())
    }

    pub fn op_tls_identity_close(&mut self, value: &Value) -> Result<String, HostError> {
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::Invalid("missing name".into()))?;
        let mut identities = self
            .shared
            .tls_identities
            .lock()
            .map_err(|_| HostError::Runtime("tls identity lock poisoned".into()))?;
        let removed = identities.remove(name).is_some();
        Ok(json!({"name": name, "removed": removed}).to_string())
    }

    pub fn tls_identity(&self, name: &str) -> Option<crate::wasm::shared::TlsIdentity> {
        self.shared
            .tls_identities
            .lock()
            .ok()
            .and_then(|identities| identities.get(name).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::Scope;
    use crate::wasm::shared::SharedHost;
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    #[test]
    fn stores_and_closes_identity() {
        let mut state = HostState::new(
            "test".into(),
            std::env::temp_dir(),
            Scope::default(),
            HashSet::from(["tls_identity".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        );
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"cert");
        let set = state
            .op_tls_identity_set(&json!({
                "name": "client-a",
                "cert_b64": encoded,
                "key_b64": encoded
            }))
            .unwrap();
        let set: Value = serde_json::from_str(&set).unwrap();
        assert_eq!(set["stored"], true);
        assert!(state.tls_identity("client-a").is_some());
        let closed = state
            .op_tls_identity_close(&json!({"name": "client-a"}))
            .unwrap();
        let closed: Value = serde_json::from_str(&closed).unwrap();
        assert_eq!(closed["removed"], true);
        assert!(state.tls_identity("client-a").is_none());
    }
}

