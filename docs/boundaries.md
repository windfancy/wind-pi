# 三层边界：信任、Scope、隔离

这份文档只回答一个问题：**当模型决定做一件事时，有哪几层能拦住它，每层各自拦什么、不拦什么。**

三层是独立的判定，顺序固定：

```text
启动   项目里有 .wind-pi/ 、Component/ 吗？
         └─ 信任层：没有信任就一律不加载          （决定"哪些代码/配置会跑"）

调用   这个工具允许被调用吗？
         └─ 风险层：--allow-risk + 会话内授权 + 审计（决定"哪一类动作可以发出去"）

目标   这次调用的目标在授权范围内吗？
         └─ Scope 层：--allow-host / --allow-dir … （决定"发到哪里、读哪个目录"）

执行   WebAssembly 组件在 wasmtime 里跑；内置工具以本进程身份跑
         └─ 隔离层：能力式 host.call + fuel/epoch + 内存上限 + 实例池
```

三层都不负责"这个目标该不该被测"——那是授权文件与人的责任，见文末。

## 1. 信任层：决定加载什么

一个工作目录可以自带 settings、MCP 服务器、WASM 组件、skills、prompt templates、keybindings。这些东西一旦加载，就带着 agent 的权限运行，所以默认**一条都不加载**。

被检查的路径（`src/trust.rs::project_resources`）：

```text
.wind-pi/settings.json      .wind-pi/mcp.json
.wind-pi/skills             .wind-pi/prompt-templates
.wind-pi/keybindings.json   Component/   components/
```

三种放行方式：

| 方式 | 作用范围 | 落盘 |
| --- | --- | --- |
| `--approve` | 本次运行放行 | 写入 `trust.json` |
| `--no-approve` | 本次运行拒绝，覆盖已保存的放行 | 写入 `trust.json`（记一条拒绝） |
| `/trust on\|off`（TUI） | 本次运行 | 写入 `<配置目录>/trust.json`（按规范化后的绝对路径记） |

判定文案与当前状态可以用 `/trust`（无参数）查看；启动时若发现项目资源但未信任，会给出提示而不是静默跳过。

**信任层不做什么**：

- 不做完整性校验：不比对哈希、不验签，"信任过"意味着"以后改了也不再问"；
- 不区分资源类型：信任一次等于放行该目录下全部资源；
- 不是沙箱：它只管"加载不加载"，`config.json`（全局配置）里的 MCP 服务器与组件不受它约束。

## 2. 风险层：决定哪类动作可以发出去

工具按静态风险档标注（`none` / `low` / `medium` / `high` / `critical`），宿主取三者中最高者作为本次调用的档位：

1. 工具自带静态档（内置工具也声明：`read` / `grep` / `find` / `ls` 是 `low`，
   `bash` / `write` / `edit` / `powershell` 是 `medium`，`ask_question` 是 `none`；
   MCP 服务器在 `mcp.json` 里用 `risk` 声明，默认 `medium`）；
2. 组件 `core.risk-for(tool, args)` 的参数级判定（纯函数，失败时回退静态档并打印 warning）；
3. 会话上限（`/tools` 或审批面板里提高过的话）。

判定点只有一个：`ToolRegistry::execute` 里的 `Gate`，所以来源（内置 / WASM / MCP）
不影响规则。默认 `--allow-risk medium` 下，内置工具与从前完全一样，不弹审批；
`--allow-risk low` 才会拦 `bash` 这类会改变系统的工具。

判定：档位不高于 `--allow-risk`（默认 `medium`）就直接执行；高于它则在 TUI 弹出审批面板，`--mode json|rpc` 与一次性运行没有交互 UI，直接返回错误结果，并带 `details.needs_approval` / `details.needed_risk`，让模型说明需要什么授权而不是换参数重试。

审批面板的四种回答（`src/wasm/tool.rs::permitted_rank`）：

| 回答 | 语义 |
| --- | --- |
| 允许这一次（`y` / `Enter`） | 只放行当前调用 |
| 允许该工具（`o`） | 本会话内该工具名全部放行，不动上限 |
| 提高本会话上限（`a`，需二次确认） | 上限提到这一档，之后同级及以下都不再问 |
| 拒绝（`n` / `Esc`） | 返回错误结果 |

**风险层不做什么**：

- 不是"内容审查"：档位是工具声明的，不分析参数意图；
- 会话内授权不落盘，`/session new`、恢复其他会话、退出都清空；
- `--allow-risk high` 之后风险门对 high 及以下完全不再拦截，也不再弹审批。

每次 `host.call` 都写 `<component-data>/audit.jsonl`（方法、参数摘要、结果状态），审计是记录不是拦截。

## 3. Scope 层：决定目标

默认**只放行回环地址**。这一层在宿主侧校验，组件没有自己的 socket，因此绕不过去。

