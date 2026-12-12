//! Host state for one wasm component instance.
//!
//! typed 域 trait 把强类型请求转成旧 dispatch 的 JSON 载荷；Scope、能力白名单
//! 与审计仍在 dispatch 一处收口，不因 ABI 拆域而出现第二条校验路径。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde::de::DeserializeOwned;
use serde_json::Value;
use wasmtime::component::ResourceTable;
use wasmtime::{StoreLimits, StoreLimitsBuilder};

use crate::wasm::bindings::wt::windtoolkit::wt;
use crate::wasm::scope::Scope;
use crate::wasm::shared::SharedHost;

use wt::host_types::HostError;

const DEFAULT_COMPONENT_MEMORY_MB: usize = 512;

/// Timer resource used by `wasi:clocks` + `wasi:io/poll`.
pub struct Pollable {
    pub deadline: Instant,
}

impl Pollable {
    pub fn ready(&self) -> bool {
        Instant::now() >= self.deadline
    }

    pub fn remaining(&self) -> std::time::Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
}

pub struct WasiError;
pub struct InputStream;
pub struct OutputStream;
pub struct TerminalInput;
pub struct TerminalOutput;

pub struct HostState {
    pub table: ResourceTable,
    pub limits: StoreLimits,
    pub data_dir: PathBuf,
    pub monotonic_start: Instant,
    pub scope: Scope,
    pub capabilities: HashSet<String>,
    pub tool_capabilities: HashMap<String, HashSet<String>>,
    pub current_tool: Option<String>,
    pub component_id: String,
    pub sessions: HashMap<String, crate::wasm::http::Session>,
    pub listeners: HashMap<String, crate::wasm::listener::Listener>,
    pub shared: Arc<SharedHost>,
}

impl HostState {
    pub fn new(
        component_id: String,
        data_dir: PathBuf,
        scope: Scope,
        capabilities: HashSet<String>,
        tool_capabilities: HashMap<String, HashSet<String>>,
        shared: Arc<SharedHost>,
    ) -> Self {
        Self {
            table: ResourceTable::new(),
            limits: StoreLimitsBuilder::new()
                .memory_size(
                    scope
                        .component_limits
                        .get(&component_id)
                        .map(|limit| limit.memory_mb.saturating_mul(1024 * 1024) as usize)
                        .unwrap_or(DEFAULT_COMPONENT_MEMORY_MB * 1024 * 1024),
                )
                .build(),
            data_dir,
            monotonic_start: Instant::now(),
            scope,
            capabilities,
            tool_capabilities,
            current_tool: None,
            component_id,
            sessions: HashMap::new(),
            listeners: HashMap::new(),
            shared,
        }
    }

    fn require(&self, capability: &str) -> Result<(), HostError> {
        let capabilities = match &self.current_tool {
            Some(tool) => self.tool_capabilities.get(tool),
            None => Some(&self.capabilities),
        };
        if capabilities.is_some_and(|set| set.contains(capability)) {
            Ok(())
        } else {
            Err(HostError::Denied(format!(
                "tool {} did not declare {capability}",
                self.current_tool.as_deref().unwrap_or("<none>")
            )))
        }
    }

