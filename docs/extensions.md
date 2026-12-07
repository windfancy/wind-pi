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
- release 构建首次装载 7 个组件约 6 秒（Cranelift 编译 + 写缓存），之后约 0.3 秒：
  编译产物按组件内容的 SHA-256 缓存在配置目录旁的 `wasmtime-cache/`，升级组件自然失效。
  debug 构建明显更慢，日常使用建议 release。

## 运行期热插拔（`--watch-components`，仅 TUI）

默认关闭。打开后会在后台监听组件目录（目录还不存在时监听它的父目录），
目录变动后重新扫描并替换组件工具：

- 事件只是「目录变了」；400ms 静默期把编辑器一次保存产生的多个事件合成一次重扫。
- 重扫只重建组件部分（`assembly::load_components`），不会重连 MCP 服务器；
  编译缓存命中，通常几十毫秒。
- 按工具名 diff：消失的名字被移除，其余全部重装——升级会保留工具名，
  所以「名字还在」不等于「没变」。
- 正在执行的调用持有 `Arc<dyn Tool>`，卸载只从注册表删除，不会把运行中的工具拆掉。
- 生效范围是**下一轮请求**：系统提示词里的工具声明与函数表在下一轮才更新。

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
| `tcp` / `tcp_batch` | `tcp` | 单次连接 + payload + banner（可走代理） |
| `tcp_open` / `tcp_step` / `tcp_close` | `tcp_stream` | 宿主持有 TcpStream/TLS，多轮收发，不透明句柄 + TTL |
| `job_start` / `job_poll` / `job_cancel` | `job` | 宿主批处理（`http_batch` / `tcp_batch` / 组件 `runner`），绕过 30s 工具超时 |
| `wordlist_open` / `wordlist_next` / `wordlist_seek` / `wordlist_close` | `wordlist` | 宿主持有字典，按目录白名单读取并分批下发 |
| `fs_list` | `fs` | 在 `--allow-dir` 根下递归列文件，按扩展名/路径过滤 |
| `fs_read` | `fs` | 读取 `--allow-dir` 根下文件；文本/二进制统一返回 |
| `listener_open` / `listener_poll` / `listener_close` | `listen` | 通用 TCP/TLS 监听；默认 loopback，`--listen-any` 放开 bind |
| `tls_identity_set` / `tls_identity_close` | `tls_identity` | 命名 TLS identity；组件读 PEM 后注册，宿主不读文件 |
| `job_resume` | `job` | 从 data-dir/jobs checkpoint 恢复未完成 job |
| `udp` | `udp` | 单包探测 |
| `dns` / `dns_query` | `dns` | 系统解析 / A、AAAA、CNAME、NS、MX、SRV、TXT、PTR（可指定 resolver） |
| `sysinfo` | `sysinfo` | 主机名/用户/主 IP |
| `kb_search` | `kb` | `<component-data>/kb.json` |
| `raw_store` / `raw_stat` | `store` | `<component-data>/raw`，路径规范化 |
| `kv_get` / `kv_put` | `kv` | `<component-data>/kv` |
| `audit` | `audit` | `<component-data>/audit.jsonl` |
| `tls_cert` | `tls` | 用 native-tls 握手，x509-parser 解析证书字段 |

每次 `host.call` 都写审计；`Scope` 在 HTTP/TCP/UDP 入口校验。能力检查以当前工具的 `capabilities` 为准，组件 manifest 的并集只用于装载展示。
装载时还会校验：工具声明的每个 capability 必须是宿主认识的能力（`src/wasm/state.rs` 的
`CAPABILITIES`）。不认识的能力说明组件比宿主新，或者拼错了能力名——这样的工具不会注册，
`/components` 里显示原因，而不是等到调用时返回 `denied`（那看起来像用户的授权问题）。

## 批量任务交给插件：`job-runner`

宿主只负责调度（队列、并发、限速、重试、熔断、checkpoint、取消、findings 回收），**不认识工作项的含义**。工作项怎么处理和怎么判定，由组件自己声明：

