# WASM 扩展（组件插件）

> 状态：**wt@2.0.0 显式装载版**。启动不加载任何插件，只能通过 `/plusin` 装载。
> 不考虑旧 wt@1 组件兼容性；插件仓库为 `windtoolkit-wit`。

## 运行形态

- 组件格式：`wasm32-wasip2` WASM 组件。
- 契约：`crates/host/wit/wt/`，与 `windtoolkit-wit/wit/` 同步。
- 导出面：`bootstrap`（`init/manifest/settings/shutdown`）+ `tool`（工具面）。
- 导入面：typed 能力域，不再是 `host.call(method, payload)` 字符串通孔。
- 执行引擎：**Winch** 基线 JIT（x86_64 默认）；编译缓存 key 带 `w1_` 前缀。
- WASI：最小 shim（clocks/poll/random + cli/stream 桩），不依赖 `wasmtime-wasi`。

## 显式装载

```text
/plusin load <插件子目录>      编译并注册该目录下的 .wasm 组件
/plusin unload <id|目录|工具名> 从注册表移除并调用组件 shutdown
/components                    列出已加载组件与其工具
```

- 启动流程只装配内置工具和 MCP，`WasmComponent` 一个都不创建。
- `<插件子目录>` 在允许的插件根目录下解析：`--components` / `WIND_PI_COMPONENTS`
  优先；未配置时依次是 `<cwd>/Component`、`<cwd>/components`、配置目录 `components`；
  都没有时用 `<cwd>`。绝对路径必须在允许根目录内。
- 旧 `--watch-components` 自动重扫已移除；插件变化只能由 `/plusin` 显式触发。
- 卸载只从注册表移除；已持有 `Arc<dyn Tool>` 的在飞调用自然跑完，不强拆。
- 工具名冲突（包括内置工具和 MCP）会拒绝装载并回滚本次加载的全部工具。

推荐目录布局（由 `windtoolkit-wit/scripts/build_wasm.sh` 生成）：

```text
dist/plugins/
  wt.scan-web/
    plugin.toml
    component.wasm
    manifest.json
```

## 能力域（typed import）

| 域 | 主要能力 | 旧 method |
|---|---|---|
| `wt:host/http` | 请求 / 批量 / 会话 | `http*`、`session_*` |
| `wt:host/net-tcp` | 探测 / 批量 / 多轮流 | `tcp*` |
| `wt:host/net-udp` | 单包探测 | `udp` |
| `wt:host/net-dns` | 解析与记录查询 | `dns*`（含 resolver、qtype） |
| `wt:host/net-listen` | TCP/TLS 监听 | `listener_*` |
| `wt:host/tls` | 证书解析 / 身份注册 | `tls_cert`、`tls_identity_*` |
| `wt:host/fs` | 列目录 / 读文件 | `fs_list`、`fs_read` |
| `wt:host/store` | KB / KV / raw 落盘 | `kb_*`、`kv_*`、`raw_*` |
| `wt:host/jobs` | 批处理调度、命中、取消 | `job_*` |
| `wt:host/wordlist` | 字典句柄 | `wordlist_*` |
| `wt:host/sysinfo` | 主机 / 网卡信息 | `sysinfo` |
| `wt:host/text` | 字符集解码（Content-Type / meta 嗅探） | 新增（原在 guest 侧用 encoding_rs） |
| `wt:host/audit` | 审计写入 | `audit` |
| `wt:host/log` | 日志 | `log` |

`proxy` 不是独立接口：它是宿主 Scope 配置，注入 HTTP/TCP 能力，能力不丢。

`HostState` 实现所有域 trait；每个 trait 都把 typed 请求序列化后汇入**同一个**
`dispatch()`，Scope、能力白名单、URL/路径校验和审计仍只有一条路径。参数形状中
本来就没有 schema 的部分（job spec、sysinfo、kv value、raw 元数据）用 `json`
别名保留 JSON，其余为 typed record。