    fn audit(&self, event: &str, payload: Value) {
        let line = serde_json::json!({
            "ts": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            "component": self.component_id,
            "event": event,
            "payload": payload,
        })
        .to_string();
        use std::io::Write;
        let path = self.data_dir.join("audit.jsonl");
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    pub fn check_host(&self, host: &str) -> Result<(), HostError> {
        if self.scope.allows(host) {
            Ok(())
        } else {
            Err(HostError::Denied(format!(
                "target {host} is not in the authorized scope; use --allow-host or --allow-any"
            )))
        }
    }

    /// The single gate + dispatch path all typed domains funnel into.
    fn dispatch(&mut self, method: &str, payload: Value) -> Result<String, HostError> {
        let capability = capability_for(method)
            .ok_or_else(|| HostError::Denied(format!("unknown host method: {method}")))?;
        self.require(capability)?;
        self.audit(
            "host.call",
            serde_json::json!({ "method": method, "tool": self.current_tool }),
        );
        match method {
            "http" => self.op_http(&payload),
            "http_batch" => self.op_http_batch(&payload),
            "session_open" => self.op_session_open(&payload),
            "session_request" => self.op_session_request(&payload),
            "session_form" => self.op_session_form(&payload),
            "session_cookies" => self.op_session_cookies(&payload),
            "session_close" => self.op_session_close(&payload),
            "tcp" => self.op_tcp(&payload),
            "tcp_batch" => self.op_tcp_batch(&payload),
            "tcp_open" => self.op_tcp_open(&payload),
            "tcp_step" => self.op_tcp_step(&payload),
            "tcp_close" => self.op_tcp_close(&payload),
            "job_start" => self.op_job_start(&payload),
            "job_resume" => self.op_job_resume(&payload),
            "job_poll" => self.op_job_poll(&payload),
            "job_cancel" => self.op_job_cancel(&payload),
            "job_should_stop" => self.op_job_should_stop(&payload),
            "job_report_hit" => self.op_job_report_hit(&payload),
            "wordlist_open" => self.op_wordlist_open(&payload),
            "wordlist_next" => self.op_wordlist_next(&payload),
            "wordlist_seek" => self.op_wordlist_seek(&payload),
            "wordlist_close" => self.op_wordlist_close(&payload),
            "udp" => self.op_udp(&payload),
            "dns" => self.op_dns(&payload),
            "dns_query" => crate::wasm::dns::op_dns_query(self, &payload),
            "tls_cert" => self.op_tls_cert(&payload),
            "sysinfo" => self.op_sysinfo(&payload),
            "kb_search" => self.op_kb_search(&payload),
            "tls_identity_set" => self.op_tls_identity_set(&payload),
            "tls_identity_close" => self.op_tls_identity_close(&payload),
            "listener_open" => self.op_listener_open(&payload),
            "listener_poll" => self.op_listener_poll(&payload),
            "listener_close" => self.op_listener_close(&payload),
            "fs_list" => self.op_fs_list(&payload),
            "fs_read" => self.op_fs_read(&payload),
            "raw_store" => self.op_raw_store(&payload),
            "raw_store_bytes" => self.op_raw_store_bytes(&payload),
            "raw_stat" => self.op_raw_stat(&payload),
            "kv_get" => self.op_kv_get(&payload),
            "kv_put" => self.op_kv_put(&payload),
            "audit" => {
                self.audit(
                    payload
                        .get("event")
                        .and_then(Value::as_str)
                        .unwrap_or("component"),
                    payload.get("payload").cloned().unwrap_or(Value::Null),
                );
                Ok("{}".to_string())
            }
            _ => Err(HostError::Denied(format!("unknown host method: {method}"))),
        }
    }

    fn call<T: DeserializeOwned>(&mut self, method: &str, payload: Value) -> Result<T, HostError> {
        let text = self.dispatch(method, payload)?;
        serde_json::from_str(&text)
            .map_err(|error| HostError::Runtime(format!("{method} returned invalid JSON: {error}")))
    }

    fn call_unit(&mut self, method: &str, payload: Value) -> Result<(), HostError> {
        self.dispatch(method, payload)?;
        Ok(())
    }

    fn text(&mut self, method: &str, payload: Value) -> Result<String, HostError> {
        self.dispatch(method, payload)
    }
}

fn value<T: serde::Serialize>(input: &T) -> Result<Value, HostError> {
    serde_json::to_value(input)
        .map_err(|error| HostError::Invalid(format!("payload is not serializable: {error}")))
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, HostError> {
    v.get(key)
        .ok_or_else(|| HostError::Invalid(format!("missing field: {key}")))
}

/// The legacy host returns headers as a JSON object; the WIT contract uses a
/// list<header>. Normalize at the ABI boundary, not in the domain logic.
fn normalize_http_headers(value: &mut Value) {
    if let Some(Value::Object(map)) = value.get("headers") {
        let headers: Vec<Value> = map
            .iter()
            .map(|(name, val)| {
                serde_json::json!({
                    "name": name,
                    "value": val.as_str().unwrap_or(""),
                })
            })
            .collect();
        value["headers"] = Value::Array(headers);
    }
}

/// WIT uses `list<header>`; the legacy host parser expects a JSON object.
fn normalize_request_headers(value: &mut Value, key: &str) {
    if let Some(Value::Array(list)) = value.get(key) {
        let mut map = serde_json::Map::new();
        for header in list {
            if let Some(name) = header.get("name").and_then(Value::as_str) {
                map.insert(
                    name.to_string(),
                    header
                        .get("value")
                        .and_then(Value::as_str)
                        .map(|value| Value::String(value.to_string()))
                        .unwrap_or(Value::Null),
                );
            }
        }
        value[key] = Value::Object(map);
    }
}

impl HostState {
    fn http_call(
        &mut self,
        method: &str,
        mut payload: Value,
    ) -> Result<wt::host_types::HttpResponse, HostError> {
        normalize_request_headers(&mut payload, "headers");
        let mut value: Value = self.call(method, payload)?;
        normalize_http_headers(&mut value);
        serde_json::from_value(value)
            .map_err(|error| HostError::Runtime(format!("bad http response: {error}")))
    }
}

// ---------------------------------------------------------------- log / audit

impl wt::log::Host for HostState {
    fn emit(&mut self, level: wt::log::Level, message: String) {
        let tag = match level {
            wt::log::Level::Debug => "debug",
            wt::log::Level::Info => "info",
            wt::log::Level::Warn => "warn",
            wt::log::Level::Error => "error",
        };
        eprintln!("[wasm:{tag}] {message}");
    }
}

impl wt::audit::Host for HostState {
    fn emit(&mut self, event: String, payload: String) -> Result<(), HostError> {
        let payload: Value = serde_json::from_str(&payload)
            .map_err(|error| HostError::Invalid(format!("payload is not JSON: {error}")))?;
        self.call_unit(
            "audit",
            serde_json::json!({ "event": event, "payload": payload }),
        )
    }
}

// ---------------------------------------------------------------- http

impl wt::http::Host for HostState {
    fn request(
        &mut self,
        req: wt::host_types::HttpRequest,
    ) -> Result<wt::host_types::HttpResponse, HostError> {
        self.http_call("http", value(&req)?)
    }

    fn batch(
        &mut self,
        reqs: Vec<wt::host_types::HttpRequest>,
        concurrency: u32,
    ) -> Result<Vec<Result<wt::host_types::HttpResponse, String>>, HostError> {
        let mut payload = serde_json::json!({
            "requests": reqs,
            "concurrency": concurrency,
        });
        if let Some(requests) = payload.get_mut("requests").and_then(Value::as_array_mut) {
            for request in requests {
                normalize_request_headers(request, "headers");
            }
        }
        let out: Value = self.call("http_batch", payload)?;
        let results = out
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Runtime("http_batch did not return results".to_string()))?;
        results
            .iter()
            .map(
                |item| -> Result<Result<wt::host_types::HttpResponse, String>, HostError> {
                    if item.get("ok").and_then(Value::as_bool) == Some(false) {
                        Ok(Err(item
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("请求失败")
                            .to_string()))
                    } else {
                        let mut response = item.clone();
                        normalize_http_headers(&mut response);
                        let parsed: wt::host_types::HttpResponse = serde_json::from_value(response)
                            .map_err(|error| {
                                HostError::Runtime(format!("bad http response: {error}"))
                            })?;
                        Ok(Ok(parsed))
                    }
                },
            )
            .collect()
    }

    fn session_open(
        &mut self,
        name: String,
        base_url: String,
        ua: String,
    ) -> Result<String, HostError> {
        let out: Value = self.call(
            "session_open",
            serde_json::json!({ "name": name, "base_url": base_url, "ua": ua }),
        )?;
        Ok(field(&out, "session")?.as_str().unwrap_or("").to_string())
    }

    fn session_request(
        &mut self,
        session: String,
        req: wt::host_types::HttpRequest,
    ) -> Result<wt::host_types::HttpResponse, HostError> {
        let mut payload = value(&req)?;
        payload["session"] = Value::String(session);
        self.http_call("session_request", payload)
    }

    fn session_form(
        &mut self,
        session: String,
        url: String,
        fields: Vec<wt::host_types::Header>,
        method: String,
    ) -> Result<wt::host_types::HttpResponse, HostError> {
        let mut payload = serde_json::json!({
            "session": session,
            "url": url,
            "fields": fields,
            "method": method,
        });
        normalize_request_headers(&mut payload, "fields");
        self.http_call("session_form", payload)
    }

    fn session_cookies(&mut self, session: String) -> Result<Vec<String>, HostError> {
        let out: Value = self.call("session_cookies", serde_json::json!({ "session": session }))?;
        let cookies = out
            .get("cookies")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                HostError::Runtime("session_cookies did not return cookies".to_string())
            })?;
        Ok(cookies
            .iter()
            .map(|cookie| serde_json::to_string(cookie).unwrap_or_else(|_| "{}".to_string()))
            .collect())
    }

    fn session_close(&mut self, session: String) -> Result<(), HostError> {
        self.call_unit("session_close", serde_json::json!({ "session": session }))
    }
}