1. 在 `core.tools()` 里导出一个工具，`capabilities` 加上标记串 `job-runner`。
2. 调用 `host.call("job_start", {...})` 时用 `runner` 指定该工具，`items` 传任意 JSON 数组。

```json
{
  "runner": "recon::probe-one",
  "items": [{ "host": "10.0.0.1", "port": 22 }, { "host": "10.0.0.2", "port": 22 }],
  "concurrency": 8,
  "rate_per_sec": 20,
  "retries": 1,
  "circuit_break": true
}
```

每个 item 会作为该工具的参数原样传入（`args = item`）。工具返回 `tool-reply.ok` 为真时记为成功，`ok = false` 或 trap 记为失败（失败会按 `retries` 重试）。findings 里每条形如：

```json
{ "index": 0, "ok": true, "result": { "summary": "...", "detail": {...}, "duration_ms": 42 } }
```

`runner` 可以写全名 `component::tool`、工具 id，或组件 id（唯一时）。约束：

- **同一组件的单实例场景会被拒绝**：若 runner 属于发起调用的组件本身且其实例池为 1（声明了 `session` / `store` / `kv`，或被 `component-limits.instances` 限制为 1），worker 会等不到实例，`job_start` 直接返回 `invalid`。
- **runner 内不能再开 job**：worker 线程里调用 `job_start` 返回 `denied`。
- **断点续跑**：`kind` 记为 `plugin`，checkpoint 里的 `items` 只保留未完成的项，`job_resume` 按 `done_indexes` 过滤后重跑。
- 发起方仍需声明 `job` 能力；runner 工具自己用什么能力由它在 `tool-spec.capabilities` 里声明。
- **runner 注册表是进程级的**：一个组件注册的 runner 可以被另一个组件提交的任务使用（brain/heads 分离）。各组件的流/job/kv 仍然隔离，只有 runner 命名空间共享。

### 协作式停止（stop_after / hits）

调度器在把 item 交给 runner 前注入 `job_id`。runner 可在自己的循环里：

- `host.call("job_should_stop", {"job_id": "..."})` → `{"stop": bool}`，读到 true 就提前收尾；
- `host.call("job_report_hit", {"job_id": "...", ...})` → `{"stop_triggered": bool}`，报告命中。

`job_start` 的 `stop_after: N`（0 = 不限）表示累计 N 次命中后自动置停止标志；worker 只在批次之间检查，正在运行的批次由 runner 通过 `job_should_stop` 协作退出。命中记录在 `job_poll` 的 `hits` 数组和 checkpoint 里；其他字段与 findings 一致（上限 500）。这是协议中性的调度原语，`job_should_stop` 需要 `job` 能力。

## Scope

默认只放行回环地址：

```powershell
wind-pi --components <dir> --allow-host example.com "..."
wind-pi --components <dir> --allow-host "*.example.com" "..."
wind-pi --components <dir> --allow-host "192.168.1.0/24" "..."
wind-pi --components <dir> --allow-host "2001:db8::/32" "..."
wind-pi --components <dir> --allow-private "..."
wind-pi --components <dir> --allow-any "..."   # 仅测试
wind-pi --components <dir> --proxy socks5://127.0.0.1:1080 "..."
wind-pi --components <dir> --wordlist-dir D:\wordlists "..."
```

`10.0.0.1`、`192.168.x.x`、公网域名默认返回 `permission denied`。

## 风险 gate 与 TUI 审批

`--allow-risk <none|low|medium|high|critical>` 默认 `medium`：

- `none` / `low` / `medium` 直接可用，**medium 不会弹出审批**；
- `high` / `critical` 需要显式提高，例如：
  ```powershell
  wind-pi --allow-risk high "..."
  ```
  提高之后风险门不再拦截，也不会再弹审批。

按组件自带的静态档位，只有 5 个工具是 `high`：`scan.sqlmap`、`scan.sqlmap-inject`、`scan.sqlmap-exploit`、`tmpl.scan`、`tmpl.workflow`。`pwd.*`、`oob.*`、`recon.*`、`scan.web-*` 里的一部分是 `medium`，默认可用。

