//! The bash tool: run a shell command with bounded capture and a process tree
//! that dies with the tool call.

use std::env;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Mutex;

use crate::tools::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, format_size, truncate_tail,
};
use crate::tools::{Tool, ToolContext, ToolFuture, ToolOutput, parse_arguments};
use crate::types::ToolSpec;

/// Larger timeouts overflow `Duration` and are almost certainly a mistake.
const MAX_TIMEOUT_SECONDS: f64 = 86_400.0;
/// Raw output kept per stream before the oldest lines are dropped.
const MAX_CAPTURE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Deserialize)]
struct BashArguments {
    command: String,
    timeout: Option<f64>,
}

/// A shell program and the argument that introduces a command string.
#[derive(Debug, Clone)]
pub(crate) struct Shell {
    program: String,
    args: Vec<String>,
}

pub struct BashTool {
    shell: Shell,
}

impl Default for BashTool {
    fn default() -> Self {
        Self {
            shell: detect_shell(),
        }
    }
}

impl Tool for BashTool {
    fn name(&self) -> &str {
        "bash"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash".to_string(),
            brief: None,
            description: format!(
                "Execute a shell command in the current working directory. Returns stdout and stderr. \
                 Output is truncated to the last {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). \
                 Optionally provide a timeout in seconds.",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell command to execute" },
                    "timeout": { "type": "number", "description": "Timeout in seconds (optional, no default timeout)" }
                },
                "required": ["command"],
            }),
        }
    }

    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext) -> ToolFuture<'a> {
        Box::pin(async move {
            let args: BashArguments = parse_arguments(arguments, "bash")?;
            run_shell(&self.shell, &args.command, args.timeout, context).await
        })
    }
}

#[cfg(test)]
async fn run_bash(
    shell: &Shell,
    args: &BashArguments,
    context: &ToolContext,
) -> Result<ToolOutput> {
    run_shell(shell, &args.command, args.timeout, context).await
}

/// Runs one shell command; shared by the bash and powershell tools.
pub(crate) async fn run_shell(
    shell: &Shell,
    command_text: &str,
    timeout: Option<f64>,
    context: &ToolContext,
) -> Result<ToolOutput> {
    if command_text.trim().is_empty() {
        bail!("command must not be empty");
    }
    if let Some(timeout) = timeout
        && !(timeout > 0.0 && timeout <= MAX_TIMEOUT_SECONDS)
    {
        bail!("timeout must be between 0 and {MAX_TIMEOUT_SECONDS} seconds");
    }

    let mut command = Command::new(&shell.program);
    command
        .args(&shell.args)
        .arg(command_text)
        .current_dir(&context.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);

    let mut child = command.spawn().context("failed to start the shell")?;
    let guard = ProcessGuard::attach(&child)?;
    let stdout = child.stdout.take().context("the shell has no stdout")?;
    let stderr = child.stderr.take().context("the shell has no stderr")?;
    let stdout_buffer = Arc::new(Mutex::new(TailBuffer::new(MAX_CAPTURE_BYTES)));
    let stderr_buffer = Arc::new(Mutex::new(TailBuffer::new(MAX_CAPTURE_BYTES)));
    let read_stdout = read_stream(stdout, stdout_buffer.clone());
    let read_stderr = read_stream(stderr, stderr_buffer.clone());

    let execution = async {
        let (stdout_result, stderr_result, status) =
            tokio::join!(read_stdout, read_stderr, child.wait());
        stdout_result.context("failed to read the command output")?;
        stderr_result.context("failed to read the command output")?;
        status.context("failed to wait for the shell")
    };

    let status = match timeout {
        Some(seconds) => {
            match tokio::time::timeout(Duration::from_secs_f64(seconds), execution).await {
                Ok(status) => status?,
                Err(_) => {
                    guard.kill();
                    let output = collect(&stdout_buffer, &stderr_buffer).await;
                    let (content, truncated) = format_output(&output);
                    let message = append_status(
                        &content,
                        &format!(
                            "Command timed out after {} seconds",
                            format_seconds(seconds)
                        ),
                    );
                    return Ok(ToolOutput::error(message).with_details(json!({
                        "timed_out": true,
                        "truncated": truncated,
                    })));
                }
            }
        }
        None => execution.await?,
    };

    let output = collect(&stdout_buffer, &stderr_buffer).await;
    let (content, truncated) = format_output(&output);
    let exit_code = status.code();
    if !status.success() {
        let status_text = match exit_code {
            Some(code) => format!("Command exited with code {code}"),
            None => "Command terminated by a signal".to_string(),
        };
        return Ok(
            ToolOutput::error(append_status(&content, &status_text)).with_details(json!({
                "exit_code": exit_code,
                "truncated": truncated,
            })),
        );
    }
    Ok(ToolOutput::ok(content).with_details(json!({
        "exit_code": exit_code,
        "truncated": truncated,
    })))
}

/// Keeps the tail of each stream so huge builds do not exhaust memory.
struct TailBuffer {
    data: Vec<u8>,
    max: usize,
}