// ---------------------------------------------------------------- net

impl wt::net_tcp::Host for HostState {
    fn probe(
        &mut self,
        req: wt::host_types::TcpRequest,
    ) -> Result<wt::host_types::TcpResponse, HostError> {
        self.call("tcp", value(&req)?)
    }

    fn batch(
        &mut self,
        targets: Vec<wt::host_types::TcpRequest>,
        concurrency: u32,
    ) -> Result<Vec<wt::host_types::TcpResponse>, HostError> {
        let out: Value = self.call(
            "tcp_batch",
            serde_json::json!({ "targets": targets, "concurrency": concurrency }),
        )?;
        let results = out
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Runtime("tcp_batch did not return results".to_string()))?;
        results
            .iter()
            .map(|item| serde_json::from_value(item.clone()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| HostError::Runtime(format!("bad tcp response: {error}")))
    }

    fn open(
        &mut self,
        host: String,
        port: u16,
        tls: bool,
        server_name: String,
        connect_ms: u64,
    ) -> Result<String, HostError> {
        let out: Value = self.call(
            "tcp_open",
            serde_json::json!({
                "host": host,
                "port": port,
                "tls": tls,
                "server_name": server_name,
                "connect_ms": connect_ms,
            }),
        )?;
        Ok(field(&out, "handle")?.as_str().unwrap_or("").to_string())
    }

