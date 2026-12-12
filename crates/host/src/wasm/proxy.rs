//! Outbound proxy support for host network calls.
//!
//! HTTP(S) uses `CONNECT`; SOCKS5 and SOCKS4/SOCKS4A speak the wire protocol
//! directly. The proxy is host configuration, never a per-tool capability.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use base64::Engine as _;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyConfig {
    pub raw: String,
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

impl ProxyConfig {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let parsed = url::Url::parse(raw).map_err(|error| format!("invalid proxy URL: {error}"))?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        if !matches!(
            scheme.as_str(),
            "http" | "https" | "socks4" | "socks4a" | "socks5"
        ) {
            return Err(format!(
                "unsupported proxy scheme {scheme}; use http, https, socks4, socks4a or socks5"
            ));
        }
        let host = parsed
            .host_str()
            .filter(|host| !host.is_empty())
            .ok_or_else(|| "proxy URL has no host".to_string())?
            .to_string();
        let port = parsed
            .port_or_known_default()
            .unwrap_or(match scheme.as_str() {
                "https" => 443,
                "socks4" | "socks4a" | "socks5" => 1080,
                _ => 8080,
            });
        let username = (!parsed.username().is_empty()).then(|| parsed.username().to_string());
        let password = parsed.password().map(str::to_string);
        Ok(Self {
            raw: raw.to_string(),
            scheme,
            host,
            port,
            username,
            password,
        })
    }

    /// URL for `reqwest`, with credentials preserved.
    pub fn reqwest_url(&self) -> String {
        match (&self.username, &self.password) {
            (Some(user), Some(pass)) => {
                format!(
                    "{}://{}:{}@{}:{}",
                    self.scheme, user, pass, self.host, self.port
                )
            }
            (Some(user), None) => {
                format!("{}://{}@{}:{}", self.scheme, user, self.host, self.port)
            }
            _ => format!("{}://{}:{}", self.scheme, self.host, self.port),
        }
    }
}

/// Connect to `target` directly or through `proxy`.
pub fn connect_via(
    target_host: &str,
    target_port: u16,
    timeout: Duration,
    proxy: Option<&ProxyConfig>,
) -> Result<TcpStream, String> {
    let Some(proxy) = proxy else {
        return connect_direct(target_host, target_port, timeout);
    };
    let proxy_addr = (proxy.host.as_str(), proxy.port)
        .to_socket_addrs()
        .map_err(|error| format!("resolve proxy {}:{}: {error}", proxy.host, proxy.port))?
        .next()
        .ok_or_else(|| format!("proxy {}:{} has no address", proxy.host, proxy.port))?;
    let mut stream = TcpStream::connect_timeout(&proxy_addr, timeout)
        .map_err(|error| format!("connect proxy {}:{}: {error}", proxy.host, proxy.port))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    match proxy.scheme.as_str() {
        "http" => http_connect(&mut stream, target_host, target_port, proxy)?,
        "https" => {
            return Err(
                "HTTPS proxy is only supported for HTTP requests, not raw TCP; use http or socks5"
                    .to_string(),
            );
        }
        "socks5" => socks5(&mut stream, target_host, target_port, proxy)?,
        "socks4" | "socks4a" => socks4(&mut stream, target_host, target_port, proxy)?,
        other => return Err(format!("unsupported proxy scheme {other}")),
    }
    Ok(stream)
}

fn connect_direct(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let addr = (host, port)
        .to_socket_addrs()
        .map_err(|error| format!("resolve {host}:{port}: {error}"))?
        .next()
        .ok_or_else(|| format!("{host}:{port} has no address"))?;
    TcpStream::connect_timeout(&addr, timeout)
        .map_err(|error| format!("connect {host}:{port}: {error}"))
}