例外是 `wt:host/text`：它只做字节到文本的纯计算，没有 IO、没有资源、没有可校验
的 Scope，所以直接实现 trait 而不过 `dispatch()`，也不消耗任何 capability。顺带
省掉 body 的 base64 往返，并让编码表只存在宿主这一份（每个组件因此少约 175KB）。

## 安全与预算

- 能力声明来自组件实际 import 面 + manifest `capabilities` + 工具级 `tool-spec.capabilities`；
  运行期仍按 `Scope.allows()`、`--allow-dir`、`--allow-host` 校验。
- `--allow-risk` 默认 `medium`；`risk-for` 参数级判定与静态档取较高者。
- 单次调用 `FUEL = 1e10`、`TIMEOUT_MS = 30_000`，epoch 每 100ms 递增。
- 默认内存 512 MiB / 实例，`--component-limit <id>:<instances>:<memory_mb>` 可覆盖。

## IO 端口（`wt-port`）

`wt-core` 的出网 / 文件 / 字典 / 长任务不再直接 import SDK，而是经 `crates/wt-port` 的
域 trait 分派：

- 值类型（`HttpReq` / `HttpResp` / `TcpReq` / `TcpSession` / `FsContent` / `Wordlist` …）
  与 trait 都在 `wt-port`，所以 `wt-core` 能编到任何目标（含 x86），且**已完全不依赖
  `wt-wasm-sdk`** —— 纯计算 crate（`wt-kit` / `wt-port` / `wt-core`）可以在宿主机上单测。
- 端口按宿主能力域切成 **9 个 trait**（37 个方法）：`Http`（含 session 与 `decode_body`）、
  `Net`（无状态探测 + 有状态 `tcp_open/step/close` + UDP + DNS）、`Listen`（OOB 回连）、
  `Fs`、`Tls`、`Store`（知识库 / raw 落盘 / 审计）、`Sys`、`Words`（字典游标）、`Job`。
- **组件只装自己列出的域**：`declare_plugin!` 的 `domains: [..]` 编译期决定生成哪几个
  `Rc<dyn X>` 强制转换（那一步是链接根）。没列 = 不会被 LTO 保留 = 不占体积、不进 import 面。
  少写在首次调用时报「没有安装 X 域端口」；多写白付体积。`domains` 应与 `capabilities` 相符。
- 分派走 **thread-local**，每域一个槽；`bootstrap.init` 与 `tool_call` 各装一次（覆盖式，幂等）。
- 原生单测用 `wt_port::scope(Rc<Fake>)` 装全 9 域，guard drop 恢复原值，并行测试互不干扰。
  假端口（`wt-core/src/testkit.rs`）支持 HTTP 路由表、脚本化 TCP 服务端
  （`tcp_server(|sent| -> Vec<u8>)`）、登记文件、命中上报。范例见 `auth::port_tests`：
  FTP 多轮登录、banner 不符即止损、以及**逐字节投递的跨包分片重组**——最后这条真 socket
  造不出来（无法确定性「一次只给一个字节」），却是 SMB NEGOTIATE 真实丢帧的原因。
- 实测（2026-12-09 r7，`wt-inspect` 逐组件核对）：`net` 切分 + `redteam` 纯/网切分 +
  `domains` 精确化之后 dist **6.04 MB**，import 面按组件拉开了差距：
  **`wt.crypto` / `wt.payload` 零 IO 域**，`wt.pwd` 只剩 `Net`（3 个 net-* 接口），
  `wt.web` 10 → 4，`wt.scan-web` / `wt.scan-code` / `wt.cve` 各 11 → 4（`fs`/`http`/`jobs`/`text`），
  `wt.auth` 11 → 7，`wt.tmpl` 10 → 5，`wt.scan-sqlmap` 9 → 5，`wt.oob` 4，`wt.auth-driver` 2。

## `redteam` 的纯计算 / 联网切分

`redteam.rs` 以前一个文件一个 feature，于是 `wt.crypto`（只算哈希）也要为 `recon` 的
HTTP 与 `pwd` 的 TCP 付体积。现在按**是否触网**拆开，一个文件一个 feature：

