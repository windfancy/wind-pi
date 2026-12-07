---
AIGC:
  Label: '1'
  ContentProducer: '中移九天人工智能科技（北京）有限公司'
  ProduceID: '8465672c-202d-47e3-9dc4-22440bfe63bf'
  ReservedCode1: '1.0'
  ContentPropagator: '中移九天人工智能科技（北京）有限公司'
  PropagateID: '2d7758da-0e42-4498-b186-32b83767de32'
  ReservedCode2: ''
---
# wind-pi 多实例并发设计：session 不串、进程不锁死

> 目标项目：`D:\code\wind-pi`（Rust 单进程 TUI 应用）
> 场景：同一台机器**多开多个 wind-pi 实例**（不同终端窗口/自动化并发），要求：① 各实例的会话互不串扰；② 任何情况下不因跨进程竞争而锁死。
> 现状分析：基于 `src/session.rs`、`src/tools/mod.rs`、`src/wasm/store.rs`、`src/wasm/runtime.rs` 完整阅读。

---

## 1. 现状：哪些地方多开会出问题

| # | 位置 | 现状实现 | 多开后果 |
| --- | --- | --- | --- |
| S1 | `session.rs create()` | 文件名 `<毫秒>_<slug>.jsonl`，`std::fs::write`（非独占创建）；session id 随机 hash | 同名碰撞概率极低，**但无 O_EXCL 保证** |
| S2 | `session.rs write_entry()` | `OpenOptions::append(true)` 追加，**无任何锁**；`leaf` 是内存状态 | 两实例 resume 同一文件 → **叶子互相覆盖、分支树交叉**（各自内存里的 leaf 不同步，append 出的 parentId 错乱） |
| S3 | `last_session()` / `--resume` | 按 mtime 取「最近」 | 两实例同时启动同一 cwd → **都选到同一个文件**，各自持有内存副本 → S2 恶化 |
| S4 | `fork`/`fork_at` | 读源文件 → 写新文件 | 读时对方正在 append，读到中间状态（OJ 安全性不受影响但上下文可能不完整） |
| S5 | wasm 组件 `data_dir`（`store.rs` raw/kv/kb + `state.rs` audit） | `<data>/<id>/...`，多实例共享路径，kv 全量 `fs::write` | 两实例组件存储**互相覆盖**，数据丢失 |
| S6 | 工具文件锁 `file_locks`（`tools/mod.rs`） | 进程内 `HashMap<Path, AsyncMutex>` | 跨进程无效 → 两实例 edit 同一文件 read-modify-write 竞争 |
| S7 | wasm 实例池 `Pool`（`runtime.rs`） | 进程内 `Mutex+Condvar` 等待可用实例；单实例调用受 `FUEL + TIMEOUT_MS` 约束 | 进程内安全（可界等待）；**跨进程无此约束问题**（不共享内存） |

**结论**：多开真正的乱点集中在 **S2/S3（session 单写者缺失）、S5（组件存储共享）、S6（文件工具无跨进程锁）**。S7 在进程内已有界，不需要跨进程方案。

---

## 2. 设计原则（「不串、不锁死」的实现纪律）

| # | 原则 | 含义 | 对应机制 |
| --- | --- | --- | --- |
| P1 | **单写者（single-writer）** | 一个 session 文件**同一时刻只允许一个进程写**；读可多进程 | 持有者登记（见 §3.2） |
| P2 | **锁粒度到文件，不做全局单例** | 多开是产品特性，**禁止**「只允许一个实例」的全局锁；锁只落在 session 文件 / 数据文件 | 每文件一把锁 |
| P3 | **每次取锁都有超时** | 取不到就报错或降级，**绝不死等**（这是「不锁死」的第一条） | `timeout` 参数 + 重试上限 |
| P4 | **锁都带持有者信息** | pid / token / 启动时刻，可诊断「谁占着、什么时候占的」 | 锁文件 JSON 元数据 |
| P5 | **崩溃自动回收** | 持锁进程退出（含崩溃）后锁自动可抢，**不残留** | stale 检测：pid 探测 + 心跳 TTL |
| P6 | **冲突默认降级不阻塞** | resume 撞锁 → **自动 fork 新会话继续**，而不是弹窗卡住用户 | `SessionBusy` → fork |

