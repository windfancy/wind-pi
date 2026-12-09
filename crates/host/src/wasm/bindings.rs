//! wasmtime component bindings：typed 能力域 + 最小 WASI shim。
//!
//! `wt` 负责 import 面（宿主能力域），`plugin` 取导出面的实例类型。
//! 两者共用同一份 WIT 契约，所以接口名与类型完全一致。

/// 宿主能力域：编译期强制 HostState 实现每一个 domain trait。
pub mod wt {
    wasmtime::component::bindgen!({
        path: "wit/wt",
        world: "host-domains",
        additional_derives: [serde::Serialize, serde::Deserialize],
    });
}

/// 插件导出面：`bootstrap` + `tool`。导入由上面的 linker 提供。
pub mod plugin {
    wasmtime::component::bindgen!({
        path: "wit/wt",
        world: "sdk",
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
