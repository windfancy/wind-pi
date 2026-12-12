//! Local information, knowledge lookup, raw storage, and component kv.

use std::net::UdpSocket;

use base64::Engine;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::wasm::bindings::wt::windtoolkit::wt::host_types::HostError;
use crate::wasm::state::HostState;

fn required_str(value: &Value, key: &str) -> Result<String, HostError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| HostError::Invalid(format!("missing {key}")))
}

fn sanitize_name(name: &str) -> String {
    let base = name
        .replace('\\', "/")
        .replace(':', "_")
        .split('/')
        .filter(|part| !part.is_empty() && *part != "." && *part != "..")
        .collect::<Vec<_>>()
        .join("/");
    if base.is_empty() {
        "store.bin".to_string()
    } else {
        base
    }
}

fn local_ip(probe: Option<&str>) -> Option<String> {
    let probe = probe?;
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect(probe).ok()?;
    socket.local_addr().ok().map(|addr| addr.ip().to_string())
}

impl HostState {
    pub fn op_sysinfo(&mut self, value: &Value) -> Result<String, HostError> {
        let what = value.get("what").and_then(Value::as_str).unwrap_or("host");
        if what == "net" {
            let ip = local_ip(self.scope.net_probe.as_deref()).unwrap_or_default();
            let interfaces = if ip.is_empty() {
                json!([])
            } else {
                json!([{
                    "name": "primary",
                    "desc": "wind-pi host probe (primary interface only)",
                    "mac": "",
                    "ip": ip,
                    "mask": "",
                    "gateway": "",
                    "dhcp": Value::Null,
                }])
            };
            return Ok(json!({
                "interfaces": interfaces,
                "primary_ip": ip,
                "degraded": true,
                "note": if self.scope.net_probe.is_some() {
                    "only the primary interface is exposed"
                } else {
                    "no --net-probe configured; interface table unavailable"
                },
            })
            .to_string());
        }
        let hostname = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_default();
        let user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_default();
        Ok(json!({
            "hostname": hostname,
            "user": user,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        })
        .to_string())
    }

    pub fn op_kb_search(&mut self, value: &Value) -> Result<String, HostError> {
        let query = required_str(value, "query")?;
        let top = value
            .get("top")
            .and_then(Value::as_u64)
            .unwrap_or(5)
            .clamp(1, 50) as usize;
        let path = self.data_dir.join("kb.json");
        let Ok(text) = std::fs::read_to_string(path) else {
            return Ok(json!({ "hits": [] }).to_string());
        };
        let Ok(entries) = serde_json::from_str::<Vec<Value>>(&text) else {
            return Ok(json!({ "hits": [] }).to_string());
        };
        let needle = query.to_lowercase();
        let mut hits: Vec<(u32, Value)> = entries
            .into_iter()
            .filter_map(|entry| {
                let title = entry.get("title").and_then(Value::as_str).unwrap_or("");
                let body = entry.get("body").and_then(Value::as_str).unwrap_or("");
                let haystack = format!("{title} {body}").to_lowercase();
                let score = haystack.matches(&needle).count() as u32;
                (score > 0).then(|| {
                    (
                        score,
                        json!({ "title": title, "body": body, "score": score }),
                    )
                })
            })
            .collect();
        hits.sort_by_key(|hit| std::cmp::Reverse(hit.0));
        let hits: Vec<Value> = hits.into_iter().take(top).map(|(_, hit)| hit).collect();
        Ok(json!({ "hits": hits }).to_string())
    }

    pub fn op_raw_store(&mut self, value: &Value) -> Result<String, HostError> {
        let name = sanitize_name(&required_str(value, "name")?);
        let content = value.get("content").and_then(Value::as_str).unwrap_or("");
        let mime = value
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let path = self.data_dir.join("raw").join(&name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| HostError::Runtime(format!("create dir failed: {error}")))?;
        }
        std::fs::write(&path, content.as_bytes())
            .map_err(|error| HostError::Runtime(format!("write failed: {error}")))?;
        Ok(json!({
            "path": path.to_string_lossy(),
            "bytes": content.len(),
            "mime": mime,
        })
        .to_string())
    }

    pub fn op_raw_store_bytes(&mut self, value: &Value) -> Result<String, HostError> {
        let name = sanitize_name(&required_str(value, "name")?);
        let content = value
            .get("content_b64")
            .and_then(Value::as_str)
            .ok_or_else(|| HostError::Invalid("missing content_b64".into()))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(content)
            .map_err(|error| HostError::Invalid(format!("bad content_b64: {error}")))?;
        let mime = value
            .get("mime")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let path = self.data_dir.join("raw").join(&name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| HostError::Runtime(format!("create dir failed: {error}")))?;
        }
        std::fs::write(&path, &bytes)
            .map_err(|error| HostError::Runtime(format!("write failed: {error}")))?;
        Ok(json!({
            "path": path.to_string_lossy(),
            "bytes": bytes.len(),
            "mime": mime,
        })
        .to_string())
    }

    pub fn op_raw_stat(&mut self, value: &Value) -> Result<String, HostError> {
        let file = required_str(value, "file")?;
        let path = self.data_dir.join("raw").join(sanitize_name(&file));
        match std::fs::metadata(&path) {
            Ok(metadata) => Ok(json!({
                "exists": true,
                "bytes": metadata.len(),
                "path": path.to_string_lossy(),
                "mtime_ms": metadata.modified().ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|duration| duration.as_millis() as u64)
                    .unwrap_or(0),
            })
            .to_string()),
            Err(_) => Ok(json!({
                "exists": false,
                "bytes": 0,
                "path": path.to_string_lossy(),
            })
            .to_string()),
        }
    }

    fn kv_path(&self, namespace: &str) -> PathBuf {
        let namespace = sanitize_name(namespace).replace('/', "_");
        self.data_dir.join("kv").join(format!("{namespace}.json"))
    }

    fn load_kv(&self, namespace: &str) -> Map<String, Value> {
        let path = self.kv_path(namespace);
        let Ok(text) = std::fs::read_to_string(path) else {
            return Map::new();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn op_kv_get(&mut self, value: &Value) -> Result<String, HostError> {
        let namespace = required_str(value, "ns")?;
        let key = required_str(value, "key")?;
        let map = self.load_kv(&namespace);
        Ok(json!({ "value": map.get(&key).cloned().unwrap_or(Value::Null) }).to_string())
    }

    pub fn op_kv_put(&mut self, value: &Value) -> Result<String, HostError> {
        let namespace = required_str(value, "ns")?;
        let key = required_str(value, "key")?;
        let value = value.get("value").cloned().unwrap_or(Value::Null);
        let mut map = self.load_kv(&namespace);
        map.insert(key, value);
        let path = self.kv_path(&namespace);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| HostError::Runtime(format!("create dir failed: {error}")))?;
        }
        std::fs::write(&path, Value::Object(map).to_string())
            .map_err(|error| HostError::Runtime(format!("write kv failed: {error}")))?;
        Ok("{}".to_string())
    }
}