### 会话内授权

TUI 里审批面板除了「只允许这一次」，还可以把授权留在本会话（见 [tui.md](tui.md)）：

- **允许该工具**：只放行这个工具名，不动整体上限；
- **提高本会话上限**：把上限提到被拦调用那一档（例如 `medium` → `high`），之后所有不高于该档的工具都不再询问，需要第二次确认才生效。

两者都只活在本会话：`/new`、恢复其他会话或退出程序都会失效，不会写回 `config.json`（`/clear` 只清屏幕，`/clone` 与 `/fork` 只分叉会话文件，都不动授权）。授权的实际判定在 `permitted_rank()`（`src/wasm/tool.rs`）：工具被单独允许时直接放行，否则取「配置上限」与「会话上限」中较高者。

被拒绝或被拦住时，工具结果带有 `details.needs_approval` 与 `details.needed_risk`，文字里直接要求模型说明所需授权而不是换参数重试。

### 参数级风险（`risk-for`）

静态档位只描述工具本身，所以宿主在每次审批之前都会调用组件的 `core.risk-for(tool, args)`，并取「静态档」与「参数级判定」中较高者（`WasmTool::dynamic_risk`）。组件可以按参数收紧，审批就从「按工具」变成「按动作」。当前 windtoolkit 各组件仍返回静态档，行为不变，但契约已真正生效。

`risk-for` 声明为纯函数：它失败或 trap 时宿主回退到静态档并打印 warning，而不是让该工具的所有调用都失败（出问题的实例槽会被重建）。

## 目录布局

```text
<startup_dir>/Component/*.wasm   # 启动目录，优先
<startup_dir>/components/*.wasm  # 兼容小写目录

<config_dir>/
  components/                    # 全局组件目录，回退

<cwd>/reports/<YYYY-MM-DD>/      # 组件产物，按日期分目录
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
fn concurrency_safe(&self) -> bool;     // 组件的 tool-spec 声明
fn prompt_section(&self) -> Option<String>; // 组件的 prompt-sections
fn execute(...) -> ToolFuture;          // spawn_blocking + core.call
```

要点：

- 每个组件维护一个实例池：无状态组件最多 4 个实例并行；`session` / `store` / `kv` 组件和 `wt.cve` 固定 1 个，保证 Cookie、文件和索引的一致性；
- 实例池按需扩容，trap 后槽位重建；
- `core.tools()` 只在装载时读一次；
- `concurrency-safe` 变成真实约束：声明 `false` 的工具在同一批里单独串行执行，其余仍并行；无论落在哪一组，结果顺序始终等于模型给出的调用顺序（`agent::run::execute_tools`）；
- `core.prompt-sections()` 在装载时读一次，渲染成 `<component_instructions>`，按组件自己的 `order` 排序、跨工具去重；`/tools` 关掉的工具不再注入。注入走 `prompt::append_sections`，与 skills 同一位置，`/cd`、`/reload`、恢复与导入会话都会重新拼；
- `core.call` 的 `summary` 进入模型上下文，`detail` 进入 `ToolOutput.details`；
- `ok:false` 映射为 `ToolOutput::error`；
- trap 后实例标记 poisoned，下次调用重建；
- 单次调用有 fuel / epoch deadline（30s），单实例内存默认 512 MiB（`--component-limit` 可改，wt.cve 解析索引时可调大）。

## 待做

- 公网目标的端到端回归。

## 非目标

- 不实现进程内的 TypeScript / JS 扩展（宿主不嵌 JavaScript 运行时）。
- 不执行任意原生代码。
- 不提供无限制的文件系统或 socket 访问。

## 通用资源策略

- `--component-limit <id>:<instances>:<memory_mb>` 为任意组件配置实例池与内存上限；宿主不再为单个组件写特判；
- `--net-probe <host:port>` 仅用于 `sysinfo.net` 选择主网卡，未配置时返回 degraded；
- 相对路径（如 `cve/cve_index.json.gz`）在第一个 `--allow-dir` 根下解析。
