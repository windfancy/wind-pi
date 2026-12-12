//! Raw TCP / UDP / DNS for component host calls.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::wasm::Scope;
use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::proxy::{self, ProxyConfig};
use crate::wasm::state::HostState;

/// One open stream, owned by the host and keyed by an opaque handle.
struct StreamEntry {
    component: String,
    stream: StreamKind,
    created: Instant,
    last_used: Instant,
}

enum StreamKind {
    Plain(TcpStream),
    // Boxed: the TLS stream owns buffers large enough to make every variant
    // this size, and a plain connection is by far the common case.
    Tls(Box<native_tls::TlsStream<TcpStream>>),
}

impl Read for StreamKind {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.read(buffer),
            Self::Tls(stream) => stream.read(buffer),
        }
    }
}

impl Write for StreamKind {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Plain(stream) => stream.write(buffer),
            Self::Tls(stream) => stream.write(buffer),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.flush(),
            Self::Tls(stream) => stream.flush(),
        }
    }
}

impl StreamKind {
    fn set_read_timeout(&self, timeout: Duration) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.set_read_timeout(Some(timeout)),
            Self::Tls(stream) => stream.get_ref().set_read_timeout(Some(timeout)),
        }
    }

    fn set_write_timeout(&self, timeout: Duration) -> std::io::Result<()> {
        match self {
            Self::Plain(stream) => stream.set_write_timeout(Some(timeout)),
            Self::Tls(stream) => stream.get_ref().set_write_timeout(Some(timeout)),
        }
    }

    fn shutdown_write(&self) {
        match self {
            Self::Plain(stream) => {
                let _ = stream.shutdown(Shutdown::Write);
            }
            Self::Tls(stream) => {
                let _ = stream.get_ref().shutdown(Shutdown::Write);
            }
        }
    }
}

#[derive(Default)]
pub struct StreamTable {
    next_id: u64,
    entries: HashMap<String, Arc<Mutex<StreamEntry>>>,
}

impl StreamTable {
    fn insert(&mut self, component: &str, stream: StreamKind) -> String {
        self.sweep(Duration::from_secs(120), 32);
        self.next_id = self.next_id.wrapping_add(1);
        let handle = format!("s{}", self.next_id);
        let now = Instant::now();
        self.entries.insert(
            handle.clone(),
            Arc::new(Mutex::new(StreamEntry {
                component: component.to_string(),
                stream,
                created: now,
                last_used: now,
            })),
        );
        handle
    }

    fn get(&mut self, handle: &str, component: &str) -> Result<Arc<Mutex<StreamEntry>>, String> {
        let entry = self
            .entries
            .get(handle)
            .cloned()
            .ok_or_else(|| format!("tcp handle not found or closed: {handle}"))?;
        let mut guard = entry
            .lock()
            .map_err(|_| "tcp handle lock poisoned".to_string())?;
        if guard.component != component {
            return Err("tcp handle belongs to another component".to_string());
        }
        guard.last_used = Instant::now();
        Ok(entry.clone())
    }

    fn remove(&mut self, handle: &str, component: &str) -> Result<Arc<Mutex<StreamEntry>>, String> {
        let entry = self
            .entries
            .remove(handle)
            .ok_or_else(|| format!("tcp handle not found or closed: {handle}"))?;
        let guard = entry
            .lock()
            .map_err(|_| "tcp handle lock poisoned".to_string())?;
        if guard.component != component {
            drop(guard);
            self.entries.insert(handle.to_string(), entry);
            return Err("tcp handle belongs to another component".to_string());
        }
        drop(guard);
        Ok(entry)
    }

    fn sweep(&mut self, idle: Duration, max_entries: usize) {
        let now = Instant::now();
        self.entries.retain(|_, entry| {
            entry
                .lock()
                .map(|entry| now.duration_since(entry.last_used) <= idle)
                .unwrap_or(false)
        });
        while self.entries.len() >= max_entries {
            let Some(oldest) = self
                .entries
                .iter()
                .filter_map(|(handle, entry)| {
                    entry
                        .lock()
                        .ok()
                        .map(|entry| (handle.clone(), entry.created))
                })
                .min_by_key(|(_, created)| *created)
                .map(|(handle, _)| handle)
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }
}

fn required_str(value: &Value, key: &str) -> Result<String, HostError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| HostError::Invalid(format!("missing {key}")))
}

