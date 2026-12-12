//! HTTP and named cookie sessions for component host calls.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;

use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{Map, Value, json};

use crate::wasm::Scope;
use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::proxy::ProxyConfig;
use crate::wasm::state::HostState;

/// Redirect hops one request may take. Every hop is re-checked against the
/// scope before it is followed, so this is a loop guard, not a trust boundary.
const MAX_REDIRECTS: usize = 10;

#[derive(Debug, Clone, Default)]
pub struct Session {
    pub user_agent: String,
    pub cookies: HashMap<String, String>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HttpReq {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    timeout_ms: u64,
    follow: bool,
    max_bytes: Option<u64>,
    binary: bool,
    tls_identity: Option<String>,
}

pub(crate) fn parse_req(value: &Value) -> Result<HttpReq, HostError> {
    let url = value
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| HostError::Invalid("missing url".into()))?
        .to_string();
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET")
        .to_ascii_uppercase();
    let mut headers = Vec::new();
    if let Some(object) = value.get("headers").and_then(Value::as_object) {
        for (name, value) in object {
            headers.push((name.clone(), value.as_str().unwrap_or("").to_string()));
        }
    }
    Ok(HttpReq {
        method,
        url,
        headers,
        body: value
            .get("body")
            .and_then(Value::as_str)
            .map(str::to_string),
        timeout_ms: value
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(20_000)
            .clamp(1_000, 300_000),
        follow: value.get("follow").and_then(Value::as_bool).unwrap_or(true),
        max_bytes: value.get("max_bytes").and_then(Value::as_u64),
        binary: value
            .get("binary")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        tls_identity: value
            .get("tls_identity")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

pub(crate) struct RawResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: String,
    pub(crate) body_bytes: Vec<u8>,
    pub(crate) final_url: String,
    pub(crate) elapsed_ms: u64,
    pub(crate) redirects: u32,
    pub(crate) truncated: bool,
}

fn parse_url(scope: &Scope, value: &str) -> Result<url::Url, HostError> {
    let parsed = url::Url::parse(value)
        .map_err(|error| HostError::Invalid(format!("invalid URL: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(HostError::Invalid(
            "only http/https URLs are allowed".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| HostError::Invalid("URL has no host".into()))?;
    if !scope.allows(host) {
        return Err(HostError::Denied(format!(
            "target {host} is not in the authorized scope; use --allow-host or --allow-any"
        )));
    }
    Ok(parsed)
}

pub(crate) fn send_request(
    scope: &Scope,
    proxy: Option<&ProxyConfig>,
    req: &HttpReq,
    cookie: Option<&str>,
    identity_pem: Option<(&[u8], &[u8])>,
) -> Result<RawResponse, HostError> {
    // The parsed URL is what gets requested: validating a string and then
    // sending the string again lets the two drift apart.
    let parsed = parse_url(scope, &req.url)?;
    let hops = Arc::new(AtomicU32::new(0));
    let redirect_hops = Arc::clone(&hops);
    // The policy callback cannot return a typed error, so it records the reason
    // here and the failure is turned into a `Denied` below.
    let denial: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let redirect_denial = Arc::clone(&denial);
    let scoped = scope.clone();
    let mut builder = Client::builder()
        .timeout(Duration::from_millis(req.timeout_ms))
        .redirect(if req.follow {
            // reqwest follows a 302 on its own and checks nothing, so the scope
            // is enforced here, per hop: the first URL passing `parse_url` says
            // nothing about where a redirect points.
            Policy::custom(move |attempt| {
                if attempt.previous().len() >= MAX_REDIRECTS {
                    return attempt.error("too many redirects");
                }
                // `Attempt::follow`/`error` take the attempt by value, so the
                // host is copied out before the borrow ends.
                let host = attempt.url().host_str().map(str::to_string);
                match host {
                    Some(host) if scoped.allows(&host) => {
                        redirect_hops.fetch_add(1, Ordering::Relaxed);
                        attempt.follow()
                    }
                    Some(host) => {
                        if let Ok(mut slot) = redirect_denial.lock() {
                            *slot = Some(format!(
                                "redirect to {host} is outside the authorized scope; \
                                 use --allow-host or --allow-any"
                            ));
                        }
                        attempt.error("redirect blocked by scope")
                    }
                    None => attempt.error("redirect target has no host"),
                }
            })
        } else {
            Policy::none()
        });
    if let Some(proxy) = proxy {
        builder = builder.proxy(
            reqwest::Proxy::all(proxy.reqwest_url())
                .map_err(|error| HostError::Runtime(format!("HTTP proxy: {error}")))?,
        );
    }
    if let Some(pem) = identity_pem {
        let identity = reqwest::Identity::from_pkcs8_pem(pem.0, pem.1)
            .map_err(|error| HostError::Runtime(format!("TLS identity: {error}")))?;
        builder = builder.identity(identity);
    }
    let client = builder
        .build()
        .map_err(|error| HostError::Runtime(format!("HTTP client: {error}")))?;
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|error| HostError::Invalid(format!("invalid method: {error}")))?;
    let mut request = client.request(method, parsed);
    for (name, value) in &req.headers {
        request = request.header(name, value);
    }
    if let Some(cookie) = cookie.filter(|cookie| !cookie.is_empty()) {
        request = request.header("Cookie", cookie);
    }
    if let Some(body) = &req.body {
        request = request.body(body.clone());
    }
    let started = Instant::now();
    let response = request.send().map_err(|error| {
        let denied = denial.lock().ok().and_then(|slot| slot.clone());
        match denied {
            Some(reason) => HostError::Denied(reason),
            None => HostError::Network(format!("request failed: {error}")),
        }
    })?;
    let status = response.status().as_u16();
    let final_url = response.url().to_string();
    let headers: Vec<(String, String)> = response
        .headers()
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap_or("").to_string()))
        .collect();
    let mut body_bytes = response
        .bytes()
        .map_err(|error| HostError::Network(format!("read body failed: {error}")))?
        .to_vec();
    let truncated = truncate_bytes(&mut body_bytes, req.max_bytes);
    let body = String::from_utf8_lossy(&body_bytes).to_string();
    Ok(RawResponse {
        status,
        headers,
        body,
        body_bytes,
        final_url,
        elapsed_ms: started.elapsed().as_millis() as u64,
        redirects: hops.load(Ordering::Relaxed),
        truncated,
    })
}

impl HostState {
    pub fn op_http(&mut self, value: &Value) -> Result<String, HostError> {
        let req = parse_req(value)?;
        let identity = req
            .tls_identity
            .as_deref()
            .and_then(|name| self.tls_identity(name));
        let response = send_request(
            &self.scope,
            self.shared.proxy(),
            &req,
            None,
            identity
                .as_ref()
                .map(|id| (id.cert.as_slice(), id.key.as_slice())),
        )?;
        Ok(response_json(&response, req.binary))
    }