impl TailBuffer {
    fn new(max: usize) -> Self {
        Self {
            data: Vec::new(),
            max,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.data.extend_from_slice(chunk);
        if self.data.len() <= self.max * 2 {
            return;
        }
        let mut start = self.data.len() - self.max;
        while start < self.data.len() && self.data[start] != b'\n' {
            start += 1;
        }
        if start < self.data.len() {
            start += 1;
        }
        while start < self.data.len() && (self.data[start] & 0xC0) == 0x80 {
            start += 1;
        }
        self.data.drain(..start);
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.data).into_owned()
    }
}

async fn read_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    buffer: Arc<Mutex<TailBuffer>>,
) -> std::io::Result<()> {
    let mut chunk = [0u8; 8192];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.lock().await.push(&chunk[..read]);
    }
    Ok(())
}

async fn collect(
    stdout_buffer: &Arc<Mutex<TailBuffer>>,
    stderr_buffer: &Arc<Mutex<TailBuffer>>,
) -> String {
    let mut text = stdout_buffer.lock().await.text();
    text.push_str(&stderr_buffer.lock().await.text());
    text.trim_end().to_string()
}

fn format_output(output: &str) -> (String, bool) {
    let truncation = truncate_tail(output, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    if !truncation.truncated {
        return (truncation.content, false);
    }
    let size_note = match truncation.truncated_by {
        Some(TruncatedBy::Bytes) => format!(" ({} limit)", format_size(DEFAULT_MAX_BYTES)),
        _ => String::new(),
    };
    let notice = format!(
        "[Showing last {} of {} lines{size_note}.]",
        truncation.output_lines, truncation.total_lines
    );
    (append_status(&truncation.content, &notice), true)
}

fn append_status(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_string()
    } else {
        format!("{text}\n\n{status}")
    }
}

fn format_seconds(seconds: f64) -> String {
    if (seconds.fract()).abs() < f64::EPSILON {
        format!("{seconds:.0}")
    } else {
        format!("{seconds}")
    }
}

/// Kills the whole process tree when the tool call ends, including when the
/// future is dropped by a cancellation.
#[cfg(windows)]
struct ProcessGuard {
    job: windows_sys::Win32::Foundation::HANDLE,
}

/// A job handle is process-local and safe to move between threads.
#[cfg(windows)]
unsafe impl Send for ProcessGuard {}

#[cfg(windows)]
impl ProcessGuard {
    fn attach(child: &tokio::process::Child) -> Result<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: the job object calls take plain handles and a pointer to an
        // initialized structure; the handle is owned by this guard.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                bail!("failed to create a process job");
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let configured = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if configured == 0 {
                CloseHandle(job);
                bail!("failed to configure the process job");
            }
            let Some(handle) = child.raw_handle() else {
                CloseHandle(job);
                bail!("the shell process has no handle");
            };
            if AssignProcessToJobObject(job, handle as _) == 0 {
                CloseHandle(job);
                bail!("failed to attach the shell to its process job");
            }
            Ok(Self { job })
        }
    }

    fn kill(&self) {
        // SAFETY: the handle is valid until this guard is dropped.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.job, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        // SAFETY: closing the job terminates every process still in it because
        // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE is set.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
    }
}

#[cfg(unix)]
struct ProcessGuard {
    pgid: i32,
}

#[cfg(unix)]
impl ProcessGuard {
    fn attach(child: &tokio::process::Child) -> Result<Self> {
        let pid = child.id().context("the shell process has no pid")?;
        Ok(Self { pgid: pid as i32 })
    }

    fn kill(&self) {
        // SAFETY: sending a signal to our own process group is safe; a negative
        // pid targets the group created with `process_group(0)`.
        unsafe {
            libc::kill(-self.pgid, libc::SIGKILL);
        }
    }
}

#[cfg(unix)]
impl Drop for ProcessGuard {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(not(any(unix, windows)))]
struct ProcessGuard;

#[cfg(not(any(unix, windows)))]
impl ProcessGuard {
    fn attach(_child: &tokio::process::Child) -> Result<Self> {
        Ok(Self)
    }

    fn kill(&self) {}
}

/// The shell chosen for this process: `WIND_PI_SHELL` if set, else bash when
/// available on Windows, else `cmd /C` there, else `$SHELL` or `sh` elsewhere.
fn detect_shell() -> Shell {
    static SHELL: OnceLock<Shell> = OnceLock::new();
    SHELL
        .get_or_init(|| {
            if let Some(program) = env::var("WIND_PI_SHELL")
                .ok()
                .filter(|value| !value.trim().is_empty())
            {
                return shell_for(&program);
            }
            #[cfg(windows)]
            {
                if let Some(bash) = find_bash().filter(|bash| bash_usable(bash)) {
                    return shell_for(&bash);
                }
                shell_for("cmd")
            }
            #[cfg(not(windows))]
            {
                shell_for(&env::var("SHELL").unwrap_or_else(|_| "sh".to_string()))
            }
        })
        .clone()
}

