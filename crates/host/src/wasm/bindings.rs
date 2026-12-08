//! wasmtime component bindings for the `windtoolkit:wt` contract and the
//! minimal WASI surface the guest std requires.

/// `windtoolkit:wt` plugin world: exports `core`, imports `host`.
pub mod wt {
    wasmtime::component::bindgen!({
        path: "wit/wt",
        world: "plugin",
    });
}

/// Minimal WASI world. Only clocks/poll/random are real; cli and streams are
/// resource stubs, so the host needs neither `wasmtime-wasi` nor a C compiler
/// on Windows.
pub mod wasi_bindings {
    wasmtime::component::bindgen!({
        path: "wit/wasi",
        world: "wasi-min",
        imports: { default: trappable },
        with: {
            "wasi:io/poll.pollable": crate::wasm::state::Pollable,
            "wasi:io/error.error": crate::wasm::state::WasiError,
            "wasi:io/streams.input-stream": crate::wasm::state::InputStream,
            "wasi:io/streams.output-stream": crate::wasm::state::OutputStream,
            "wasi:cli/terminal-input.terminal-input": crate::wasm::state::TerminalInput,
            "wasi:cli/terminal-output.terminal-output": crate::wasm::state::TerminalOutput,
        },
    });
}