---

## 3. 方案分块

### 3.1 session 文件创建：独占创建 + 实例令牌（修 S1）

- `create()` 改用 `OpenOptions::new().create_new(true).write(true)`（O_EXCL 原子独占），文件名携带实例令牌：`{millis}_{pid}_{slug}.jsonl`。
- 若 `create_new` 返回 `AlreadyExists`（理论上极低），重试新随机名，最多 3 次，仍失败则报错（不覆盖已有文件）。
- 目的：**任何情况下不覆盖/不接管别人刚建的文件**。

### 3.2 会话持有者登记：single-writer（修 S2/S3，核心）

新增 `src/lock.rs` 进程级锁服务（纯锁文件，跨平台、不依赖平台 flock）：

```
<session>.jsonl  ← 会话数据（单写者）
<session>.lock   ← 锁文件，内容 JSON { pid, token, started_at, cwd }
```

- **take(path, timeout)**：
  1. 原子创建 `<session>.lock`（`create_new`）→ 成功则写入元数据，持锁。
  2. 失败说明已有人持有 → 读锁文件：
     - **活检查**：该 pid 是否存活（Windows：`OpenProcess` 探测；Unix：`kill(pid, 0)`；跨平台用 `sysinfo` crate 更稳）→ 存活：占用中；
     - **stale 判定**：pid 已死，或 `started_at` 超过心跳 TTL 未刷新 → 视为崩溃残留，删除后重试抢占（限次）；
  3. 全程受 `timeout` 约束（默认 2s），超时返回 `LockBusy { owner: pid, started_at }`，**绝不死等**。
- **refresh() / release()**：持锁期间每 30s 心跳刷新 `started_at`（防误判）；`drop` 释放删除锁文件；崩溃时靠 stale 检测兜底。

**对接现有流程**：

- `--resume` / `--session <path>`：`take` 成功 → 正常 resume；`LockBusy` → TUI notice「会话正被实例 {pid} 使用，已自动 fork 新会话」并执行 `fork_at` 到最近叶子（P6 降级，用户无感继续）。
- `last_session()` 的「最近会话」优先跳过**被占用的文件**，选下一个可用——两实例同时启动不会撞到同一个文件（除非用户显式指定）。
- 读侧（`list()` / `export` / `find`）：不加锁，只读安全（append 追加单行在 O_APPEND 下原子，读到的总是整行边界）。

### 3.3 组件数据目录：实例级作用域（修 S5）

现状 `<data>/<id>/raw|kv|kb` 多实例共享。改为**按作用域分桶**：

```
<data>/<instance_token>/<id>/...   ← 默认：实例私有（会话相关）
<data>/_shared/<id>/...            ← 显式声明 scope="shared" 才放这里
```

- 实例令牌 = `{pid}-{boot_ts}`（或 session id），在实例生命周期内稳定。
- 默认所有组件存储进实例私有桶 → **互相看不见、不覆盖、不串扰**（符合微内核「每个域独立存储」）。
- 需要跨实例共享的知识库（kb）/持久 KV，组件在 manifest 里显式声明 `store_scope = "shared"`，且对共享文件读写走 §3.4 的跨进程文件锁。
- `audit.jsonl`（审计）**只写实例私有桶**，天然隔离可追溯。

### 3.4 工具文件锁升级：进程内 + 跨进程双层（修 S6）

现有 `file_locks`（进程内 AsyncMutex）保留为第一层；写路径（`edit` 的读-改-写、`write` 的替换）包上第二层跨进程锁：

```
edit: acquire_project_lock(file, 5s) → read 全量 → apply edits → 原子替换 → release
```

- 锁文件：`.<basename>.wind-pi.lock`（隐藏，放目标文件同目录）。
- 复用 §3.2 的 `take/refresh/release/stale` 机制，`timeout=5s`；超时 → 报「文件被实例 {pid} 锁定，未修改任何内容」——**记录在错误方言里**（`Validation` 类错误码），而不是阻塞。
- 只读工具（read/grep/find/ls）不加锁；原子替换 `write_atomically` 本身安全，锁的目的是包住「读-改-写」的**整个事务**，防止 A 读了旧值、B 改完、A 用旧值覆盖的 lost-update。

