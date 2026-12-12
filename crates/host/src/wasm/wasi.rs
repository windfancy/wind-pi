//! 最小 WASI 宿主实现：只覆盖组件实际会调用的时钟、轮询与随机种子。
//!
//! cli 与 streams/terminal 是资源桩：装载可用，真正调用返回错误。
//! 这些接口在 compute 组件里不会被调用：日志走 `host.log`。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wasmtime::component::Resource;

use crate::wasm::bindings::wasi_bindings::wasi::{cli, clocks, io, random};
use crate::wasm::state::{
    HostState, InputStream, OutputStream, Pollable, TerminalInput, TerminalOutput, WasiError,
};

fn table_err(e: wasmtime::component::ResourceTableError) -> wasmtime::Error {
    wasmtime::Error::msg(e.to_string())
}

impl clocks::monotonic_clock::Host for HostState {
    fn now(&mut self) -> Result<u64, wasmtime::Error> {
        Ok(self.monotonic_start.elapsed().as_nanos() as u64)
    }

    fn resolution(&mut self) -> Result<u64, wasmtime::Error> {
        Ok(1)
    }

    fn subscribe_instant(&mut self, when: u64) -> Result<Resource<Pollable>, wasmtime::Error> {
        let deadline = self.monotonic_start + Duration::from_nanos(when);
        self.table.push(Pollable { deadline }).map_err(table_err)
    }

    fn subscribe_duration(&mut self, when: u64) -> Result<Resource<Pollable>, wasmtime::Error> {
        let deadline = std::time::Instant::now() + Duration::from_nanos(when);
        self.table.push(Pollable { deadline }).map_err(table_err)
    }
}

impl clocks::wall_clock::Host for HostState {
    fn now(&mut self) -> Result<clocks::wall_clock::Datetime, wasmtime::Error> {
        let d = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Ok(clocks::wall_clock::Datetime {
            seconds: d.as_secs(),
            nanoseconds: d.subsec_nanos(),
        })
    }

    fn resolution(&mut self) -> Result<clocks::wall_clock::Datetime, wasmtime::Error> {
        Ok(clocks::wall_clock::Datetime {
            seconds: 0,
            nanoseconds: 1,
        })
    }
}

impl io::poll::HostPollable for HostState {
    fn ready(&mut self, self_: Resource<Pollable>) -> Result<bool, wasmtime::Error> {
        Ok(self.table.get(&self_).map_err(table_err)?.ready())
    }

    fn block(&mut self, self_: Resource<Pollable>) -> Result<(), wasmtime::Error> {
        let remaining = self.table.get(&self_).map_err(table_err)?.remaining();
        if !remaining.is_zero() {
            std::thread::sleep(remaining);
        }
        Ok(())
    }

    fn drop(&mut self, rep: Resource<Pollable>) -> Result<(), wasmtime::Error> {
        self.table.delete(rep).map_err(table_err)?;
        Ok(())
    }
}

impl io::poll::Host for HostState {
    fn poll(&mut self, in_: Vec<Resource<Pollable>>) -> Result<Vec<u32>, wasmtime::Error> {
        // WIT 规定空列表 trap；这里保守返回空表，组件不会依赖它做正常路径。
        if in_.is_empty() {
            return Ok(Vec::new());
        }
        loop {
            let mut ready = Vec::new();
            let mut wait = Duration::MAX;
            for (i, r) in in_.iter().enumerate() {
                let p = self.table.get(r).map_err(table_err)?;
                if p.ready() {
                    ready.push(i as u32);
                } else {
                    wait = wait.min(p.remaining());
                }
            }
            if !ready.is_empty() {
                return Ok(ready);
            }
            if wait != Duration::MAX && !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
    }
}

impl random::random::Host for HostState {
    fn get_random_bytes(&mut self, len: u64) -> Result<Vec<u8>, wasmtime::Error> {
        let n =
            usize::try_from(len).map_err(|_| wasmtime::Error::msg("random length too large"))?;
        let mut buf = vec![0u8; n];
        getrandom::getrandom(&mut buf)
            .map_err(|e| wasmtime::Error::msg(format!("getrandom: {e}")))?;
        Ok(buf)
    }

    fn get_random_u64(&mut self) -> Result<u64, wasmtime::Error> {
        let mut buf = [0u8; 8];
        getrandom::getrandom(&mut buf)
            .map_err(|e| wasmtime::Error::msg(format!("getrandom: {e}")))?;
        Ok(u64::from_le_bytes(buf))
    }
}

impl random::insecure_seed::Host for HostState {
    fn insecure_seed(&mut self) -> Result<(u64, u64), wasmtime::Error> {
        // 只用于 HashMap 的 DoS 防护，不要求密码学安全。
        let d = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let a = d.as_nanos() as u64 ^ (std::process::id() as u64).rotate_left(32);
        let b = d.as_secs().rotate_left(17) ^ (d.subsec_nanos() as u64);
        Ok((a, b))
    }
}

// ---------------------------------------------------------------------------
// cli：环境/退出/stdio/terminal
// ---------------------------------------------------------------------------

impl cli::environment::Host for HostState {
    fn get_environment(&mut self) -> Result<Vec<(String, String)>, wasmtime::Error> {
        Ok(Vec::new())
    }

    fn get_arguments(&mut self) -> Result<Vec<String>, wasmtime::Error> {
        Ok(Vec::new())
    }

    fn initial_cwd(&mut self) -> Result<Option<String>, wasmtime::Error> {
        Ok(None)
    }
}

impl cli::exit::Host for HostState {
    fn exit(&mut self, _status: Result<(), ()>) -> Result<(), wasmtime::Error> {
        Err(wasmtime::Error::msg("组件调用了 wasi:cli/exit"))
    }

