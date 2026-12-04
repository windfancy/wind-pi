//! Raw TCP / UDP / DNS for component host calls.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::wasm::bindings::wt::windtoolkit::wt::types::HostError;
use crate::wasm::state::HostState;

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
                "tcp tls is not implemented; use http for TLS".into(),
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
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|error| HostError::Network(format!("resolve {host}:{port}: {error}")))?
            .next()
            .ok_or_else(|| HostError::Network(format!("{host}:{port} has no address")))?;
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(read_ms))
            .map_err(|error| HostError::Network(format!("connect {host}:{port}: {error}")))?;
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
                results.push(json!({ "open": false, "elapsed_ms": 0, "error": "invalid host/port" }));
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
            let open = (host, port)
                .to_socket_addrs()
                .ok()
                .and_then(|mut iter| iter.next())
                .map(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(1500)).is_ok())
                .unwrap_or(false);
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
                                4 => std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3])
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
