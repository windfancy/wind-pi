//! Generic inbound TCP listener capability.
//!
//! The host knows nothing about OOB callbacks, DNS tokens, or security payloads.
//! It only binds/accepts/reads bytes under an explicit allow flag; semantics live
//! in the component.

use std::io::Read;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use native_tls::{Identity, TlsAcceptor};
use serde_json::{Value, json};

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::state::HostState;

const DEFAULT_WAIT_MS: u64 = 500;
const MAX_WAIT_MS: u64 = 5_000;
const MAX_EVENTS: usize = 100;
const MAX_BYTES: usize = 64 * 1024;

pub struct Listener {
    pub id: String,
    pub bind: String,
    pub port: u16,
    listener: TcpListener,
    acceptor: Option<TlsAcceptor>,
    events: Vec<Value>,
    closed: bool,
}

impl Listener {
    fn new(
        id: String,
        bind: String,
        port: u16,
        listener: TcpListener,
        acceptor: Option<TlsAcceptor>,
    ) -> Self {
        Self {
            id,
            bind,
            port,
            listener,
            acceptor,
            events: Vec::new(),
            closed: false,
        }
    }
}

impl HostState {
    pub fn op_listener_open(&mut self, value: &Value) -> Result<String, HostError> {
        let bind = value
            .get("bind")
            .and_then(Value::as_str)
            .unwrap_or("127.0.0.1")
            .trim()
            .to_string();
        let bind = if bind.is_empty() {
            "127.0.0.1".to_string()
        } else {
            bind
        };
        if !self.scope.listen_any {
            let loopback =
                bind == "127.0.0.1" || bind == "::1" || bind.eq_ignore_ascii_case("localhost");
            if !loopback {
                return Err(HostError::Denied(
                    "listener bind must be loopback unless --listen-any is set".into(),
                ));
            }
        }
        let port = value.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        let listener = TcpListener::bind((bind.as_str(), port))
            .map_err(|error| HostError::Runtime(format!("listener bind failed: {error}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| HostError::Runtime(format!("listener nonblocking: {error}")))?;
        let addr: SocketAddr = listener
            .local_addr()
            .map_err(|error| HostError::Runtime(format!("listener addr: {error}")))?;
        let acceptor = match value
            .get("tls_identity")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => {
                let identity = self
                    .tls_identity(name)
                    .ok_or_else(|| HostError::Invalid(format!("TLS identity {name} not found")))?;
                let cert = pem_der(&identity.cert, "CERTIFICATE")?;
                let key = pem_der(&identity.key, "PRIVATE KEY")?;
                let native = Identity::from_pkcs8(&cert, &key)
                    .map_err(|error| HostError::Runtime(format!("TLS identity PEM: {error}")))?;
                Some(
                    TlsAcceptor::new(native)
                        .map_err(|error| HostError::Runtime(format!("TLS acceptor: {error}")))?,
                )
            }
            None => None,
        };
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let mut n = self.listeners.len() + 1;
                while self.listeners.contains_key(&format!("l{n}")) {
                    n += 1;
                }
                format!("l{n}")
            });
        if self.listeners.contains_key(&id) {
            return Err(HostError::Invalid(format!("listener {id} already exists")));
        }
        let bind = match addr.ip() {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        self.listeners.insert(
            id.clone(),
            Listener::new(id.clone(), bind.clone(), addr.port(), listener, acceptor),
        );
        Ok(json!({
            "id": id,
            "bind": bind,
            "port": addr.port(),
        })
        .to_string())
    }

    pub fn op_listener_poll(&mut self, value: &Value) -> Result<String, HostError> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::Invalid("missing id".into()))?;
        let wait_ms = value
            .get("wait_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_WAIT_MS)
            .min(MAX_WAIT_MS);
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let listener = self
            .listeners
            .get_mut(id)
            .ok_or_else(|| HostError::Invalid(format!("listener {id} not found")))?;
        if listener.closed {
            return Ok(json!({"events": [], "closed": true}).to_string());
        }
        loop {
            match listener.listener.accept() {
                Ok((stream, peer)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
                    let mut reader: Box<dyn Read> = match listener.acceptor.as_ref() {
                        Some(acceptor) => match acceptor.accept(stream) {
                            Ok(tls) => Box::new(tls),
                            Err(error) => {
                                listener.events.push(json!({
                                    "peer": peer.to_string(),
                                    "error": format!("tls handshake: {error}"),
                                    "bytes": 0,
                                    "text": "",
                                    "hex": "",
                                    "at_ms": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
                                }));
                                if Instant::now() >= deadline {
                                    break;
                                }
                                continue;
                            }
                        },
                        None => Box::new(stream),
                    };
                    let mut data = Vec::new();
                    let mut buffer = [0u8; 4096];
                    loop {
                        match reader.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(read) => {
                                data.extend_from_slice(&buffer[..read]);
                                if data.len() >= MAX_BYTES {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&data).to_string();
                    listener.events.push(json!({
                        "peer": peer.to_string(),
                        "bytes": data.len(),
                        "text": text.chars().take(4096).collect::<String>(),
                        "hex": data.iter().take(256).map(|b| format!("{b:02x}")).collect::<String>(),
                        "at_ms": SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
                    }));
                    if listener.events.len() >= MAX_EVENTS || Instant::now() >= deadline {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(error) => {
                    return Err(HostError::Runtime(format!("listener accept: {error}")));
                }
            }
        }
        let events = std::mem::take(&mut listener.events);
        Ok(json!({
            "id": listener.id,
            "bind": listener.bind,
            "port": listener.port,
            "events": events,
            "count": events.len(),
            "closed": false,
        })
        .to_string())
    }

    pub fn op_listener_close(&mut self, value: &Value) -> Result<String, HostError> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::Invalid("missing id".into()))?;
        let removed = self.listeners.remove(id);
        Ok(json!({"id": id, "closed": removed.is_some()}).to_string())
    }
}

fn pem_der(pem: &[u8], label: &str) -> Result<Vec<u8>, HostError> {
    let text = std::str::from_utf8(pem)
        .map_err(|_| HostError::Invalid("TLS identity PEM is not UTF-8".into()))?;
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = text
        .find(&begin)
        .ok_or_else(|| HostError::Invalid(format!("missing {label} in PEM")))?
        + begin.len();
    let stop = text[start..]
        .find(&end)
        .ok_or_else(|| HostError::Invalid(format!("unterminated {label} in PEM")))?
        + start;
    let body: String = text[start..stop]
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|error| HostError::Invalid(format!("bad {label} base64: {error}")))
}