    fn exit_with_code(&mut self, code: u8) -> Result<(), wasmtime::Error> {
        Err(wasmtime::Error::msg(format!(
            "组件调用了 wasi:cli/exit-with-code({code})"
        )))
    }
}

impl cli::stdin::Host for HostState {
    fn get_stdin(&mut self) -> Result<Resource<InputStream>, wasmtime::Error> {
        self.table.push(InputStream).map_err(table_err)
    }
}

impl cli::stdout::Host for HostState {
    fn get_stdout(&mut self) -> Result<Resource<OutputStream>, wasmtime::Error> {
        self.table.push(OutputStream).map_err(table_err)
    }
}

impl cli::stderr::Host for HostState {
    fn get_stderr(&mut self) -> Result<Resource<OutputStream>, wasmtime::Error> {
        self.table.push(OutputStream).map_err(table_err)
    }
}

impl cli::terminal_input::Host for HostState {}
impl cli::terminal_input::HostTerminalInput for HostState {
    fn drop(&mut self, rep: Resource<TerminalInput>) -> Result<(), wasmtime::Error> {
        self.table.delete(rep).map_err(table_err)?;
        Ok(())
    }
}

impl cli::terminal_output::Host for HostState {}
impl cli::terminal_output::HostTerminalOutput for HostState {
    fn drop(&mut self, rep: Resource<TerminalOutput>) -> Result<(), wasmtime::Error> {
        self.table.delete(rep).map_err(table_err)?;
        Ok(())
    }
}

impl cli::terminal_stdin::Host for HostState {
    fn get_terminal_stdin(&mut self) -> Result<Option<Resource<TerminalInput>>, wasmtime::Error> {
        Ok(None)
    }
}

impl cli::terminal_stdout::Host for HostState {
    fn get_terminal_stdout(&mut self) -> Result<Option<Resource<TerminalOutput>>, wasmtime::Error> {
        Ok(None)
    }
}

impl cli::terminal_stderr::Host for HostState {
    fn get_terminal_stderr(&mut self) -> Result<Option<Resource<TerminalOutput>>, wasmtime::Error> {
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// io/error 与 io/streams：资源桩。组件不使用 stdio，调用即返回错误。
// ---------------------------------------------------------------------------

impl io::error::Host for HostState {}
impl io::error::HostError for HostState {
    fn to_debug_string(&mut self, _self_: Resource<WasiError>) -> Result<String, wasmtime::Error> {
        Ok("wasi error".to_string())
    }

    fn drop(&mut self, rep: Resource<WasiError>) -> Result<(), wasmtime::Error> {
        self.table.delete(rep).map_err(table_err)?;
        Ok(())
    }
}

fn no_stream() -> wasmtime::Error {
    wasmtime::Error::msg("组件使用了未启用的 wasi:io/streams")
}

impl io::streams::Host for HostState {}

impl io::streams::HostInputStream for HostState {
    fn read(
        &mut self,
        _self_: Resource<InputStream>,
        _len: u64,
    ) -> Result<Result<Vec<u8>, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn blocking_read(
        &mut self,
        _self_: Resource<InputStream>,
        _len: u64,
    ) -> Result<Result<Vec<u8>, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn skip(
        &mut self,
        _self_: Resource<InputStream>,
        _len: u64,
    ) -> Result<Result<u64, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn blocking_skip(
        &mut self,
        _self_: Resource<InputStream>,
        _len: u64,
    ) -> Result<Result<u64, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn subscribe(
        &mut self,
        _self_: Resource<InputStream>,
    ) -> Result<Resource<Pollable>, wasmtime::Error> {
        self.table
            .push(Pollable {
                deadline: std::time::Instant::now(),
            })
            .map_err(table_err)
    }

    fn drop(&mut self, rep: Resource<InputStream>) -> Result<(), wasmtime::Error> {
        self.table.delete(rep).map_err(table_err)?;
        Ok(())
    }
}

impl io::streams::HostOutputStream for HostState {
    fn check_write(
        &mut self,
        _self_: Resource<OutputStream>,
    ) -> Result<Result<u64, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn write(
        &mut self,
        _self_: Resource<OutputStream>,
        _contents: Vec<u8>,
    ) -> Result<Result<(), io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn blocking_write_and_flush(
        &mut self,
        _self_: Resource<OutputStream>,
        _contents: Vec<u8>,
    ) -> Result<Result<(), io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn flush(
        &mut self,
        _self_: Resource<OutputStream>,
    ) -> Result<Result<(), io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn blocking_flush(
        &mut self,
        _self_: Resource<OutputStream>,
    ) -> Result<Result<(), io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn subscribe(
        &mut self,
        _self_: Resource<OutputStream>,
    ) -> Result<Resource<Pollable>, wasmtime::Error> {
        self.table
            .push(Pollable {
                deadline: std::time::Instant::now(),
            })
            .map_err(table_err)
    }

    fn write_zeroes(
        &mut self,
        _self_: Resource<OutputStream>,
        _len: u64,
    ) -> Result<Result<(), io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn blocking_write_zeroes_and_flush(
        &mut self,
        _self_: Resource<OutputStream>,
        _len: u64,
    ) -> Result<Result<(), io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn splice(
        &mut self,
        _self_: Resource<OutputStream>,
        _src: Resource<InputStream>,
        _len: u64,
    ) -> Result<Result<u64, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn blocking_splice(
        &mut self,
        _self_: Resource<OutputStream>,
        _src: Resource<InputStream>,
        _len: u64,
    ) -> Result<Result<u64, io::streams::StreamError>, wasmtime::Error> {
        Err(no_stream())
    }

    fn drop(&mut self, rep: Resource<OutputStream>) -> Result<(), wasmtime::Error> {
        self.table.delete(rep).map_err(table_err)?;
        Ok(())
    }
}
