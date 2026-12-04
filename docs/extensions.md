# WASM 扩展（组件工具）

> 状态：**Phase 2 已实现**。wind-pi 可以加载 windtoolkit 的完整组件集，通过 `host.call` 提供 HTTP/TCP/会话/存储能力。
>
> Phase 2 的 Scope、审计、风险 gate、TUI 交互式审批已接入。

## 已实现的能力

- 组件格式：`wasm32-wasip2` 的 **WASM 组件**。
- 契约：`wit/wt/`（`windtoolkit:wt@1.0.0`）。
- 运行时：`wasmtime` 44，只启用 `runtime` + `cranelift` + `component-model`，**不启用 async / wasmtime-wasi**。
- WASI：`wit/wasi/` 的最小 shim，只实现 clock / poll / random；cli 与 streams 是资源桩。
- 组件目录：启动目录的 `Component/` 和 `components/`，再回退到 `<配置目录>/components`；可用 `--components <dir>` 或 `WIND_PI_COMPONENTS` 覆盖。
- 加载全部 10 个组件 / 41 个工具，但受 Scope 与风险 gate 约束。
- release 构建装载 10 个组件约 5 秒；debug 构建明显更慢，日常使用建议 release。

## 工具名映射

provider 的函数名不接受点号，组件 id 会映射成安全名：

```text
hash.identify          -> hash_identify
scan.web-banner        -> scan_web_banner
payload.reverse-shell  -> payload_reverse_shell
```

规则：只保留 `a-z A-Z 0-9 _`，其余字符替换为 `_`；开头不是字母时加 `w`；最长 64 字符。
`--tools` / `--exclude-tools` 同时接受原始 id 和安全名。

## host.call

组件通过 `windtoolkit:wt/host` 调用宿主：

| method | 能力 | 当前实现 |
|---|---|---|
| `http` / `http_batch` | `http` | reqwest blocking，重定向/超时/截断 |
| `session_*` | `session` | 命名 Cookie 罐，手动跟随 302 |
| `tcp` / `tcp_batch` | `tcp` | 单次连接 + payload + banner |
| `udp` | `udp` | 单包探测 |
| `dns` | `dns` | 系统解析 |
| `sysinfo` | `sysinfo` | 主机名/用户/主 IP |
| `kb_search` | `kb` | `<component-data>/kb.json` |
| `raw_store` / `raw_stat` | `store` | `<component-data>/raw`，路径规范化 |
| `kv_get` / `kv_put` | `kv` | `<component-data>/kv` |
| `audit` | `audit` | `<component-data>/audit.jsonl` |
| `tls_cert` | `tls` | 用 native-tls 握手，x509-parser 解析证书字段 |

每次 `host.call` 都写审计；`Scope` 在 HTTP/TCP/UDP 入口校验。能力检查以当前工具的 `capabilities` 为准，组件 manifest 的并集只用于装载展示。

## Scope

默认只放行回环地址：

```powershell
wind-pi --components <dir> --allow-host example.com "..."
wind-pi --components <dir> --allow-host "*.example.com" "..."
wind-pi --components <dir> --allow-private "..."
wind-pi --components <dir> --allow-any "..."   # 仅测试
```

`10.0.0.1`、`192.168.x.x`、公网域名默认返回 `permission denied`。

## 风险 gate 与 TUI 审批

`--allow-risk <none|low|medium|high|critical>` 默认 `medium`：

- `none` / `low` / `medium` 默认可用；
- `high` / `critical` 需要显式提高，例如：
  ```powershell
  wind-pi --allow-risk high "..."
  ```

`scan.sqlmap*`、`pwd.*` 属于 high，默认会被拒绝。

## 目录布局

```text
<startup_dir>/Component/*.wasm   # 启动目录，优先
<startup_dir>/components/*.wasm  # 兼容小写目录

<config_dir>/
  components/                    # 全局组件目录，回退
  components-data/
    wt.web/
      audit.jsonl
      raw/
      kv/
```

搜索顺序：`--components` / `WIND_PI_COMPONENTS` 显式指定时只用该目录；否则依次查找启动目录的 `Component`、`components`，再回退到配置目录。

## 工具层接入

`WasmTool` 实现现有 `Tool` trait：

```rust
fn name(&self) -> &str;                 // provider 安全名
fn spec(&self) -> ToolSpec;             // 装载时缓存
fn execute(...) -> ToolFuture;          // spawn_blocking + core.call
```

要点：

- 每个组件维护一个实例池：无状态组件最多 4 个实例并行；`session` / `store` / `kv` 组件和 `wt.cve` 固定 1 个，保证 Cookie、文件和索引的一致性；
- 实例池按需扩容，trap 后槽位重建；
- `core.tools()` 只在装载时读一次；
- `core.call` 的 `summary` 进入模型上下文，`detail` 进入 `ToolOutput.details`；
- `ok:false` 映射为 `ToolOutput::error`；
- trap 后实例标记 poisoned，下次调用重建；
- 单次调用有 fuel / epoch deadline（30s），内存上限 2 GiB（CVE 索引解析）。

## 待做

- 公网目标的端到端回归。

## 非目标

- 不实现 pi 的 TypeScript/jiti 进程内扩展。
- 不执行任意原生代码。
- 不提供无限制的文件系统或 socket 访问。
