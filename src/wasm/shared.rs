//! State shared by every component instance in one pool.
//!
//! Sockets, jobs, and wordlist cursors must survive an instance being
//! recycled, so they live outside `HostState` and are guarded by mutexes.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::wasm::Scope;
use crate::wasm::jobs::JobManager;
use crate::wasm::net::StreamTable;
use crate::wasm::proxy::ProxyConfig;
use crate::wasm::wordlist::WordlistTable;

#[derive(Debug, Clone)]
pub struct TlsIdentity {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

pub struct SharedHost {
    pub streams: Mutex<StreamTable>,
    pub jobs: Mutex<JobManager>,
    pub wordlists: Mutex<WordlistTable>,
    pub proxies: Vec<ProxyConfig>,
    pub tls_identities: Mutex<HashMap<String, TlsIdentity>>,
    proxy_cursor: AtomicUsize,
}

impl SharedHost {
    pub fn from_scope(scope: &Scope) -> Self {
        let mut proxies = Vec::new();
        for raw in &scope.proxies {
            match ProxyConfig::parse(raw) {
                Ok(proxy) => proxies.push(proxy),
                Err(error) => eprintln!("wind-pi: warning: ignoring proxy {raw}: {error}"),
            }
        }
        Self {
            streams: Mutex::new(StreamTable::default()),
            jobs: Mutex::new(JobManager::default()),
            wordlists: Mutex::new(WordlistTable::default()),
            proxies,
            tls_identities: Mutex::new(HashMap::new()),
            proxy_cursor: AtomicUsize::new(0),
        }
    }

    /// Rotates over the configured proxies. `None` means a direct connection.
    pub fn proxy(&self) -> Option<&ProxyConfig> {
        if self.proxies.is_empty() {
            return None;
        }
        let index = self.proxy_cursor.fetch_add(1, Ordering::Relaxed) % self.proxies.len();
        self.proxies.get(index)
    }

}

impl Default for SharedHost {
    fn default() -> Self {
        Self {
            streams: Mutex::new(StreamTable::default()),
            jobs: Mutex::new(JobManager::default()),
            wordlists: Mutex::new(WordlistTable::default()),
            proxies: Vec::new(),
            tls_identities: Mutex::new(HashMap::new()),
            proxy_cursor: AtomicUsize::new(0),
        }
    }
}