impl HostState {
    pub fn op_tcp(&mut self, value: &Value) -> Result<String, HostError> {
        let host = required_str(value, "host")?;
        let port = value.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        if port == 0 {
            return Err(HostError::Invalid("port must be 1..=65535".into()));
        }
        self.check_host(&host)?;
        if value.get("tls").and_then(Value::as_bool).unwrap_or(false) {
            return Err(HostError::Runtime(
                "tcp tls is not implemented for the one-shot probe; use tcp_open with tls=true"
                    .into(),
            ));
        }
        let payload = value
            .get("payload_b64")
            .and_then(Value::as_str)
            .map(|text| {
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let read_ms = value
            .get("read_ms")
            .and_then(Value::as_u64)
            .unwrap_or(2500)
            .clamp(100, 60_000);
        let expect = value
            .get("expect_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(4096)
            .clamp(1, 1024 * 1024) as usize;

        let started = Instant::now();
        let mut stream = proxy::connect_via(
            &host,
            port,
            Duration::from_millis(read_ms),
            self.shared.proxy(),
        )
        .map_err(HostError::Network)?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(read_ms)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(read_ms)));
        if !payload.is_empty() {
            stream
                .write_all(&payload)
                .map_err(|error| HostError::Network(format!("write failed: {error}")))?;
            let _ = stream.flush();
        }
        let _ = stream.shutdown(Shutdown::Write);
        let mut buffer = vec![0u8; expect];
        let mut total = 0usize;
        loop {
            match stream.read(&mut buffer[total..]) {
                Ok(0) => break,
                Ok(read) => {
                    total += read;
                    if total >= expect {
                        break;
                    }
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        || error.kind() == std::io::ErrorKind::TimedOut =>
                {
                    break;
                }
                Err(error) => {
                    if total == 0 {
                        return Err(HostError::Network(format!("read failed: {error}")));
                    }
                    break;
                }
            }
        }
        buffer.truncate(total);
        Ok(json!({
            "open": true,
            "banner_b64": base64::engine::general_purpose::STANDARD.encode(&buffer),
            "elapsed_ms": started.elapsed().as_millis() as u64,
            "error": Value::Null,
        })
        .to_string())
    }

    /// Opens a multi-round TCP (optionally TLS) session and returns an opaque
    /// handle. The stream lives in the host, not in the wasm instance.
    pub fn op_tcp_open(&mut self, value: &Value) -> Result<String, HostError> {
        let host = required_str(value, "host")?;
        let port = value.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        if port == 0 {
            return Err(HostError::Invalid("port must be 1..=65535".into()));
        }
        self.check_host(&host)?;
        let connect_ms = value
            .get("connect_ms")
            .and_then(Value::as_u64)
            .unwrap_or(10_000)
            .clamp(100, 60_000);
        let tls = value.get("tls").and_then(Value::as_bool).unwrap_or(false);
        // A missing flag means "verify": the host must not hand out a channel
        // with broken identity checks just because a component said nothing.
        let verify = value
            .get("tls_verify")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let server_name = value
            .get("server_name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&host)
            .to_string();
        let stream = proxy::connect_via(
            &host,
            port,
            Duration::from_millis(connect_ms),
            self.shared.proxy(),
        )
        .map_err(HostError::Network)?;
        let stream = if tls {
            StreamKind::Tls(Box::new(tls_connect(stream, &server_name, verify)?))
        } else {
            StreamKind::Plain(stream)
        };
        let mut table = self
            .shared
            .streams
            .lock()
            .map_err(|_| HostError::Runtime("tcp stream table poisoned".into()))?;
        let handle = table.insert(&self.component_id, stream);
        Ok(json!({ "handle": handle, "tls": tls }).to_string())
    }

    /// Sends one payload on an open stream and reads the response.
    pub fn op_tcp_step(&mut self, value: &Value) -> Result<String, HostError> {
        let handle = required_str(value, "handle")?;
        let payload = value
            .get("payload_b64")
            .and_then(Value::as_str)
            .map(|text| {
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let read_ms = value
            .get("read_ms")
            .and_then(Value::as_u64)
            .unwrap_or(5_000)
            .clamp(100, 300_000);
        let expect = value
            .get("expect_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(8192)
            .clamp(1, 1024 * 1024) as usize;
        let entry = {
            let mut table = self
                .shared
                .streams
                .lock()
                .map_err(|_| HostError::Runtime("tcp stream table poisoned".into()))?;
            table
                .get(&handle, &self.component_id)
                .map_err(HostError::Network)?
        };
        let mut guard = entry
            .lock()
            .map_err(|_| HostError::Runtime("tcp stream poisoned".into()))?;
        guard
            .stream
            .set_read_timeout(Duration::from_millis(read_ms))
            .map_err(|error| HostError::Runtime(format!("set read timeout: {error}")))?;
        guard
            .stream
            .set_write_timeout(Duration::from_millis(read_ms))
            .map_err(|error| HostError::Runtime(format!("set write timeout: {error}")))?;
        if !payload.is_empty() {
            guard
                .stream
                .write_all(&payload)
                .map_err(|error| HostError::Network(format!("write failed: {error}")))?;
            let _ = guard.stream.flush();
        }
        if value
            .get("no_read")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Ok(json!({
                "data_b64": "",
                "bytes": 0,
                "written": payload.len(),
                "closed": false,
            })
            .to_string());
        }
        let (data, closed) = read_stream(&mut guard.stream, expect, read_ms)?;
        Ok(json!({
            "data_b64": base64::engine::general_purpose::STANDARD.encode(&data),
            "bytes": data.len(),
            "written": payload.len(),
            "closed": closed,
        })
        .to_string())
    }

    pub fn op_tcp_close(&mut self, value: &Value) -> Result<String, HostError> {
        let handle = required_str(value, "handle")?;
        let entry = {
            let mut table = self
                .shared
                .streams
                .lock()
                .map_err(|_| HostError::Runtime("tcp stream table poisoned".into()))?;
            table
                .remove(&handle, &self.component_id)
                .map_err(HostError::Network)?
        };
        let guard = entry
            .lock()
            .map_err(|_| HostError::Runtime("tcp stream poisoned".into()))?;
        guard.stream.shutdown_write();
        drop(guard);
        Ok("{}".to_string())
    }

    pub fn op_tcp_batch(&mut self, value: &Value) -> Result<String, HostError> {
        let targets = value
            .get("targets")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Invalid("missing targets".into()))?;
        let mut results = Vec::new();
        for target in targets {
            let host = target.get("host").and_then(Value::as_str).unwrap_or("");
            let port = target.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
            if host.is_empty() || port == 0 {
                results
                    .push(json!({ "open": false, "elapsed_ms": 0, "error": "invalid host/port" }));
                continue;
            }
            if let Err(error) = self.check_host(host) {
                results.push(json!({
                    "open": false,
                    "elapsed_ms": 0,
                    "error": crate::wasm::http::err_text(&error),
                }));
                continue;
            }
            let start = Instant::now();
            let open =
                proxy::connect_via(host, port, Duration::from_millis(1500), self.shared.proxy())
                    .is_ok();
            results.push(json!({
                "open": open,
                "banner_b64": "",
                "elapsed_ms": start.elapsed().as_millis() as u64,
                "error": if open { Value::Null } else { json!(format!("{host}:{port} unreachable")) },
            }));
        }
        Ok(json!({ "results": results }).to_string())
    }

    pub fn op_udp(&mut self, value: &Value) -> Result<String, HostError> {
        let host = required_str(value, "host")?;
        let port = value.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
        if port == 0 {
            return Err(HostError::Invalid("port must be 1..=65535".into()));
        }
        self.check_host(&host)?;
        let payload = value
            .get("payload_b64")
            .and_then(Value::as_str)
            .map(|text| {
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let read_ms = value
            .get("read_ms")
            .and_then(Value::as_u64)
            .unwrap_or(1000)
            .clamp(100, 30_000);
        let expect = value
            .get("expect_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(4096)
            .clamp(1, 65535) as usize;
        let bind = if host.parse::<std::net::Ipv6Addr>().is_ok() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind)
            .map_err(|error| HostError::Runtime(format!("udp bind failed: {error}")))?;
        let target = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|error| HostError::Network(format!("resolve {host}:{port}: {error}")))?
            .next()
            .ok_or_else(|| HostError::Network(format!("{host}:{port} has no address")))?;
        let started = Instant::now();
        socket
            .send_to(&payload, target)
            .map_err(|error| HostError::Network(format!("udp send failed: {error}")))?;
        let _ = socket.set_read_timeout(Some(Duration::from_millis(read_ms)));
        let mut buffer = vec![0u8; expect];
        match socket.recv_from(&mut buffer) {
            Ok((read, remote)) => {
                buffer.truncate(read);
                Ok(json!({
                    "responded": true,
                    "data_b64": base64::engine::general_purpose::STANDARD.encode(&buffer),
                    "elapsed_ms": started.elapsed().as_millis() as u64,
                    "remote": remote.to_string(),
                    "error": Value::Null,
                })
                .to_string())
            }
            Err(error) => Ok(json!({
                "responded": false,
                "data_b64": "",
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "remote": "",
                "error": error.to_string(),
            })
            .to_string()),
        }
    }

    pub fn op_dns(&mut self, value: &Value) -> Result<String, HostError> {
        let name = required_str(value, "name")?;
        self.check_host(&name)?;
        let records: Vec<String> = (name.as_str(), 0)
            .to_socket_addrs()
            .map_err(|error| HostError::Network(format!("resolve {name}: {error}")))?
            .map(|address| address.ip().to_string())
            .collect();
        Ok(json!({ "records": records }).to_string())
    }
}

impl HostState {
    pub fn op_tls_cert(&mut self, value: &Value) -> Result<String, HostError> {
        use native_tls::TlsConnector;
        use x509_parser::prelude::*;

        let host = required_str(value, "host")?;
        let port = value.get("port").and_then(Value::as_u64).unwrap_or(443) as u16;
        let server_name = value
            .get("server_name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&host)
            .to_string();
        self.check_host(&host)?;
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|error| HostError::Network(format!("resolve {host}:{port}: {error}")))?
            .next()
            .ok_or_else(|| HostError::Network(format!("{host}:{port} has no address")))?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(5000))
            .map_err(|error| HostError::Network(format!("connect {host}:{port}: {error}")))?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(5000)));
        let connector = TlsConnector::builder()
            .danger_accept_invalid_certs(true)
            .danger_accept_invalid_hostnames(true)
            .build()
            .map_err(|error| HostError::Runtime(format!("TLS connector: {error}")))?;
        let tls = connector
            .connect(&server_name, stream)
            .map_err(|error| HostError::Network(format!("TLS handshake: {error}")))?;
        let certificate = tls
            .peer_certificate()
            .map_err(|error| HostError::Network(format!("peer certificate: {error}")))?
            .ok_or_else(|| HostError::Network("server did not present a certificate".into()))?;
        let der = certificate
            .to_der()
            .map_err(|error| HostError::Runtime(format!("certificate DER: {error}")))?;
        let (_, cert) = X509Certificate::from_der(&der)
            .map_err(|error| HostError::Runtime(format!("certificate parse: {error}")))?;

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        let not_after = cert.validity().not_after.timestamp();
        let not_before = cert.validity().not_before.timestamp();
        let alt_names: Vec<String> = cert
            .subject_alternative_name()
            .ok()
            .flatten()
            .map(|extension| {
                extension
                    .value
                    .general_names
                    .iter()
                    .filter_map(|name| match name {
                        GeneralName::DNSName(name) => Some(format!("DNS:{name}")),
                        GeneralName::IPAddress(bytes) => Some(format!(
                            "IP:{}",
                            match bytes.len() {
                                4 =>
                                    std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
                                        .to_string(),
                                16 => {
                                    let mut octets = [0u8; 16];
                                    octets.copy_from_slice(bytes);
                                    std::net::Ipv6Addr::from(octets).to_string()
                                }
                                _ => String::new(),
                            }
                        )),
                        GeneralName::URI(uri) => Some(format!("URI:{uri}")),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let common_name = cert
            .subject()
            .iter_common_name()
            .next()
            .and_then(|attribute| attribute.as_str().ok())
            .map(str::to_string);
        let sig_alg = cert.signature_algorithm.algorithm.to_string();
        let sig_lc = sig_alg.to_ascii_lowercase();
        Ok(json!({
            "subject": cert.subject().to_string(),
            "issuer": cert.issuer().to_string(),
            "common_name": common_name,
            "serial": cert.raw_serial_as_string(),
            "alt_names": alt_names,
            "not_before": cert.validity().not_before.to_rfc2822().unwrap_or_default(),
            "not_after": cert.validity().not_after.to_rfc2822().unwrap_or_default(),
            "days_left": (not_after - now).div_euclid(86_400),
            "expired": not_after < now,
            "not_yet_valid": not_before > now,
            "sig_alg": sig_alg,
            "weak_signature": sig_lc.contains("md5") || sig_lc.contains("sha1"),
            "is_ca": cert.is_ca(),
            "self_signed": cert.subject().to_string() == cert.issuer().to_string(),
        })
        .to_string())
    }
}

fn tls_connect(
    stream: TcpStream,
    server_name: &str,
    verify: bool,
) -> Result<native_tls::TlsStream<TcpStream>, HostError> {
    let connector = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(!verify)
        .danger_accept_invalid_hostnames(!verify)
        .build()
        .map_err(|error| HostError::Runtime(format!("TLS connector: {error}")))?;
    connector
        .connect(server_name, stream)
        .map_err(|error| HostError::Network(format!("TLS handshake: {error}")))
}

fn read_loop<R: Read>(stream: &mut R, expect: usize) -> Result<(Vec<u8>, bool), HostError> {
    let mut buffer = vec![0u8; expect];
    let mut total = 0usize;
    let mut closed = false;
    loop {
        match stream.read(&mut buffer[total..]) {
            Ok(0) => {
                closed = true;
                break;
            }
            Ok(read) => {
                total += read;
                if total >= expect {
                    break;
                }
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(error) => {
                if total == 0 {
                    return Err(HostError::Network(format!("read failed: {error}")));
                }
                break;
            }
        }
    }
    buffer.truncate(total);
    Ok((buffer, closed))
}

fn read_stream(
    stream: &mut StreamKind,
    expect: usize,
    _read_ms: u64,
) -> Result<(Vec<u8>, bool), HostError> {
    read_loop(stream, expect)
}

/// One-shot TCP probe used by the host-side batch job runner.
pub fn probe_once(
    scope: &Scope,
    proxy: Option<&ProxyConfig>,
    target: &Value,
) -> Result<Value, String> {
    let host = target
        .get("host")
        .and_then(Value::as_str)
        .filter(|host| !host.trim().is_empty())
        .ok_or_else(|| "missing host".to_string())?;
    let port = target.get("port").and_then(Value::as_u64).unwrap_or(0) as u16;
    if port == 0 {
        return Err("port must be 1..=65535".to_string());
    }
    if !scope.allows(host) {
        return Err(format!("target {host} is not in the authorized scope"));
    }
    let payload = target
        .get("payload_b64")
        .and_then(Value::as_str)
        .map(|text| {
            base64::engine::general_purpose::STANDARD
                .decode(text)
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let read_ms = target
        .get("read_ms")
        .and_then(Value::as_u64)
        .unwrap_or(2_500)
        .clamp(100, 60_000);
    let expect = target
        .get("expect_bytes")
        .and_then(Value::as_u64)
        .unwrap_or(4096)
        .clamp(1, 1024 * 1024) as usize;
    let started = Instant::now();
    let mut stream = proxy::connect_via(host, port, Duration::from_millis(read_ms), proxy)?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(read_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(read_ms)));
    if !payload.is_empty() {
        stream
            .write_all(&payload)
            .map_err(|error| format!("write failed: {error}"))?;
        let _ = stream.flush();
    }
    let _ = stream.shutdown(Shutdown::Write);
    let (data, closed) = read_loop(&mut stream, expect).map_err(|error| match error {
        HostError::Network(message) => message,
        other => format!("{other:?}"),
    })?;
    Ok(json!({
        "open": true,
        "banner_b64": base64::engine::general_purpose::STANDARD.encode(&data),
        "bytes": data.len(),
        "closed": closed,
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "error": Value::Null,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::Scope;
    use crate::wasm::shared::SharedHost;
    use crate::wasm::state::HostState;
    use std::collections::{HashMap, HashSet};
    use std::net::TcpListener;
    use std::sync::Arc;

    fn state() -> HostState {
        HostState::new(
            "test".into(),
            std::env::temp_dir(),
            Scope::default(),
            HashSet::from(["tcp_stream".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        )
    }

    #[test]
    fn opens_steps_and_closes_a_stream() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"ready").unwrap();
            let mut buffer = [0u8; 4];
            stream.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"ping");
            stream.write_all(b"pong").unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });
        let mut state = state();
        let opened = state
            .op_tcp_open(&json!({ "host": "127.0.0.1", "port": port, "connect_ms": 1000 }))
            .unwrap();
        let handle = serde_json::from_str::<Value>(&opened).unwrap()["handle"]
            .as_str()
            .unwrap()
            .to_string();
        let first = state
            .op_tcp_step(&json!({ "handle": handle, "read_ms": 1000, "expect_bytes": 8 }))
            .unwrap();
        let first: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(first["data_b64"].as_str().unwrap())
                    .unwrap()
            )
            .unwrap(),
            "ready"
        );
        let second = state
            .op_tcp_step(&json!({
                "handle": handle,
                "payload_b64": base64::engine::general_purpose::STANDARD.encode(b"ping"),
                "read_ms": 1000,
                "expect_bytes": 8
            }))
            .unwrap();
        let second: Value = serde_json::from_str(&second).unwrap();
        assert_eq!(
            String::from_utf8(
                base64::engine::general_purpose::STANDARD
                    .decode(second["data_b64"].as_str().unwrap())
                    .unwrap()
            )
            .unwrap(),
            "pong"
        );
        state.op_tcp_close(&json!({ "handle": handle })).unwrap();
        assert!(state.op_tcp_step(&json!({ "handle": handle })).is_err());
    }
}