---

## 4. 不锁死的三条兜底（任何锁都必须遵守）

1. **取锁一律带超时**：默认 2s（session 锁）/ 5s（文件锁），超时即返回 `LockBusy`，无无限等待路径。
2. **持锁进程崩溃 → 自动可抢**：pid 存活探测 + 心跳 TTL 双保险；TTL 默认 60s（30s 心跳 × 2，放宽到 90s 更稳）。
3. **非交互路径不用锁**：只读操作、列表、导出一律无锁，绝不因锁影响可用性。

> 反例（明确不做）：用 `flock`/`LockFileEx` 但无 stale 回收——进程崩溃后锁由 OS 持有直到句柄关闭，Windows 上崩溃必然释放，但 Unix flock 在进程崩溃时也会释放（内核持有）；真正的坑是「锁文件残留 + 无 pid 探测」，导致新进程永远认为被占用。因此本方案以**锁文件元数据 + 存活探测**为唯一事实来源，不依赖平台锁语义。

---

## 5. 与插件优先架构（architecture-plugin-first-redesign.md）的关系

- 本设计补足该文档 **Store 组件接口**（§6.6）的多进程语义：`jsonl-store` 的**默认实现即带 single-writer + 实例作用域**；换 `sqlite-store` 时锁由 SQLite 自身事务承担，接口不变。
- 补足 **R4 故障隔离** 的跨进程维度：组件存储以实例令牌隔离，一个实例的组件故障/崩溃不影响其他实例。
- 存储面（§6.6 `Store` trait）在此基础上加三个方法：`take_lock / refresh_lock / release_lock`（或由宿主统一包一层，保持组件无感）。

---

## 6. 代码落点清单

| 改动 | 文件 | 内容 |
| --- | --- | --- |
| 进程锁服务 | `src/lock.rs`（新增） | `ProcessLock`：create_new 原子建锁、pid 存活探测、心跳 TTL、超时 acquire、drop 释放 |
| session 创建 | `src/session.rs` | `create()` 改 `create_new(true)` + 文件名带 pid；AlreadyExists 重试最多 3 次 |
| session 单写者 | `src/session.rs` | `open_for_write()`：take 锁 → `SessionBusy` 返回；`is_locked(path)` 供列表/最近会话跳过占用文件 |
| resume 降级 | `src/tui/mod.rs` | resume 撞锁 → notice + 自动 `fork_at`；`--session` 显式指定时明确报错（不悄悄 fork） |
| 组件存储作用域 | `src/wasm/store.rs`、`src/wasm/runtime.rs` | `data_dir` 加 `<data>/<instance_token>/` 前缀；`scope="shared"` 才落 `_shared/`；audit 只进私有桶 |
| 工具文件锁 | `src/tools/mod.rs`、`src/tools/edit.rs`、`src/tools/write.rs` | 写路径包跨进程锁（`with_project_lock(path, timeout, op)`），超时报 `Validation` 错误方言 |
| 依赖 | `Cargo.toml` | 新增 `sysinfo`（pid 存活探测，跨平台） |

---

## 7. 验收

| 验收项 | 方法 |
| --- | --- |
| 双实例不串会话 | 两实例同开同一 cwd，各自对话 → 两侧 session 文件互不交叉，各自 resume 自己的分支 |
| resume 撞锁自动 fork | 实例 A 占用会话 X，实例 B `--resume X` → B 收到 notice 并自动 fork 新会话，不阻塞不报错 |
| 崩溃后会话可续 | 实例 A 强杀（Task Manager 结束）→ 实例 B resume 同会话成功（stale 回收） |
| 组件存储隔离 | 两实例同用某组件（如持久 KV）→ 各自读写互不影响 |
| 文件锁事务性 | 两实例并发 edit 同一文件 → 至少一个成功、另一个报「被 {} 锁定」，文件内容始终是某一次编辑的完整结果（无 lost-update） |
| 无无限等待 | 强制占用锁后，另一实例取锁均在 timeout 内返回（报 busy / stale 抢占），无 hang |

