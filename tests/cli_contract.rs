//! What a script can rely on: exit codes, one JSON object per line, and no
//! network traffic before the prompt is actually sent.
//!
//! These run the real binary against a local server, so they cover argument
//! parsing, config resolution and the JSON writer together — the parts unit
//! tests cannot reach.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_wind-pi")
}

/// An isolated config directory, so the developer's real one is never touched.
///
/// Under `target/test-tmp` rather than the process temp directory: on Windows
/// the latter can point at an unwritable drive root.
fn home(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-tmp")
        .join(format!("cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn command(home: &PathBuf) -> Command {
    let mut command = Command::new(binary());
    command
        .env("WIND_PI_HOME", home)
        .env_remove("WIND_PI_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("WIND_PI_BASE_URL")
        .env_remove("WIND_PI_MODEL")
        .stdin(Stdio::null());
    command
}

/// Serves one SSE completion and counts every connection it accepts.
///
/// The counter is shared rather than sent once at the end: the listener must
/// stay open for the whole test, so a channel would only deliver after the
/// test has already given up.
fn serve_one_completion() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let used = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&used);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            counter.fetch_add(1, Ordering::SeqCst);
            read_request(&mut stream);
            let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n\
                        data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://127.0.0.1:{port}/v1"), used)
}

/// Reads one request completely.
///
/// Answering before the body has been consumed makes the client see a reset
/// instead of the response, which looks like a network failure in the test.
fn read_request(stream: &mut std::net::TcpStream) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => read,
        };
        buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&buffer);
        if let Some(body) = text.split("\r\n\r\n").nth(1) {
            let length = text
                .to_ascii_lowercase()
                .split("content-length:")
                .nth(1)
                .and_then(|rest| rest.split('\r').next())
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                return;
            }
        }
    }
}

#[test]
fn the_offline_commands_need_no_network_and_no_key() {
    let home = home("offline");

    let version = command(&home).arg("--version").output().unwrap();
    assert!(version.status.success(), "--version must not need a config");
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("wind-pi "));

    // `config keys` renders every setting, which is where a missing key would
    // show up as a placeholder bug.
    let keys = command(&home)
        .args(["config", "keys", "model"])
        .output()
        .unwrap();
    assert!(keys.status.success());
    let text = String::from_utf8_lossy(&keys.stdout);
    assert!(text.contains("api-key"), "{text}");
    assert!(text.contains("api-key-command"), "{text}");

    let path = command(&home).args(["config", "path"]).output().unwrap();
    assert!(path.status.success());
    assert!(
        String::from_utf8_lossy(&path.stdout).contains("config.json"),
        "config path must name the file"
    );
}

#[test]
fn json_mode_emits_one_object_per_line() {
    let home = home("json");
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let (base_url, used) = serve_one_completion();

    let output = command(&home)
        .args([
            "--mode",
            "json",
            "--session-dir",
            sessions.to_str().unwrap(),
            "--provider",
            "openai",
            "--base-url",
            &base_url,
            "--api-key",
            "test-key",
            "-m",
            "test-model",
            "hi",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "exit {:#?}\nstdout:\n{stdout}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let lines: Vec<&str> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert!(!lines.is_empty(), "json mode printed nothing");
    let mut kinds = Vec::new();
    for line in &lines {
        let value: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("not JSON: {line:?} ({error})"));
        let kind = value["type"]
            .as_str()
            .unwrap_or_else(|| panic!("every event needs a type: {line}"))
            .to_string();
        kinds.push(kind);
    }
    assert_eq!(kinds.first().map(String::as_str), Some("session"));
    assert!(kinds.iter().any(|kind| kind == "message_end"), "{kinds:?}");
    assert!(kinds.iter().any(|kind| kind == "agent_end"), "{kinds:?}");

    // Startup must not talk to the endpoint: exactly one connection, the one
    // the prompt needs.
    assert_eq!(used.load(Ordering::SeqCst), 1);
}

#[test]
fn a_missing_key_fails_before_any_request() {
    let home = home("no-key");
    let (base_url, used) = serve_one_completion();

    let output = command(&home)
        .args([
            "--mode",
            "json",
            "--no-session",
            "--provider",
            "openai",
            "--base-url",
            &base_url,
            "-m",
            "test-model",
            "hi",
        ])
        .output()
        .unwrap();

    assert_eq!(output.status.code(), Some(1), "a missing key is a failure");
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing API key"));
    assert!(
        output.stdout.is_empty(),
        "no JSON events before the run starts"
    );
    // Nothing reached the server: the key is checked before any request.
    assert_eq!(used.load(Ordering::SeqCst), 0, "no request without a key");
}

#[test]
fn a_reader_that_walks_away_is_not_a_panic() {
    // `wind-pi --mode json … | head -1` closes the pipe while the run keeps
    // going. `println!` panics on that write and takes the process down with a
    // stack trace and exit 101, which breaks the exit codes the CLI documents.
    let home = home("closed-stdout");
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let (base_url, _used) = serve_one_completion();

    let mut child = command(&home)
        .args([
            "--mode",
            "json",
            "--session-dir",
            sessions.to_str().unwrap(),
            "--provider",
            "openai",
            "--base-url",
            &base_url,
            "--api-key",
            "test-key",
            "-m",
            "test-model",
            "hi",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Closing the read end makes every later write fail with a broken pipe.
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        !stderr.contains("panicked"),
        "a closed pipe must not panic: {stderr}"
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
}