| 文件 | feature | 工具 | 消费者 |
|---|---|---|---|
| `compute.rs` | `redteam` | hash.identify / hash.crack / enc.transform / payload.reverse-shell / wordlist.mutate / pw.inspect / pw.derive | wt.crypto、wt.payload |
| `recon.rs` | `redteam-recon` | recon.whois / crawl / js-endpoints / ip-info / localnet | wt.recon |
| `netx.rs` | `redteam-netx` | net.ping-sweep | wt.recon |
| `pwd.rs` | `redteam-pwd` | pwd.winrm / mysql / mssql / postgres | wt.pwd |
| `transfer.rs` | `redteam-transfer` | transfer.download / upload | wt.transfer |
| `web.rs` | `redteam-web` | web.harvest-words、socks.http | wt.web |
| `util.rs` | `redteam-base`（内部） | 参数读取、脱敏、URL 拼接 | 上面全部 |

`redteam`（纯计算）保留原名，所以 `wt.crypto` / `wt.payload` 的声明不用改；联网侧各
feature 隐含内部的 `redteam-base`，`mod redteam` 的编译门只挂在它上面。
判定「哪个函数触网」的标准只有一条：函数体（含其调用的子函数）里出现 `net::` 或
`port::`。按这条标准，`recon.js-endpoints` 是纯计算（只吃传进来的 JS 文本），但按命名
留在 `recon.rs`。

## `net` 的职责切分

`crate::net` 以前是杂物间：一个模块包了 http / tcp / udp / dns / tls_cert / sysinfo /
kb_search / raw_store / audit / session，于是任何用到 `net::get` 的模块都会把整套
端口域拉进组件。现在按「落到哪个端口域」拆成五块，各带一个 feature：

| 子模块 | 入口 | 端口域 | feature | 谁在用 |
|---|---|---|---|---|
| `net::http` | `request` / `get` / `get_batch` / `Resp` | Http | `net-http` | auth nikto nuclei cve sqlmap webhead enum、redteam-recon/-transfer/-web |
| `net::session` | `session_*` | Http | `net-session` | webhead |
| `net::tcp` | `tcp` / `tcp_exchange` | Net | `net-tcp` | sqlmap、redteam-recon/-netx/-pwd |
| `net::local` | `sysinfo` | Sys | `net-local` | redteam-recon |
| `net::store` | `kb_search` / `raw_store` / `audit` | Store | `net-store` | nuclei、redteam-transfer |

顶层名原样 re-export，调用点零改动。feature 依赖写在 wt-core 的 `[features]` 里
（`auth = [.., "net-http"]` 这种），所以插件只要照旧写 `features = ["nikto"]` 就够。

`domains:` 不再靠手写猜。`scripts/derive_domains.py` 按插件实际启用的 feature 闭包
扫源码里的 `port::<函数>` 调用点，推出该装哪些域，`--write` 直接写回：

```bash
python scripts/derive_domains.py           # 只看差异
python scripts/derive_domains.py --write   # 写回 17 个插件
```

**它是超集判定**：代码里写了就得装（哪怕某分支运行期不达），所以不会漏装；多装则由
`scripts/verify_imports.sh` 抓——那个脚本比对 `domains` 声明与实际 import 面，两边
任一不一致都 FAIL。

## 已知边界

- `net::probe`（`udp` / `dns` / `tls_cert`）曾长期零调用者，已整体删除：guest 侧
  `Net::udp` / `Net::dns` / `Tls::tls_cert` 与 `UdpResp` / `CertInfo` 一并移除（`wt.enum`
  与 `wt.oob` 用的是更细的 `port::dns_query(name, qtype, resolver)`）。宿主侧的
  `net-udp` / `tls.cert` 实现仍保留 —— 通用的 UDP 探测与 X.509 解析能力，将来做证书
  巡检时在 guest 侧加个薄壳即可。
- 当前 guest SDK 仍由单个 `sdk` world 一次性生成（`wit/worlds.wit` 里的窄 world 是
  预留，未启用）。域拆分让 import 面按组件区分开了，但还没有按 world 声明收窄。
- Winch 仅支持 x86_64；其他架构需改用 Cranelift feature。