    fn step(
        &mut self,
        handle: String,
        payload_b64: String,
        read_ms: u64,
        expect_bytes: u32,
    ) -> Result<wt::host_types::TcpStepReply, HostError> {
        self.call(
            "tcp_step",
            serde_json::json!({
                "handle": handle,
                "payload_b64": payload_b64,
                "read_ms": read_ms,
                "expect_bytes": expect_bytes,
            }),
        )
    }

    fn close(&mut self, handle: String) -> Result<(), HostError> {
        self.call_unit("tcp_close", serde_json::json!({ "handle": handle }))
    }
}

impl wt::net_udp::Host for HostState {
    fn probe(
        &mut self,
        req: wt::host_types::UdpRequest,
    ) -> Result<wt::host_types::UdpResponse, HostError> {
        self.call("udp", value(&req)?)
    }
}

impl wt::net_dns::Host for HostState {
    fn resolve(&mut self, name: String, rtype: String) -> Result<Vec<String>, HostError> {
        let out: Value = self.call("dns", serde_json::json!({ "name": name, "rtype": rtype }))?;
        Ok(out
            .get("records")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    fn query(
        &mut self,
        name: String,
        qtype: String,
        resolver: Option<String>,
    ) -> Result<Vec<wt::host_types::DnsRecord>, HostError> {
        let mut payload = serde_json::json!({ "name": name, "qtype": qtype });
        if let Some(resolver) = resolver {
            payload["resolver"] = Value::String(resolver);
        }
        let out: Value = self.call("dns_query", payload)?;
        out.get("records")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Runtime("dns_query did not return records".to_string()))?
            .iter()
            .map(|item| {
                let mut record = item.clone();
                if record.get("kind").is_none() {
                    record["kind"] = record.get("type").cloned().unwrap_or(Value::Null);
                }
                serde_json::from_value(record)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| HostError::Runtime(format!("bad dns record: {error}")))
    }
}

impl wt::net_listen::Host for HostState {
    fn open(
        &mut self,
        bind: String,
        port: u16,
        id: String,
        tls_identity: String,
    ) -> Result<wt::host_types::ListenerInfo, HostError> {
        self.call(
            "listener_open",
            serde_json::json!({
                "bind": bind,
                "port": port,
                "id": id,
                "tls_identity": tls_identity,
            }),
        )
    }

    fn poll(&mut self, id: String, wait_ms: u64) -> Result<String, HostError> {
        self.text(
            "listener_poll",
            serde_json::json!({ "id": id, "wait_ms": wait_ms }),
        )
    }

    fn close(&mut self, id: String) -> Result<String, HostError> {
        self.text("listener_close", serde_json::json!({ "id": id }))
    }
}

impl wt::tls::Host for HostState {
    fn cert(
        &mut self,
        host: String,
        port: u16,
        server_name: String,
    ) -> Result<wt::host_types::CertInfo, HostError> {
        self.call(
            "tls_cert",
            serde_json::json!({ "host": host, "port": port, "server_name": server_name }),
        )
    }

    fn identity_set(
        &mut self,
        name: String,
        cert_b64: String,
        key_b64: String,
    ) -> Result<String, HostError> {
        self.text(
            "tls_identity_set",
            serde_json::json!({ "name": name, "cert_b64": cert_b64, "key_b64": key_b64 }),
        )
    }

    fn identity_close(&mut self, name: String) -> Result<String, HostError> {
        self.text("tls_identity_close", serde_json::json!({ "name": name }))
    }
}

// ---------------------------------------------------------------- fs / store

impl wt::fs::Host for HostState {
    fn entries(
        &mut self,
        req: wt::host_types::FsListRequest,
    ) -> Result<Vec<wt::host_types::FsEntry>, HostError> {
        let out: Value = self.call("fs_list", value(&req)?)?;
        out.get("entries")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Runtime("fs_list did not return entries".to_string()))?
            .iter()
            .map(|item| serde_json::from_value(item.clone()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| HostError::Runtime(format!("bad fs entry: {error}")))
    }

    fn read(
        &mut self,
        path: String,
        max_bytes: u64,
        binary: bool,
    ) -> Result<wt::host_types::FsContent, HostError> {
        let mut value: Value = self.call(
            "fs_read",
            serde_json::json!({ "path": path, "max_bytes": max_bytes, "binary": binary }),
        )?;
        if value.get("text").is_none() {
            value["text"] = value.get("content").cloned().unwrap_or(Value::Null);
        }
        if value.get("bytes_b64").is_none() {
            value["bytes_b64"] = value.get("content_b64").cloned().unwrap_or(Value::Null);
        }
        serde_json::from_value(value)
            .map_err(|error| HostError::Runtime(format!("bad fs content: {error}")))
    }
}

impl wt::store::Host for HostState {
    fn kb_search(
        &mut self,
        query: String,
        top: u32,
    ) -> Result<Vec<wt::host_types::KbHit>, HostError> {
        let out: Value = self.call(
            "kb_search",
            serde_json::json!({ "query": query, "top": top }),
        )?;
        out.get("hits")
            .and_then(Value::as_array)
            .ok_or_else(|| HostError::Runtime("kb_search did not return hits".to_string()))?
            .iter()
            .map(|item| serde_json::from_value(item.clone()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| HostError::Runtime(format!("bad kb hit: {error}")))
    }

    fn kv_get(&mut self, ns: String, key: String) -> Result<Option<String>, HostError> {
        let out: Value = self.call("kv_get", serde_json::json!({ "ns": ns, "key": key }))?;
        Ok(match out.get("value") {
            Some(Value::Null) | None => None,
            Some(v) => Some(serde_json::to_string(v).unwrap_or_else(|_| "null".to_string())),
        })
    }

    fn kv_put(&mut self, ns: String, key: String, value: String) -> Result<(), HostError> {
        let value: Value = serde_json::from_str(&value)
            .map_err(|error| HostError::Invalid(format!("payload is not JSON: {error}")))?;
        self.call_unit(
            "kv_put",
            serde_json::json!({ "ns": ns, "key": key, "value": value }),
        )
    }

    fn raw_store(
        &mut self,
        name: String,
        content: String,
        mime: String,
    ) -> Result<String, HostError> {
        self.text(
            "raw_store",
            serde_json::json!({ "name": name, "content": content, "mime": mime }),
        )
    }

    fn raw_write(
        &mut self,
        file: String,
        content_b64: String,
        ext: String,
        offset: Option<u64>,
        digest: bool,
    ) -> Result<String, HostError> {
        let mut payload = serde_json::json!({
            "file": file,
            "content_b64": content_b64,
            "ext": ext,
            "digest": digest,
        });
        if let Some(offset) = offset {
            payload["offset"] = Value::from(offset);
        }
        self.text("raw_store", payload)
    }

    fn raw_store_bytes(
        &mut self,
        name: String,
        content_b64: String,
        mime: String,
    ) -> Result<String, HostError> {
        self.text(
            "raw_store_bytes",
            serde_json::json!({ "name": name, "content_b64": content_b64, "mime": mime }),
        )
    }

    fn raw_stat(&mut self, file: String, digest: bool) -> Result<String, HostError> {
        self.text(
            "raw_stat",
            serde_json::json!({ "file": file, "digest": digest }),
        )
    }
}

// ---------------------------------------------------------------- jobs / wordlist / sysinfo

impl wt::jobs::Host for HostState {
    fn start(
        &mut self,
        spec: String,
        concurrency: u32,
        rate_per_sec: u32,
    ) -> Result<String, HostError> {
        let mut payload: Value = serde_json::from_str(&spec)
            .map_err(|error| HostError::Invalid(format!("job spec is not JSON: {error}")))?;
        if let Value::Object(map) = &mut payload {
            map.insert("concurrency".into(), Value::from(concurrency));
            map.insert("rate_per_sec".into(), Value::from(rate_per_sec));
        } else {
            return Err(HostError::Invalid("job spec must be an object".to_string()));
        }
        let out: Value = self.call("job_start", payload)?;
        Ok(field(&out, "job_id")?.as_str().unwrap_or("").to_string())
    }

    fn should_stop(&mut self, job_id: String) -> Result<bool, HostError> {
        let out: Value = self.call("job_should_stop", serde_json::json!({ "job_id": job_id }))?;
        Ok(out.get("stop").and_then(Value::as_bool).unwrap_or(false))
    }

    fn report_hit(&mut self, job_id: String, hit: String) -> Result<bool, HostError> {
        let mut payload: Value = serde_json::from_str(&hit)
            .map_err(|error| HostError::Invalid(format!("hit is not JSON: {error}")))?;
        if let Value::Object(map) = &mut payload {
            map.insert("job_id".into(), Value::String(job_id));
        }
        let out: Value = self.call("job_report_hit", payload)?;
        Ok(out
            .get("stop_triggered")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    fn resume(&mut self, job_id: String) -> Result<String, HostError> {
        self.text("job_resume", serde_json::json!({ "job_id": job_id }))
    }

    fn poll(&mut self, job_id: String, wait_ms: u64) -> Result<String, HostError> {
        self.text(
            "job_poll",
            serde_json::json!({ "job_id": job_id, "wait_ms": wait_ms }),
        )
    }

    fn cancel(&mut self, job_id: String) -> Result<(), HostError> {
        self.call_unit("job_cancel", serde_json::json!({ "job_id": job_id }))
    }
}

impl wt::wordlist::Host for HostState {
    fn open_path(&mut self, path: String) -> Result<wt::host_types::WordlistInfo, HostError> {
        self.call("wordlist_open", serde_json::json!({ "path": path }))
    }

    fn open_words(
        &mut self,
        words: Vec<String>,
    ) -> Result<wt::host_types::WordlistInfo, HostError> {
        self.call("wordlist_open", serde_json::json!({ "words": words }))
    }

    fn open_pairs(
        &mut self,
        pairs: Vec<String>,
    ) -> Result<wt::host_types::WordlistInfo, HostError> {
        self.call("wordlist_open", serde_json::json!({ "pairs": pairs }))
    }

    fn next(&mut self, handle: String, n: u32) -> Result<(Vec<String>, bool), HostError> {
        let out: Value = self.call(
            "wordlist_next",
            serde_json::json!({ "handle": handle, "n": n }),
        )?;
        let items = out
            .get("items")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok((
            items,
            out.get("done").and_then(Value::as_bool).unwrap_or(true),
        ))
    }

    fn seek(&mut self, handle: String, position: u32) -> Result<(), HostError> {
        self.call_unit(
            "wordlist_seek",
            serde_json::json!({ "handle": handle, "position": position }),
        )
    }

    fn close(&mut self, handle: String) -> Result<(), HostError> {
        self.call_unit("wordlist_close", serde_json::json!({ "handle": handle }))
    }
}

impl wt::sysinfo::Host for HostState {
    fn host(&mut self) -> Result<String, HostError> {
        self.text("sysinfo", serde_json::json!({ "what": "host" }))
    }

    fn net(&mut self) -> Result<String, HostError> {
        self.text("sysinfo", serde_json::json!({ "what": "net" }))
    }
}

fn capability_for(method: &str) -> Option<&'static str> {
    match method {
        "http" | "http_batch" => Some("http"),
        "session_open" | "session_request" | "session_form" | "session_cookies"
        | "session_close" => Some("session"),
        "tcp" | "tcp_batch" => Some("tcp"),
        "tcp_open" | "tcp_step" | "tcp_close" => Some("tcp_stream"),
        "job_start" | "job_resume" | "job_poll" | "job_cancel" | "job_should_stop"
        | "job_report_hit" => Some("job"),
        "wordlist_open" | "wordlist_next" | "wordlist_seek" | "wordlist_close" => Some("wordlist"),
        "udp" => Some("udp"),
        "dns" | "dns_query" => Some("dns"),
        "tls_cert" => Some("tls"),
        "sysinfo" => Some("sysinfo"),
        "kb_search" => Some("kb"),
        "raw_store" | "raw_store_bytes" | "raw_stat" => Some("store"),
        "fs_list" | "fs_read" => Some("fs"),
        "listener_open" | "listener_poll" | "listener_close" => Some("listen"),
        "tls_identity_set" | "tls_identity_close" => Some("tls_identity"),
        "kv_get" | "kv_put" => Some("kv"),
        "audit" => Some("audit"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_tool_capabilities_override_component_union() {
        let mut state = HostState::new(
            "test".into(),
            std::path::PathBuf::from("."),
            Scope::default(),
            HashSet::from(["http".to_string(), "tcp".to_string()]),
            HashMap::from([("tool.a".to_string(), HashSet::from(["tcp".to_string()]))]),
            Arc::new(SharedHost::default()),
        );
        state.current_tool = Some("tool.a".to_string());
        assert!(state.require("tcp").is_ok());
        assert!(state.require("http").is_err());
        state.current_tool = Some("unknown".to_string());
        assert!(state.require("tcp").is_err());
    }

    #[test]
    fn capability_mapping() {
        assert_eq!(capability_for("http"), Some("http"));
        assert_eq!(capability_for("session_form"), Some("session"));
        assert_eq!(capability_for("raw_store"), Some("store"));
        assert_eq!(capability_for("tcp_open"), Some("tcp_stream"));
        assert_eq!(capability_for("job_poll"), Some("job"));
        assert_eq!(capability_for("wordlist_next"), Some("wordlist"));
        assert_eq!(capability_for("dns_query"), Some("dns"));
        assert_eq!(capability_for("nope"), None);
    }
}