fn http_connect(
    stream: &mut TcpStream,
    host: &str,
    port: u16,
    proxy: &ProxyConfig,
) -> Result<(), String> {
    let authority = format!("{host}:{port}");
    let mut request = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some(user) = &proxy.username {
        let pass = proxy.password.as_deref().unwrap_or("");
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        request.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("proxy CONNECT write: {error}"))?;
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    while buffer.len() < 8192 {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                buffer.push(byte[0]);
                if buffer.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Err(error) => return Err(format!("proxy CONNECT read: {error}")),
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let status = text.lines().next().unwrap_or("");
    let code = status
        .split_whitespace()
        .nth(1)
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(0);
    if (200..300).contains(&code) {
        Ok(())
    } else {
        Err(format!("proxy CONNECT rejected: {status}"))
    }
}

fn read_exact(stream: &mut TcpStream, buffer: &mut [u8]) -> Result<(), String> {
    stream
        .read_exact(buffer)
        .map_err(|error| format!("proxy handshake read: {error}"))
}

fn socks5(
    stream: &mut TcpStream,
    host: &str,
    port: u16,
    proxy: &ProxyConfig,
) -> Result<(), String> {
    let with_auth = proxy.username.is_some();
    let methods: &[u8] = if with_auth { &[0x00, 0x02] } else { &[0x00] };
    let mut greeting = vec![0x05, methods.len() as u8];
    greeting.extend_from_slice(methods);
    stream
        .write_all(&greeting)
        .map_err(|error| format!("socks5 greeting: {error}"))?;
    let mut reply = [0u8; 2];
    read_exact(stream, &mut reply)?;
    if reply[0] != 0x05 {
        return Err(format!("socks5: bad version {}", reply[0]));
    }
    match reply[1] {
        0x00 => {}
        0x02 if with_auth => {
            let user = proxy.username.as_deref().unwrap_or("");
            let pass = proxy.password.as_deref().unwrap_or("");
            let mut auth = vec![0x01, user.len() as u8];
            auth.extend_from_slice(user.as_bytes());
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass.as_bytes());
            stream
                .write_all(&auth)
                .map_err(|error| format!("socks5 auth write: {error}"))?;
            let mut auth_reply = [0u8; 2];
            read_exact(stream, &mut auth_reply)?;
            if auth_reply[1] != 0x00 {
                return Err("socks5: authentication rejected".to_string());
            }
        }
        0xff => return Err("socks5: no acceptable authentication method".to_string()),
        method => return Err(format!("socks5: unexpected method {method}")),
    }

    let mut request = vec![0x05, 0x01, 0x00];
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        request.push(0x01);
        request.extend_from_slice(&ip.octets());
    } else {
        let bytes = host.as_bytes();
        if bytes.len() > 255 {
            return Err("socks5: target host name is too long".to_string());
        }
        request.push(0x03);
        request.push(bytes.len() as u8);
        request.extend_from_slice(bytes);
    }
    request.extend_from_slice(&port.to_be_bytes());
    stream
        .write_all(&request)
        .map_err(|error| format!("socks5 connect write: {error}"))?;

    let mut head = [0u8; 4];
    read_exact(stream, &mut head)?;
    if head[0] != 0x05 {
        return Err(format!("socks5: bad connect version {}", head[0]));
    }
    if head[1] != 0x00 {
        return Err(format!("socks5: connect failed with code {}", head[1]));
    }
    let address_len = match head[3] {
        0x01 => 4usize,
        0x04 => 16usize,
        0x03 => {
            let mut len = [0u8; 1];
            read_exact(stream, &mut len)?;
            len[0] as usize
        }
        other => return Err(format!("socks5: unknown address type {other}")),
    };
    let mut address = vec![0u8; address_len + 2];
    read_exact(stream, &mut address)?;
    Ok(())
}