---

*本文基于 wind-pi 现有源码阅读（session.rs / tools/ / wasm/ / tui/），未改动代码；待确认后按 §6 落地。*

> MobileWork AI生成

---

## 8. 多实例跨进程通信（IPC）

> §3 解决的是「互斥」（谁写、谁持有）；本章解决「协作」（实例之间如何发现彼此、交换事件、请求对方、协调调度）。**原则：优先同一存储协议，跨进程尽量少建通道**——通信建立在 §3 的锁/文件之上，不引入新的状态源，避免「锁一套、消息一套」两套状态不同步。

### 8.1 通信方式选型（对照约束：Rust、无 node.js、Windows 为主跨平台）

| 方式 | 适用场景 | 在本项目中的取舍 |
| --- | --- | --- |
| **IPC 命名管道 / Unix socket** | 双向、高吞吐、本机唯一 | ✅ 主选：Windows 用命名管道（`CreateNamedPipe`）、Unix 用 `uds`；`tokio` 原生支持；**opencv/ipc-channel 等 crate 均有现成实现**；单机张力（同账号双开）完全够用 |
| **共享内存** | 超高频、大吞吐（视频帧等） | ⚠️ 不适合：会话/事件都不需要 KB 级高频共享；引入生命周期与同步复杂度 |
| **TCP localhost** | 跨机扩展（未来） | 🔸 备选：本地端口由持锁者注册，若将来「一台控制多台」再启用；默认不开 |
| **消息队列文件（邮箱式）** | 可靠投递、跨平台零依赖 | ✅ 辅助：**事件广播、crash 遗嘱**用带锁的目录式邮箱（每个实例一个 `mail/<instance_token>/` 收件箱），既可靠又与 §3 锁同源 |
| **共享文件（session jsonl 本身）** | 状态同步、审计回放 | ✅ 本就是协议：session 文件即事实源，跨实例「看到对方写的内容」= 直接读该文件（只读侧无锁） |

### 8.2 目标能力（按价值排序）

1. **实例发现**：启动时把自身注册到「实例表」（`<data>/_instances/<token>.json`，含 pid/启动时刻/存活心跳）——既是发现表，也是**目录服务**；退出/崩溃时作为遗像供其他实例感知。
2. **事件广播**：`SessionStarted / EntryWritten / ModelChanged / Error` 等事件发给订阅者（TUI 通知：另一实例改了会话、模型换了、出错了）。
3. **请求-响应（RPC）**：A 向 B 请求「展开会话树」「暂停/取消某运行」——例如用户在两实例中同时打开 `/resume`，选 B 正在用的会话时，A 不 fork 而是**先问 B 是否释放**（交给用户决定，或由 B 自动合并）。
4. **调度协调（远期）**：`Job` 任务队列跨实例认领（自动化域落地后），实现「谁空闲谁执行」——只是 §3.2 锁服务的直接扩展（任务锁即会话锁的泛化）。

### 8.3 具体设计：三层（与 §3 共用一套状态）

```
┌ 文件协议层（事实源）───────────────────────────┐
│  session jsonl（读自由/写单者）· 实例表 · 邮箱   │   ← 一切沟通最终都落到"文件"
├ 通信层（通道）─────────────────────────────────┤
│  IPC 命名管道/Unix socket（RPC + 高吞吐）       │
│  事件广播：mail/<token>/inbox（可靠投递）        │
└ 应用层（会话域/任务域）─────────────────────────┘
```

