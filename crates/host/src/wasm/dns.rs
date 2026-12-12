//! Minimal DNS query client for component host calls.
//!
//! Supports A/AAAA/CNAME/NS/MX/SRV/TXT/PTR over UDP with a TCP fallback for
//! truncated answers. A custom resolver is required for record types that the
//! system resolver cannot express.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

use serde_json::{Value, json};

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::state::HostState;

const DNS_PORT: u16 = 53;

#[derive(Debug, Clone)]
struct Record {
    rtype: &'static str,
    ttl: u32,
    value: String,
}

pub fn op_dns_query(state: &mut HostState, value: &Value) -> Result<String, HostError> {
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| HostError::Invalid("missing name".into()))?
        .trim_end_matches('.')
        .to_string();
    state.check_host(&name)?;
    let qtype = value
        .get("qtype")
        .and_then(Value::as_str)
        .unwrap_or("A")
        .to_ascii_uppercase();
    let qtype_code = match qtype.as_str() {
        "A" => 1u16,
        "NS" => 2,
        "CNAME" => 5,
        "PTR" => 12,
        "MX" => 15,
        "TXT" => 16,
        "AAAA" => 28,
        "SRV" => 33,
        other => return Err(HostError::Invalid(format!("unsupported qtype: {other}"))),
    };
    let resolver = value
        .get("resolver")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|resolver| !resolver.is_empty())
        .map(str::to_string);

    let records = match resolver {
        Some(resolver) => {
            let (resolver_host, resolver_port) = parse_resolver(&resolver)?;
            state.check_host(&resolver_host)?;
            query_with_resolver(&name, qtype_code, &resolver_host, resolver_port)?
        }
        None if qtype_code == 1 || qtype_code == 28 => {
            let addrs = (name.as_str(), 0)
                .to_socket_addrs()
                .map_err(|error| HostError::Network(format!("resolve {name}: {error}")))?;
            let mut records = Vec::new();
            for addr in addrs {
                match (qtype_code, addr.ip()) {
                    (1, IpAddr::V4(ip)) => records.push(Record {
                        rtype: "A",
                        ttl: 0,
                        value: ip.to_string(),
                    }),
                    (28, IpAddr::V6(ip)) => records.push(Record {
                        rtype: "AAAA",
                        ttl: 0,
                        value: ip.to_string(),
                    }),
                    _ => {}
                }
            }
            records
        }
        None => {
            return Err(HostError::Invalid(
                "a resolver is required for non-A/AAAA queries".into(),
            ));
        }
    };

    let out: Vec<Value> = records
        .into_iter()
        .map(|record| {
            json!({
                "type": record.rtype,
                "ttl": record.ttl,
                "value": record.value,
            })
        })
        .collect();
    Ok(json!({
        "name": name,
        "qtype": qtype,
        "records": out,
        "count": out.len(),
    })
    .to_string())
}

fn parse_resolver(resolver: &str) -> Result<(String, u16), HostError> {
    if let Some(rest) = resolver.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| HostError::Invalid("invalid IPv6 resolver".into()))?;
        let port = tail
            .strip_prefix(':')
            .and_then(|port| port.parse::<u16>().ok())
            .unwrap_or(DNS_PORT);
        return Ok((host.to_string(), port));
    }
    if let Some((host, port)) = resolver.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
    {
        return Ok((host.to_string(), port));
    }
    Ok((resolver.to_string(), DNS_PORT))
}

fn encode_name(name: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for label in name.split('.') {
        if label.is_empty() {
            continue;
        }
        if label.len() > 63 {
            return Err(format!("DNS label too long: {label}"));
        }
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    if out.len() > 255 {
        return Err("DNS name too long".to_string());
    }
    Ok(out)
}

fn build_query(id: u16, name: &str, qtype: u16) -> Result<Vec<u8>, String> {
    let mut packet = Vec::with_capacity(512);
    packet.extend_from_slice(&id.to_be_bytes());
    packet.extend_from_slice(&0x0100u16.to_be_bytes());
    packet.extend_from_slice(&1u16.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes());
    packet.extend_from_slice(&encode_name(name)?);
    packet.extend_from_slice(&qtype.to_be_bytes());
    packet.extend_from_slice(&1u16.to_be_bytes());
    Ok(packet)
}

fn query_with_resolver(
    name: &str,
    qtype: u16,
    resolver_host: &str,
    resolver_port: u16,
) -> Result<Vec<Record>, HostError> {
    let id = ((std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0))
        & 0xffff) as u16;
    let packet = build_query(id, name, qtype).map_err(HostError::Invalid)?;
    let target = (resolver_host, resolver_port)
        .to_socket_addrs()
        .map_err(|error| HostError::Network(format!("resolve DNS server: {error}")))?
        .next()
        .ok_or_else(|| HostError::Network("DNS server has no address".into()))?;
    let socket = UdpSocket::bind(if target.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    })
    .map_err(|error| HostError::Runtime(format!("DNS socket: {error}")))?;
    socket
        .send_to(&packet, target)
        .map_err(|error| HostError::Network(format!("DNS send: {error}")))?;
    let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = [0u8; 4096];
    let (read, _) = socket
        .recv_from(&mut buffer)
        .map_err(|error| HostError::Network(format!("DNS receive: {error}")))?;
    let mut response = buffer[..read].to_vec();
    let header = parse_header(&response)?;
    if header.0 != id {
        return Err(HostError::Network("DNS response id mismatch".into()));
    }
    if header.1 & 0x0200 != 0 {
        response = query_tcp(resolver_host, resolver_port, &packet)?;
    }
    parse_response(&response)
}