| 参数 | 放行范围 |
| --- | --- |
| （默认） | `127.0.0.0/8`、`::1`、`localhost` |
| `--allow-host <host>` | 精确主机、`*.example.com`、`192.168.1.0/24`、`2001:db8::/32`，可重复 |
| `--allow-private` | 私网与链路本地（`10/8`、`172.16/12`、`192.168/16`、`fc00::/7`、`fe80::/10`） |
| `--allow-any` | 全部放行，仅用于测试 |
| `--allow-dir <dir>` | `fs_list` / `fs_read` / `wordlist_open` 与相对路径数据文件（如 CVE 索引）的根，可重复 |
| `--listen-any` | 允许 `listener_open` 绑非回环地址（默认只能绑回环） |
| `--net-probe <host:port>` | 只用于 `sysinfo.net` 选主网卡，不改变放行范围 |

几个容易漏掉的点：

- **重定向逐跳校验**：HTTP 的第一跳通过不代表 302 的目标通过，每一跳都重新判 `Scope`，被拦时错误信息写"redirect to … is outside the authorized scope"；
- **TLS 证书与主机名默认校验**（`tcp_open` 同样），不存在"关掉校验就好"的默认值；
- **代理不是例外**：`--proxy` 只改出口，目标判定仍在宿主侧；
- **Scope 与工具无关**：哪怕风险档是 `low`，目标不在范围里一样拒绝；反过来 `--allow-any` 也不会自动抬高风险档。

## 4. 隔离层：执行时到底被限制了什么

### WASM 组件

组件跑在 wasmtime 里，采用能力式接口（`wit/wt/`）：没有环境变量、没有文件系统、没有 socket，一切外部能力都通过 `host.call` 申请，宿主按当前工具的 `capabilities` 与 Scope 逐次判定。

| 限制 | 值 | 位置 |
| --- | --- | --- |
| 单次调用时限 | 30s（fuel `1e10` + epoch deadline） | `src/wasm/runtime.rs` |
| 单实例内存 | 默认 512 MiB，`--component-limit` 可改 | `src/wasm/state.rs` |
| 实例池 | 无状态最多 4 并行；声明 `session`/`store`/`kv` 或 `wt.cve` 固定 1 | `src/wasm/tool.rs` |
| 每组件覆盖 | `--component-limit <id>:<instances>:<memory_mb>` | `src/wasm/*` |
| 网络能力 | 只有 http / tcp / tcp_stream / udp / dns / listen，全部过 Scope | `src/wasm/{http,net,dns,listener}.rs` |
| 文件能力 | 只有 `fs_*` / `wordlist_*` / `store` / `kv`，全部限定在 `--allow-dir` 与 `<component-data>` 下 | `src/wasm/{fs,wordlist,store}.rs` |
| WASI | 只有 clock / poll / random，cli 与 streams 是桩 | `src/wasm/wasi.rs` |

组件 trap 不会带走宿主：实例标记 poisoned，下次调用重建。

### 内置工具

`read` / `write` / `edit` / `bash` / `powershell` / `grep` / `find` / `ls` **不在沙箱里**：它们以 wind-pi 进程的身份执行，能到达这个用户能到达的一切。它们受到的约束是工程性的，不是安全边界：

- 工具开关：`--tools` / `--exclude-tools` / `--no-tools` / `/tools on|off`；
- `bash` / `powershell` 有超时、输出按字节截断、退出时清理子进程树；
- 文件编辑走"唯一匹配"与原子写，避免改错文件（正确性，不是安全性）。

因此**不要在没有隔离的环境里运行不可信的模型或不可信的 MCP 服务器**：内置工具有 agent 用户的全部权限。

## 5. 三层不提供什么

| 期望 | 实际 |
| --- | --- |
| 容器 / 虚拟机隔离 | 没有。需要时把 wind-pi 放进容器、VM 或受限用户里 |
| seccomp / AppArmor / 网络命名空间 | 没有，也不打算在进程内实现 |
| 文件系统 jail（针对内置工具） | 没有；`--allow-dir` 只约束组件 |
| 目标授权校验（"这个 IP 属于本次范围吗"） | 没有。Scope 是白名单机制，不是授权范围核对 |
| 行为检测 / 内容防泄漏 | 没有。审计只记录，不分析 |
| 多用户隔离 | 没有。状态都在当前用户的配置目录与会话目录里 |

## 6. 一次授权测试的推荐组合

```powershell
# 只测一个网段、只允许中风险、字典放在固定目录、产物落在工作目录
wind-pi --allow-host 10.10.0.0/24 --allow-risk medium `
        --allow-dir D:\engagements\acme\wordlists `
        --proxy socks5://127.0.0.1:1080
```

配合：

- `--tools` 关掉与本次无关的工具（`read`/`write` 留在手里，`bash` 视需要）；
- 在 TUI 里用 `/tools` 复核授权状态，用 `/components` 确认加载了哪些组件与档位；
- 结束前核对 `<cwd>/reports/<日期>/<component>/audit.jsonl` 与 job findings。

三层重叠的地方（例如"允许该工具"+"`--allow-any`"）不会互相放大：每个判定独立成立才放行。