fn socks4(
    stream: &mut TcpStream,
    host: &str,
    port: u16,
    proxy: &ProxyConfig,
) -> Result<(), String> {
    let user = proxy.username.as_deref().unwrap_or("");
    let mut request = vec![0x04, 0x01];
    request.extend_from_slice(&port.to_be_bytes());
    match host.parse::<Ipv4Addr>() {
        Ok(ip) => {
            request.extend_from_slice(&ip.octets());
            request.extend_from_slice(user.as_bytes());
            request.push(0);
        }
        Err(_) if proxy.scheme == "socks4a" => {
            request.extend_from_slice(&[0, 0, 0, 1]);
            request.extend_from_slice(user.as_bytes());
            request.push(0);
            request.extend_from_slice(host.as_bytes());
            request.push(0);
        }
        Err(_) => {
            return Err(
                "socks4: target must be an IPv4 address (use socks4a for names)".to_string(),
            );
        }
    }
    stream
        .write_all(&request)
        .map_err(|error| format!("socks4 connect write: {error}"))?;
    let mut reply = [0u8; 8];
    read_exact(stream, &mut reply)?;
    if reply[1] != 0x5a {
        return Err(format!("socks4: connect rejected with code {}", reply[1]));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn http_connect_tunnels_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut header = Vec::new();
            let mut byte = [0u8; 1];
            while !header.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).unwrap_or(0) == 0 {
                    return;
                }
                header.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .unwrap();
            let mut buffer = [0u8; 4];
            stream.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"ping");
            stream.write_all(b"pong").unwrap();
        });
        let proxy = ProxyConfig::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let mut stream =
            connect_via("example.com", 80, Duration::from_secs(2), Some(&proxy)).unwrap();
        stream.write_all(b"ping").unwrap();
        let mut buffer = [0u8; 4];
        stream.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"pong");
    }

    #[test]
    fn socks5_tunnels_bytes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut greeting = [0u8; 2];
            stream.read_exact(&mut greeting).unwrap();
            let mut methods = vec![0u8; greeting[1] as usize];
            stream.read_exact(&mut methods).unwrap();
            stream.write_all(&[0x05, 0x00]).unwrap();
            let mut head = [0u8; 4];
            stream.read_exact(&mut head).unwrap();
            let address_len = match head[3] {
                0x01 => 4,
                0x04 => 16,
                0x03 => {
                    let mut len = [0u8; 1];
                    stream.read_exact(&mut len).unwrap();
                    len[0] as usize
                }
                _ => 0,
            };
            let mut address = vec![0u8; address_len + 2];
            stream.read_exact(&mut address).unwrap();
            stream
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .unwrap();
            let mut buffer = [0u8; 4];
            stream.read_exact(&mut buffer).unwrap();
            assert_eq!(&buffer, b"ping");
            stream.write_all(b"pong").unwrap();
        });
        let proxy = ProxyConfig::parse(&format!("socks5://127.0.0.1:{port}")).unwrap();
        let mut stream =
            connect_via("example.com", 80, Duration::from_secs(2), Some(&proxy)).unwrap();
        stream.write_all(b"ping").unwrap();
        let mut buffer = [0u8; 4];
        stream.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"pong");
    }

    #[test]
    fn parses_supported_proxies() {
        let proxy = ProxyConfig::parse("socks5://user:pass@127.0.0.1:1080").unwrap();
        assert_eq!(proxy.scheme, "socks5");
        assert_eq!(proxy.host, "127.0.0.1");
        assert_eq!(proxy.port, 1080);
        assert_eq!(proxy.username.as_deref(), Some("user"));
        assert_eq!(proxy.password.as_deref(), Some("pass"));
        assert!(ProxyConfig::parse("ftp://127.0.0.1:21").is_err());
    }

    #[test]
    fn default_ports_follow_scheme() {
        assert_eq!(ProxyConfig::parse("http://127.0.0.1").unwrap().port, 80);
        assert_eq!(ProxyConfig::parse("socks5://127.0.0.1").unwrap().port, 1080);
        assert_eq!(ProxyConfig::parse("https://127.0.0.1").unwrap().port, 443);
    }
}