fn query_tcp(host: &str, port: u16, packet: &[u8]) -> Result<Vec<u8>, HostError> {
    let addr = (host, port)
        .to_socket_addrs()
        .map_err(|error| HostError::Network(format!("resolve DNS server: {error}")))?
        .next()
        .ok_or_else(|| HostError::Network("DNS server has no address".into()))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|error| HostError::Network(format!("DNS TCP connect: {error}")))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    stream
        .write_all(&(packet.len() as u16).to_be_bytes())
        .map_err(|error| HostError::Network(format!("DNS TCP write: {error}")))?;
    stream
        .write_all(packet)
        .map_err(|error| HostError::Network(format!("DNS TCP write: {error}")))?;
    let mut len = [0u8; 2];
    stream
        .read_exact(&mut len)
        .map_err(|error| HostError::Network(format!("DNS TCP read: {error}")))?;
    let mut response = vec![0u8; u16::from_be_bytes(len) as usize];
    stream
        .read_exact(&mut response)
        .map_err(|error| HostError::Network(format!("DNS TCP read: {error}")))?;
    Ok(response)
}

fn parse_header(buffer: &[u8]) -> Result<(u16, u16), HostError> {
    if buffer.len() < 12 {
        return Err(HostError::Network("DNS response too short".into()));
    }
    let id = u16::from_be_bytes([buffer[0], buffer[1]]);
    let flags = u16::from_be_bytes([buffer[2], buffer[3]]);
    Ok((id, flags))
}