- **实例表**（发现 + 心跳）：每个实例启动写 `<data>/_instances/<token>.json`，内含 `{ token, pid, started_at, heartbeat_at, listen_addrs: {pipe: "wind-pi-<token>", unix: "..."} }`；每 5s 刷新 `heartbeat_at`（后台 tokio 任务）；退出删文件。其他实例扫描目录即知当前存活实例与**它们的 IPC 地址**——这就是「发现」。
- **事件邮箱**（可靠广播）：实例 A 写 `mail/<B_token>/<seq>.json`（带锁追加，复用 §3 锁服务）；B 轮询或接受到投递信号后消费；**不要求实时**，但保证「写成功即不丢」——适合通知/审计类事件。
- **IPC 命名管道**（RPC，请求-响应）：Windows `CreateNamedPipe` 实例名 `wind-pi::{token}`；Unix 用 `wind-pi-<token>.sock`。协议：单行 JSON `{version, method, args, request_id}` → 响应 `{ok, summary, detail}`（与进程组件宿主 §5.5 相同的 JSON-RPC 风格，**协议复用**）。tokio 异步服务端：每连接一个任务，方法白名单：`session.tree / session.fork / session.release / job.claim / agent.cancel / ping`。
- **会话归属查询**：`<session>.lock` 的 `pid` → 查实例表拿 IPC 地址 → 发 `session.release` 询问。**锁即路由**：不用单独的「谁会话」注册表，状态单一来源。

### 8.4 安全与失败语义

- IPC 服务端默认只监听**本机**（管道/UDS 天然本机）；Windows 命名管道 ACL 默认当前用户（可收紧）。
- **请求超时**：RPC 全部带超时（默认 2s），对方无响应返回 `Busy/Unreachable`——**P3 原则贯穿**，通信也不允许无限等。
- **实例消失**：轮询实例表，`heartbeat_at` 超过 TTL 未刷新即视为死亡 → 其锁全部按 §3.2 stale 回收；其邮箱不再新建投递。
- **单向依赖**：所有通信都**可从文件状态推导**（读实例表/锁/邮箱）；IPC 只是加速与交互，**不建 IPC 时功能不降级**——这是容错底线（只读侧、头部操作、降级 fork 都不依赖 IPC）。

### 8.5 与终端锁定 / 崩溃处理的结合

- 实例正常退出：后台轮询任务 stop → 删实例表 + 邮箱停收 + release 所有锁 → 删 inbox。
- 实例崩溃：`heartbeat_at` 停滞 → 他实例感知 → 其 IPCs 无响应（路由查不到）→ 其锁按 stale 回收，事件补发（邮箱相应对端不存在则丢弃并记录）。

### 8.6 代码落点（在 §6 基础上新增）

| 改动 | 文件 | 内容 |
| --- | --- | --- |
| 实例发现+心跳 | `src/runtime_registry.rs`（新增） | `InstanceTable`：启停注册、5s 心跳、TTL 扫描 |
| 事件邮箱 | `src/eventmail.rs`（新增） | 带锁的写投递 + 消费游标（`<data>/mail/<token>/`） |
| IPC 服务端 | `src/ipc.rs`（新增） | tokio 命名管道/UDS 异步 server，JSON-RPC 风格 + 方法白名单 |
| IPC 客户端 | `src/ipc.rs`（同文件） | `discover()` 查实例表 → `connect(token)` → `request(method, args)`（超时 2s） |
| 会话归属路由 | `src/lock.rs` | `owner_address(&lock_meta) -> Option<SocketAddr/pipe名>`（读实例表） |
| TUI 集成 | `src/tui/mod.rs` | 收到事件 → notice（「实例 B 已 fork 会话 X」等）；`/instances` 面板列出存活实例 |
| CLI 集成 | `src/cli.rs` | `wind-pi instances`（列出）、`wind-pi release <session>`（请求持锁者释放） |
| 依赖 | `Cargo.toml` | `uds`/`named-pipe`（或 `ipc-channel` 统一封装） |

### 8.7 验收（并入第 7 章）

| 验收项 | 方法 |
| --- | --- |
| 实例互见 | 双开后两实例各自 `/instances` 都列出对方（含 pid/启动时刻） |
| 事件广播 | A 在会话 X 追加消息 → B 收到 notice「实例 A 更新了会话 X」（邮箱投递） |
| RPC 请求释放 | B 选中 A 占用的会话请求释放 → A 弹确认或自动 fork 回应，B 收到结果 |
| 无 IPC 降级 | 手动禁用 IPC（环境变量）→ 功能全部正常（仅失去实时通知与 RPC 交互） |
| 实例崩溃感知 | 强杀 B → A 在 TTL 内标记 B 死亡、B 的锁可回收、事件不再投往 B |

*本章在并发设计 §3 基础上追加，未改动代码；采纳后并入 v1.1。*

> MobileWork AI生成