    pub fn op_http_batch(&mut self, value: &Value) -> Result<String, HostError> {
        let requests = value
            .get("requests")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Invalid("missing requests".into()))?;
        let mut results = Vec::new();
        for item in requests {
            match parse_req(item).and_then(|req| {
                let identity = req
                    .tls_identity
                    .as_deref()
                    .and_then(|name| self.tls_identity(name));
                send_request(
                    &self.scope,
                    self.shared.proxy(),
                    &req,
                    None,
                    identity
                        .as_ref()
                        .map(|id| (id.cert.as_slice(), id.key.as_slice())),
                )
            }) {
                Ok(response) => results.push(json!({
                    "ok": true,
                    "status": response.status,
                    "headers": headers_object(&response.headers),
                    "body": response.body,
                    "bytes": response.body_bytes.len(),
                    "final_url": response.final_url,
                    "elapsed_ms": response.elapsed_ms,
                    "redirects": response.redirects,
                    "truncated": response.truncated,
                })),
                Err(error) => results.push(json!({ "ok": false, "error": err_text(&error) })),
            }
        }
        Ok(json!({ "results": results }).to_string())
    }

    pub fn op_session_open(&mut self, value: &Value) -> Result<String, HostError> {
        let name = required_str(value, "name")?;
        let user_agent = value
            .get("ua")
            .and_then(Value::as_str)
            .unwrap_or("wind-pi-wasm/0.1")
            .to_string();
        self.sessions.insert(
            name.clone(),
            Session {
                user_agent,
                cookies: HashMap::new(),
            },
        );
        Ok(json!({ "session": name }).to_string())
    }