fn parse_response(buffer: &[u8]) -> Result<Vec<Record>, HostError> {
    if buffer.len() < 12 {
        return Err(HostError::Network("DNS response too short".into()));
    }
    let flags = u16::from_be_bytes([buffer[2], buffer[3]]);
    let rcode = flags & 0x000f;
    if rcode != 0 {
        return Err(HostError::Network(format!(
            "DNS response error code {rcode}"
        )));
    }
    let qdcount = u16::from_be_bytes([buffer[4], buffer[5]]) as usize;
    let ancount = u16::from_be_bytes([buffer[6], buffer[7]]) as usize;
    let mut pos = 12usize;
    for _ in 0..qdcount {
        let (_, next) = read_name(buffer, pos)?;
        pos = next + 4;
        if pos > buffer.len() {
            return Err(HostError::Network("DNS question truncated".into()));
        }
    }
    let mut records = Vec::new();
    for _ in 0..ancount {
        let (_, next) = read_name(buffer, pos)?;
        pos = next;
        if pos + 10 > buffer.len() {
            return Err(HostError::Network("DNS answer truncated".into()));
        }
        let rtype = u16::from_be_bytes([buffer[pos], buffer[pos + 1]]);
        let _class = u16::from_be_bytes([buffer[pos + 2], buffer[pos + 3]]);
        let ttl = u32::from_be_bytes([
            buffer[pos + 4],
            buffer[pos + 5],
            buffer[pos + 6],
            buffer[pos + 7],
        ]);
        let rdlength = u16::from_be_bytes([buffer[pos + 8], buffer[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlength > buffer.len() {
            return Err(HostError::Network("DNS rdata truncated".into()));
        }
        let rdata = &buffer[pos..pos + rdlength];
        let (rtype_name, value) = match rtype {
            1 if rdlength == 4 => (
                "A",
                Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]).to_string(),
            ),
            28 if rdlength == 16 => {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(rdata);
                ("AAAA", Ipv6Addr::from(octets).to_string())
            }
            2 | 5 | 12 => {
                let (value, _) = read_name(buffer, pos)?;
                (
                    match rtype {
                        2 => "NS",
                        5 => "CNAME",
                        _ => "PTR",
                    },
                    value,
                )
            }
            15 if rdlength >= 3 => {
                let preference = u16::from_be_bytes([rdata[0], rdata[1]]);
                let (exchange, _) = read_name(buffer, pos + 2)?;
                ("MX", format!("{preference} {exchange}"))
            }
            16 => {
                let mut text = String::new();
                let mut at = 0usize;
                while at < rdata.len() {
                    let len = rdata[at] as usize;
                    at += 1;
                    if at + len > rdata.len() {
                        break;
                    }
                    if !text.is_empty() {
                        text.push(' ');
                    }
                    text.push_str(&String::from_utf8_lossy(&rdata[at..at + len]));
                    at += len;
                }
                ("TXT", text)
            }
            33 if rdlength >= 7 => {
                let priority = u16::from_be_bytes([rdata[0], rdata[1]]);
                let weight = u16::from_be_bytes([rdata[2], rdata[3]]);
                let port = u16::from_be_bytes([rdata[4], rdata[5]]);
                let (target, _) = read_name(buffer, pos + 6)?;
                ("SRV", format!("{priority} {weight} {port} {target}"))
            }
            other => {
                let hex: String = rdata.iter().map(|byte| format!("{byte:02x}")).collect();
                ("UNKNOWN", format!("type={other} hex={hex}"))
            }
        };
        records.push(Record {
            rtype: rtype_name,
            ttl,
            value,
        });
        pos += rdlength;
    }
    Ok(records)
}

fn read_name(buffer: &[u8], start: usize) -> Result<(String, usize), HostError> {
    let mut labels = Vec::new();
    let mut pos = start;
    let mut next = None;
    let mut jumps = 0usize;
    loop {
        if pos >= buffer.len() {
            return Err(HostError::Network("DNS name truncated".into()));
        }
        let len = buffer[pos];
        pos += 1;
        if len == 0 {
            if next.is_none() {
                next = Some(pos);
            }
            break;
        }
        if len & 0xc0 == 0xc0 {
            if pos >= buffer.len() {
                return Err(HostError::Network(
                    "DNS compression pointer truncated".into(),
                ));
            }
            let pointer = (((len & 0x3f) as usize) << 8) | buffer[pos] as usize;
            pos += 1;
            if next.is_none() {
                next = Some(pos);
            }
            jumps += 1;
            if jumps > 16 {
                return Err(HostError::Network("DNS compression loop".into()));
            }
            pos = pointer;
            continue;
        }
        let len = len as usize;
        if pos + len > buffer.len() {
            return Err(HostError::Network("DNS label truncated".into()));
        }
        labels.push(String::from_utf8_lossy(&buffer[pos..pos + len]).to_string());
        pos += len;
    }
    Ok((labels.join("."), next.unwrap_or(pos)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_query() {
        let packet = build_query(0x1234, "example.com", 1).unwrap();
        assert_eq!(&packet[0..2], &[0x12, 0x34]);
        assert_eq!(&packet[4..6], &[0, 1]);
        assert!(packet.ends_with(&[0, 1, 0, 1]));
    }

    #[test]
    fn parses_a_record() {
        let mut packet = vec![
            0x12, 0x34, 0x81, 0x80, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00,
        ];
        packet.extend_from_slice(&encode_name("example.com").unwrap());
        packet.extend_from_slice(&[0, 1, 0, 1]);
        packet.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
        let records = parse_response(&packet).unwrap();
        assert_eq!(records[0].rtype, "A");
        assert_eq!(records[0].value, "93.184.216.34");
    }

    #[test]
    fn parses_resolvers() {
        assert_eq!(
            parse_resolver("8.8.8.8").unwrap(),
            ("8.8.8.8".to_string(), 53)
        );
        assert_eq!(
            parse_resolver("[2001:db8::1]:5353").unwrap(),
            ("2001:db8::1".to_string(), 5353)
        );
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;
    use crate::wasm::Scope;
    use crate::wasm::shared::SharedHost;
    use crate::wasm::state::HostState;
    use std::collections::{HashMap, HashSet};
    use std::net::UdpSocket;
    use std::sync::Arc;

    #[test]
    fn queries_a_local_resolver() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 512];
            let (read, peer) = socket.recv_from(&mut buffer).unwrap();
            let query = &buffer[..read];
            let mut response = Vec::new();
            response.extend_from_slice(&query[0..2]);
            response.extend_from_slice(&0x8180u16.to_be_bytes());
            response.extend_from_slice(&1u16.to_be_bytes());
            response.extend_from_slice(&1u16.to_be_bytes());
            response.extend_from_slice(&0u16.to_be_bytes());
            response.extend_from_slice(&0u16.to_be_bytes());
            response.extend_from_slice(&query[12..]);
            response
                .extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
            socket.send_to(&response, peer).unwrap();
        });
        let mut state = HostState::new(
            "test".into(),
            std::env::temp_dir(),
            Scope {
                allow_any: true,
                ..Scope::default()
            },
            HashSet::from(["dns".to_string()]),
            HashMap::new(),
            Arc::new(SharedHost::default()),
        );
        let result = op_dns_query(
            &mut state,
            &json!({
                "name": "example.com",
                "qtype": "A",
                "resolver": format!("127.0.0.1:{port}")
            }),
        )
        .unwrap();
        let result: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(result["records"][0]["value"], "93.184.216.34");
    }
}
