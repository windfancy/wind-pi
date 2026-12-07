# 开发指南

## 环境

- Rust 1.92+（项目使用 edition 2024；`wasmtime` 44 要求 1.92；本机验证的 toolchain 为 1.99）。
- Windows：Git Bash（bash 工具优先使用；受限环境回退 `cmd /C`）。Linux CI 需要 `pkg-config` 与 `libssl-dev`（native-tls）。
- 不要求 Node/TypeScript。

## 命令

```bash
cargo build            # 调试构建
cargo build --release  # 发布二进制：target/release/wind-pi
cargo test             # 全部测试
cargo clippy --all-targets
# 模型目录手写在 src/providers.rs：新增厂商或模型直接改这张表，没有生成脚本
scripts/dist.sh                          # 打开发布包到 dist/ + SHA256SUMS
```

提交前跑 `cargo test` 与 `cargo clippy --all-targets`（CI 也执行这两项）。
模型目录是 `src/providers.rs` 里的一张静态表，新增厂商或模型直接改这张表即可，没有生成器。

## 测试分层

| 类型 | 位置 | 覆盖 |
| --- | --- | --- |
| 单元测试 | 各模块 `#[cfg(test)]` | 解析、工具行为、SSE/事件解码、会话格式、Markdown/主题、TUI 键盘/渲染、provider 请求体 |
| WASM compute | `tests/wasm_compute.rs` | 装载 compute 组件、工具名映射、`hash.identify` / `wordlist.mutate` 调用 |
| WASM 网络 | `tests/wasm_network.rs` | host.call、会话/Cookie、Scope、风险 gate；`--ignored` 跑完整 windtoolkit dist |
| WASM Scope | `tests/wasm_scope.rs` | 组件级拒绝：越界目标不发出请求且结果里看得见拒绝，回环目标失败在 socket 而不是 scope |
| agent loop | `src/agent/run.rs` 测试 | `ScriptedProvider` 回放事件：文本、工具调用、错误、长度截断、中止、裁剪 |
| HTTP 集成 | `tests/provider_http.rs` | 本地 TCP 服务器返回 SSE/事件流：UTF-8 跨 chunk、HTTP 错误、流中断、Anthropic 流 |
| 重试策略 | `tests/provider_retry.rs` | 本地服务器按脚本返回 429/503/静默：重试次数、`Retry-After`、4xx 不重试、最后一次错误原样上报 |
| 凭据刷新 | `tests/provider_auth_refresh.rs` | 本地服务器先 401 后 200：Key 来自命令时重跑一次并带新 Key重发，未配置命令时首次失败即报错 |
| CLI 契约 | `tests/cli_contract.rs` | 跑真实二进制：`--version`/`config keys` 离线可用、缺 key 时不发请求、`--mode json` 每行一个对象 |
| 分享集成 | `tests/share_http.rs` | 本地服务器模拟 GitHub Gist API |
| TUI 渲染 | `src/tui/mod.rs` 测试 | `TestBackend` 渲染标题/转写/设置面板/滚动/选择器 |
| MCP | `tests/mcp_stdio.rs` | 用 Node 脚本服务器走 initialize/tools/list/tools/call |
| 资源与信任 | `src/resources.rs`、`src/trust.rs` 测试 | skills/templates 扫描与覆盖、trust 读写 |
| keybindings | `src/keybindings.rs` 测试 | 键解析、默认表、文件覆盖与告警 |

测试不访问真实 provider 或网络。

运行单个测试：

```bash
cargo test --lib tools::edit
cargo test --test provider_http
cargo test --lib tui::app -- --nocapture
```

## 本地调试

```bash
# 隔离配置与会话：cargo 构建目录已自动跳过，显式指定可确保调试不碰 ~/.wind-pi
WIND_PI_HOME=D:/github/wind-pi/target/dev-home cargo run -- --help

# 观察 JSON 事件（需要可用的 key/端点）
WIND_PI_API_KEY=... cargo run -- --mode json --no-session "hi"

# 只测试 shell 工具，不需要模型
cargo run -- '!echo hello'

# 指定 shell（默认 Git Bash / cmd）
WIND_PI_SHELL="C:/Program Files/Git/usr/bin/bash.exe" cargo run -- '!pwd'
```

- TUI 需要真实终端；在非 TTY 下会报错而不是挂起。
- `--no-session` 避免创建会话文件。
- 本地 HTTP 测试的服务器实现可以直接复用 `tests/provider_http.rs` 的 `serve_chunked`/`serve_status` 模式。

## 代码地图

见 [architecture.md](architecture.md#模块表)。改动时的对应关系：

| 改动 | 位置 |
| --- | --- |
| 新增工具 | `src/tools/<name>.rs` + `ToolRegistry::coding_agent` + `src/prompt.rs` 的片段 + 测试 |
| 新增 provider | `src/ai/<name>.rs` + `AnyProvider` + 选择规则 + `docs/providers.md` |
| 新增会话字段 | `src/session/mod.rs` 的 `EntryData` + serde 兼容 + 测试 + `docs/sessions.md` |
| 新增会话后端 | 实现 `src/session/store.rs` 的 `SessionStore` + `SessionManager::create_with`/`open_with` + 后端等价测试 + `docs/sessions.md` |
| 新增 TUI 命令 | `App::submit` + `Action`/`mod.rs` 处理 + `COMMANDS`/HELP + 测试 + `docs/tui.md` |
| 新增 CLI 参数 | `src/config.rs` 解析 + `Overrides`/`Config` + HELP + `docs/cli.md` |
| 事件协议变化 | `src/agent/events.rs` + `event_json`（JSON 模式）+ `docs/sessions.md` |

## 风格

- 模块按概念拆分，文件头一行说明用途；导出项有一行文档注释。
- 错误用 `anyhow` 传播；协议/工具边界返回结构化错误（tool result / provider error 事件），不 panic。
- 不在热路径做无谓的分配/克隆；事件/请求尽量借用。
- 依赖精确固定版本（`=x.y.z`），不引入未知的间接依赖版本。
- 无 `unsafe`；Windows 控制台代码页与 Job Object 的 Win32 调用是唯一例外，均有 SAFETY 注释。
- 行为变化同步更新 `docs/` 对应文档。

## CI

`.github/workflows/ci.yml`：

- 矩阵：`ubuntu-latest`、`windows-latest`。
- `cargo clippy --all-targets -- -D warnings`。
- `cargo test`。
- Linux 安装 `pkg-config`/`libssl-dev`。
- `weight` job：release 产物 ≤ 30 MiB、顶层依赖 ≤ 30 条（预算，不是今天的实测值；要涨就在 PR 里改这个数字并说明理由）。

## 发布

- 单二进制，无运行时资源文件。
- 依赖 `Cargo.lock` 固定；发布前 `cargo build --release` 并跑测试。
- 版本号在 `Cargo.toml`；README/docs 的测试数量在测试变动后更新。

## 已知环境问题

- 部分受限 Windows 环境无法启动 MSYS/Git Bash（`NtCreateDirectoryObject` 被拒绝）；bash 工具会探测并回退 `cmd /C`。
- Git Bash 中 `WIND_PI_HOME=/tmp/...` 会被 Rust 解析为当前盘的 `\tmp`；请使用 Windows 绝对路径。
- 终端代码页为 936 时 TUI 会启用 UTF-8（65001），退出时恢复。