impl Shell {
    /// The Windows PowerShell command interpreter.
    #[cfg(windows)]
    pub(crate) fn powershell() -> Self {
        Self {
            program: "powershell".to_string(),
            args: vec![
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
            ],
        }
    }

    /// Whether this shell takes `cmd /C`-style command strings.
    fn is_cmd(&self) -> bool {
        let name = Path::new(&self.program)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&self.program);
        name.eq_ignore_ascii_case("cmd") || name.eq_ignore_ascii_case("cmd.exe")
    }
}

fn shell_for(program: &str) -> Shell {
    let shell = Shell {
        program: program.to_string(),
        args: Vec::new(),
    };
    let args = if shell.is_cmd() {
        vec!["/C".to_string()]
    } else {
        vec!["-c".to_string()]
    };
    Shell {
        program: program.to_string(),
        args,
    }
}

/// A bash that cannot start (for example a sandbox that denies MSYS its shared
/// memory object) is not usable; the tool then falls back to `cmd`.
#[cfg(windows)]
fn bash_usable(program: &str) -> bool {
    std::process::Command::new(program)
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Finds a bash on PATH, skipping the WSL launcher in System32.
///
/// `CreateProcess` resolves `bash` to `System32\bash.exe` before PATH, which
/// starts WSL instead of Git Bash; a bare `bash` would then run commands in
/// Linux with Windows paths. An absolute path keeps the tool on Git Bash.
#[cfg(windows)]
fn find_bash() -> Option<String> {
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        if dir
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("system32")
        {
            continue;
        }
        let candidate = dir.join("bash.exe");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// Longest a credential command may run before it is killed.
///
/// It runs once per process, so a hung helper would otherwise look like the
/// agent refusing to start.
const CREDENTIAL_TIMEOUT_SECS: f64 = 5.0;

/// Runs one command string through the detected shell and returns its first
/// non-empty output line.
///
/// A non-zero exit turns into an error carrying the command's own output, so a
/// wrongly quoted command explains itself instead of failing silently.
pub async fn capture_command(command: &str, cwd: &std::path::Path) -> Result<String> {
    let shell = detect_shell();
    let context = ToolContext::new(cwd.to_path_buf());
    let output = run_shell(&shell, command, Some(CREDENTIAL_TIMEOUT_SECS), &context).await?;
    if output.is_error {
        bail!("{}", output.text.trim());
    }
    let line = output
        .text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .to_string();
    if line.is_empty() {
        bail!("the command printed nothing");
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn run(command: &str) -> ToolOutput {
        let context = ToolContext::new(crate::test_support::temp_dir("bash"));
        let args = BashArguments {
            command: command.to_string(),
            timeout: Some(30.0),
        };
        run_bash(&detect_shell(), &args, &context).await.unwrap()
    }

    #[tokio::test]
    async fn captures_stdout() {
        let output = run("echo hello").await;
        assert!(!output.is_error);
        assert_eq!(output.text, "hello");
    }

    #[tokio::test]
    async fn reports_a_non_zero_exit_code() {
        let output = run("exit 3").await;
        assert!(output.is_error);
        assert!(output.text.contains("Command exited with code 3"));
    }

    #[tokio::test]
    async fn runs_in_the_context_directory() {
        let dir = crate::test_support::temp_dir("bash-cwd");
        let context = ToolContext::new(dir.clone());
        let shell = detect_shell();
        let args = BashArguments {
            command: if shell.is_cmd() { "cd" } else { "pwd" }.to_string(),
            timeout: Some(30.0),
        };
        let output = run_bash(&shell, &args, &context).await.unwrap();
        assert!(!output.is_error, "cwd command failed: {}", output.text);
        assert!(
            output
                .text
                .contains(dir.file_name().unwrap().to_str().unwrap())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn rejects_an_overflowing_timeout() {
        let context = ToolContext::new(crate::test_support::temp_dir("bash-timeout"));
        let args = BashArguments {
            command: "echo hi".to_string(),
            timeout: Some(1e300),
        };
        let error = run_bash(&detect_shell(), &args, &context)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("timeout must be between"));
    }

    #[tokio::test]
    async fn keeps_partial_output_when_the_command_times_out() {
        let shell = detect_shell();
        let command = if shell.is_cmd() {
            "echo before & ping -n 6 127.0.0.1 >nul"
        } else {
            "echo before; sleep 5"
        };
        let context = ToolContext::new(crate::test_support::temp_dir("bash-partial"));
        let args = BashArguments {
            command: command.to_string(),
            timeout: Some(0.5),
        };
        let started = std::time::Instant::now();
        let output = run_bash(&shell, &args, &context).await.unwrap();
        assert!(output.is_error);
        assert!(output.text.contains("before"), "output: {}", output.text);
        assert!(output.text.contains("timed out"), "output: {}", output.text);
        assert!(started.elapsed().as_secs() < 5);
    }
}
