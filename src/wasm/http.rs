//! HTTP and named cookie sessions for component host calls.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use reqwest::redirect::Policy;
use serde_json::{json, Map, Value};

use crate::wasm::bindings::wt::windtoolkit::wt::types::HostError;
use crate::wasm::state::HostState;

#[derive(Debug, Clone, Default)]
pub struct Session {
    pub user_agent: String,
    pub cookies: HashMap<String, String>,
}

#[derive(Debug, Clone, Default)]
struct HttpReq {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Option<String>,
    timeout_ms: u64,
    follow: bool,
    max_bytes: Option<u64>,
}

fn parse_req(value: &Value) -> Result<HttpReq, HostError> {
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
        body: value.get("body").and_then(Value::as_str).map(str::to_string),
        timeout_ms: value
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(20_000)
            .clamp(1_000, 300_000),
        follow: value.get("follow").and_then(Value::as_bool).unwrap_or(true),
        max_bytes: value.get("max_bytes").and_then(Value::as_u64),
    })
}

struct RawResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    final_url: String,
    elapsed_ms: u64,
    redirects: u32,
    truncated: bool,
}

impl HostState {
    fn send_once(&self, req: &HttpReq, cookie: Option<&str>) -> Result<RawResponse, HostError> {
        self.check_url(&req.url)?;
        let client = Client::builder()
            .timeout(Duration::from_millis(req.timeout_ms))
            .redirect(if req.follow {
                Policy::limited(10)
            } else {
                Policy::none()
            })
            .build()
            .map_err(|error| HostError::Runtime(format!("HTTP client: {error}")))?;
        let method = reqwest::Method::from_bytes(req.method.as_bytes())
            .map_err(|error| HostError::Invalid(format!("invalid method: {error}")))?;
        let mut request = client.request(method, &req.url);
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
        let response = request
            .send()
            .map_err(|error| HostError::Network(format!("request failed: {error}")))?;
        let status = response.status().as_u16();
        let final_url = response.url().to_string();
        let headers: Vec<(String, String)> = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.to_string(),
                    value.to_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        let mut body = response
            .text()
            .map_err(|error| HostError::Network(format!("read body failed: {error}")))?;
        let truncated = truncate_chars(&mut body, req.max_bytes);
        Ok(RawResponse {
            status,
            headers,
            body,
            final_url,
            elapsed_ms: started.elapsed().as_millis() as u64,
            redirects: 0,
            truncated,
        })
    }

    pub fn op_http(&mut self, value: &Value) -> Result<String, HostError> {
        let req = parse_req(value)?;
        let response = self.send_once(&req, None)?;
        Ok(response_json(&response))
    }

    pub fn op_http_batch(&mut self, value: &Value) -> Result<String, HostError> {
        let requests = value
            .get("requests")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Invalid("missing requests".into()))?;
        let mut results = Vec::new();
        for item in requests {
            match parse_req(item).and_then(|req| self.send_once(&req, None)) {
                Ok(response) => results.push(json!({
                    "ok": true,
                    "status": response.status,
                    "headers": headers_object(&response.headers),
                    "body": response.body,
                    "bytes": response.body.len(),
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
        Ok(response_json(&response))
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
        };
        let response = self.session_follow(&session, &req)?;
        Ok(response_json(&response))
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

    fn session_follow(
        &mut self,
        name: &str,
        req: &HttpReq,
    ) -> Result<RawResponse, HostError> {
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
            current
                .headers
                .push(("User-Agent".to_string(), user_agent));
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
            let response = self.send_once(&current, Some(&cookie))?;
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
            return Ok(RawResponse { redirects, ..response });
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

fn response_json(response: &RawResponse) -> String {
    json!({
        "status": response.status,
        "headers": headers_object(&response.headers),
        "body": &response.body,
        "bytes": response.body.len(),
        "final_url": &response.final_url,
        "elapsed_ms": response.elapsed_ms,
        "redirects": response.redirects,
        "truncated": response.truncated,
    })
    .to_string()
}

fn truncate_chars(text: &mut String, max: Option<u64>) -> bool {
    let Some(max) = max else {
        return false;
    };
    if (text.len() as u64) <= max {
        return false;
    }
    let mut end = max as usize;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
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