    pub fn op_session_request(&mut self, value: &Value) -> Result<String, HostError> {
        let session = required_str(value, "session")?;
        let mut req = parse_req(value)?;
        req.follow = false;
        let response = self.session_follow(&session, &req)?;
        Ok(response_json(&response, req.binary))
    }

    pub fn op_session_form(&mut self, value: &Value) -> Result<String, HostError> {
        let session = required_str(value, "session")?;
        let url = required_str(value, "url")?;
        let method = value
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("POST")
            .to_ascii_uppercase();
        let fields = value
            .get("fields")
            .and_then(Value::as_object)
            .ok_or_else(|| HostError::Invalid("missing fields".into()))?;
        let mut encoder = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in fields {
            encoder.append_pair(name, value.as_str().unwrap_or(""));
        }
        let req = HttpReq {
            method,
            url,
            headers: vec![(
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            )],
            body: Some(encoder.finish()),
            timeout_ms: 20_000,
            follow: false,
            max_bytes: None,
            binary: false,
            tls_identity: None,
        };
        let response = self.session_follow(&session, &req)?;
        Ok(response_json(&response, false))
    }

    pub fn op_session_cookies(&mut self, value: &Value) -> Result<String, HostError> {
        let name = required_str(value, "session")?;
        let Some(session) = self.sessions.get(&name) else {
            return Err(HostError::Invalid(format!("session not found: {name}")));
        };
        let cookies: Vec<Value> = session
            .cookies
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value, "domain": "", "path": "/" }))
            .collect();
        Ok(json!({ "cookies": cookies }).to_string())
    }

    pub fn op_session_close(&mut self, value: &Value) -> Result<String, HostError> {
        let name = required_str(value, "session")?;
        self.sessions.remove(&name);
        Ok("{}".to_string())
    }

    fn session_follow(&mut self, name: &str, req: &HttpReq) -> Result<RawResponse, HostError> {
        let user_agent = {
            let Some(session) = self.sessions.get(name) else {
                return Err(HostError::Invalid(format!("session not found: {name}")));
            };
            session.user_agent.clone()
        };
        let mut current = req.clone();
        current.follow = false;
        if !current
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
        {
            current.headers.push(("User-Agent".to_string(), user_agent));
        }
        let mut redirects = 0u32;
        loop {
            // Re-read the jar on every hop so a 302's Set-Cookie applies to the
            // next request.
            let cookie = self
                .sessions
                .get(name)
                .map(cookie_header)
                .unwrap_or_default();
            let response = send_request(
                &self.scope,
                self.shared.proxy(),
                &current,
                Some(&cookie),
                None,
            )?;
            if let Some(session) = self.sessions.get_mut(name) {
                for (header, value) in &response.headers {
                    if header.eq_ignore_ascii_case("set-cookie")
                        && let Some((cookie_name, cookie_value)) = parse_set_cookie(value)
                    {
                        session.cookies.insert(cookie_name, cookie_value);
                    }
                }
            }
            if (300..400).contains(&response.status) && redirects < 5 {
                let Some(location) = response
                    .headers
                    .iter()
                    .find(|(header, _)| header.eq_ignore_ascii_case("location"))
                    .map(|(_, value)| value.clone())
                else {
                    return Ok(response);
                };
                let base = url::Url::parse(&current.url)
                    .map_err(|error| HostError::Invalid(format!("invalid URL: {error}")))?;
                let next = base
                    .join(&location)
                    .map_err(|error| HostError::Invalid(format!("invalid redirect: {error}")))?;
                current.url = next.to_string();
                current.method = "GET".to_string();
                current.body = None;
                redirects += 1;
                continue;
            }
            return Ok(RawResponse {
                redirects,
                ..response
            });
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

fn cookie_header(session: &Session) -> String {
    session
        .cookies
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn parse_set_cookie(raw: &str) -> Option<(String, String)> {
    let first = raw.split(';').next()?.trim();
    let (name, value) = first.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((name.to_string(), value.trim().to_string()))
}

fn headers_object(headers: &[(String, String)]) -> Value {
    let mut map = Map::new();
    for (name, value) in headers {
        map.insert(name.clone(), Value::String(value.clone()));
    }
    Value::Object(map)
}

fn response_json(response: &RawResponse, include_b64: bool) -> String {
    let mut value = json!({
        "status": response.status,
        "headers": headers_object(&response.headers),
        "body": &response.body,
        "bytes": response.body_bytes.len(),
        "final_url": &response.final_url,
        "elapsed_ms": response.elapsed_ms,
        "redirects": response.redirects,
        "truncated": response.truncated,
    });
    if include_b64 {
        value["body_b64"] =
            json!(base64::engine::general_purpose::STANDARD.encode(&response.body_bytes));
    }
    value.to_string()
}

/// One HTTP request for the host-side job runner.
pub fn run_request(
    scope: &Scope,
    proxy: Option<&ProxyConfig>,
    value: &Value,
    identity_pem: Option<(&[u8], &[u8])>,
) -> Result<Value, String> {
    let req = parse_req(value).map_err(|error| err_text(&error))?;
    let response =
        send_request(scope, proxy, &req, None, identity_pem).map_err(|error| err_text(&error))?;
    let mut value = json!({
        "status": response.status,
        "headers": headers_object(&response.headers),
        "body": response.body,
        "bytes": response.body_bytes.len(),
        "final_url": response.final_url,
        "elapsed_ms": response.elapsed_ms,
        "redirects": response.redirects,
        "truncated": response.truncated,
    });
    if req.binary {
        value["body_b64"] =
            json!(base64::engine::general_purpose::STANDARD.encode(&response.body_bytes));
    }
    Ok(value)
}

fn truncate_bytes(bytes: &mut Vec<u8>, max: Option<u64>) -> bool {
    let Some(max) = max else {
        return false;
    };
    if (bytes.len() as u64) <= max {
        return false;
    }
    bytes.truncate(max as usize);
    true
}

pub fn err_text(error: &HostError) -> String {
    match error {
        HostError::Denied(message) => format!("denied: {message}"),
        HostError::Invalid(message) => format!("invalid: {message}"),
        HostError::Network(message) => format!("network: {message}"),
        HostError::Timeout => "timeout".to_string(),
        HostError::Runtime(message) => format!("runtime: {message}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wasm::proxy::ProxyConfig;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn http_request_uses_proxy() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let read = stream.read(&mut buffer).unwrap();
            let request = String::from_utf8_lossy(&buffer[..read]);
            assert!(request.starts_with("GET http://127.0.0.1:1/ HTTP/1.1"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\n\r\nproxied")
                .unwrap();
        });
        let proxy = ProxyConfig::parse(&format!("http://127.0.0.1:{port}")).unwrap();
        let value = run_request(
            &Scope::default(),
            Some(&proxy),
            &json!({ "url": "http://127.0.0.1:1/" }),
            None,
        )
        .unwrap();
        assert_eq!(value["body"], "proxied");
    }

    /// A target that answers with a 302 must not hand a request to a host the
    /// scope never authorized. `Scope::default()` allows loopback only, so a
    /// redirect to `example.com` is the denial case.
    #[test]
    fn a_redirect_out_of_scope_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            stream
                .write_all(
                    b"HTTP/1.1 302 Found\r\nLocation: http://example.com/\r\nContent-Length: 0\r\n\r\n",
                )
                .unwrap();
        });
        let error = run_request(
            &Scope::default(),
            None,
            &json!({ "url": format!("http://127.0.0.1:{port}/") }),
            None,
        )
        .unwrap_err();
        assert!(
            error.contains("outside the authorized scope"),
            "expected a scope denial, got: {error}"
        );
    }
}
