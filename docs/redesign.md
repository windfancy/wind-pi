# 架构重构记录：从两份设计稿到当前实现

这份文档记录一次改动的来龙去脉：哪些设计被采纳，哪些被改造，哪些没做以及为什么。
它面向两类读者——想改这块代码的人（先读「现状结构」和「决策记录」），以及想知道
「为什么和两份设计稿不一样」的人（先读第一、二节）。

功能项的状态与进度台账见 [feature-inventory.md](feature-inventory.md)；本文件记录取舍理由。

两份设计稿本身仍然在仓库里（`architecture-plugin-first-redesign.md`、
`multiprocess-concurrency-design.md`），作为讨论记录保留；它们不是当前行为的描述。

## 1. 出发点

两份稿子的共同目标可以压成四条：

1. **极简内核**：核心只做环、契约、注册表、门禁，不含业务实现。
2. **一切皆插接**：工具、存储、provider、策略、界面都能替换。
3. **多实例**：同一台机器开多个实例，会话不串、进程不锁死。
4. **杜绝硬编码**：装配只有一个地方，配置只有一个注册表。

落地时发现两个必须先解决的现实问题，否则前三条都是空话：

- 会话存储是「内存模型 + 文件路径」的混合体（`SessionManager` 的 28 个方法里有 7 个
  直接接收 `sessions_dir: &Path`），存储换不了，多实例也就无从谈起。
- 风险门只存在于 `WasmTool` 里：`bash`、`write`、`edit` 与 MCP 工具**从来不看
  `--allow-risk`**，而 `boundaries.md` 写的是「工具按静态风险档标注」。

## 2. 设计稿逐条处置

| 设计稿条款 | 处置 | 实际做法或原因 |
| --- | --- | --- |
| 统一 `Component` 元数据 + 注册表 | **采纳（改造）** | `ToolMeta` 并入 `Tool` trait（`risk`/`call_risk`/`summary`），注册表按名字索引；没有引入 `as_any` downcast |
| 一切能力用 trait 表达 | **部分采纳** | `SessionStore` 是真正的新端口；`Provider`/`Tool` 原本就有；规划/反思用 enum 而不是 `dyn Trait`（`async fn` in trait 不是 dyn-compatible） |
| `components.toml` 装配层 | **不做** | 已有 `settings.json` + CLI 两套入口；`Assembly` 是唯一装配点，够用 |
| 规划/反思策略槽 | **采纳（降级）** | `Reflector` 是 enum，插在 `run_loop` 四个既有分支的出口，不重写循环 |
| 七态状态机 + `plan.json` | **采纳（改造）** | 七态挂在**节点**上而不是 session 上；计划存 session entry（重放即重建），不存独立文件 |
| 技能召回 / 上下文组装器 | **未做** | 现有 `Resources::prompt_section` 已按需注入；没有证据表明技能数量已成为预算问题 |
| `UiProjection` 组件 | **未做** | 需要一张真实的渲染需求清单；现在 `Item::Tool { detail }` 已经够用 |
| Store / UiChannel 组件化 | **部分采纳** | Store 完成；UiChannel 仍是 `Mode` 枚举，没有第二个实现就没有必要抽象 |
| watcher 热插拔 | **未做** | 引入 `notify`，还要处理 Windows 半写文件与在飞调用；价值最低 |
| WASM 组件宿主扩展（策略/技能） | **未做** | 没有真实组件需要，先不造契约 |
| 进程组件宿主 `src/proc/` | **不做** | `mcp.rs` 已是可用的 stdio JSON-RPC 宿主，再写一套是重复实现 |
| 组件间消息层（Channel） | **不做** | 单进程内把 trait 调用降级为序列化调用 |
| 依赖图 / 反依赖卸载 / 能力语义检索 | **不做** | 无消费者；装载期能力校验试过又回退了（见 §3.9） |
| 组件签名（SHA-256 + 签名） | **不做** | WIT manifest 没有 hash 字段，装载侧没有比对锚点；做防篡改需要先改契约 |
| 拆 `kern-core` crate | **延后** | `tests/architecture.rs` 的源码断言已经挡住大部分违约，拆 crate 是机械大改 |
| 文件锁 + pid 探测 + 心跳 TTL | **改造为 CAS** | 见 §3.2 |
| 实例表 + 心跳文件 + 命名管道 + 邮箱 | **改造为 events 表** | 见 §3.7 |
| 组件数据按实例分桶 | **不做** | 会让 KV 每次启动清零；改为按数据种类分桶（会话内 / 共享 / 审计） |

## 3. 决策记录

每一条都是「问题 → 选择 → 为什么」，按发生顺序。

### 3.1 会话存储先端口化，再上 SQLite

**问题**：`SessionManager` 把文件读写和领域逻辑混在一起，28 个方法里有 7 个接收
目录路径，`SessionSummary.path: PathBuf` 被 TUI 直接用来删除与重命名。

**选择**：先把领域（entry 树、分支、导出、压缩）与持久化分开，`SessionStore` 只有
11 个方法；`JsonlStore` 平移原有逻辑（行为零变化），然后才有 `SqliteStore`。

**为什么**：先换后端会同时改「语义」和「持久化」，出问题分不清是谁的锅。平移阶段
450 个既有测试是保护网。

### 3.2 用 CAS 代替文件锁

**问题**：设计稿要求「锁文件 + pid 存活探测 + 30s 心跳 + 60s TTL」。

**选择**：`sessions.version` 做乐观并发。写入时在事务里读版本号，不一致就返回
`Diverged { remote_leaf }`。

**为什么**：pid 探测有三个坑——PID 复用会把无关进程当成持有者；「删除再创建」有
TOCTOU 竞态；心跳任务本身是一个需要维护的后台生命周期。CAS 把这三个问题一并消掉，
而且**不会锁死**：冲突立即返回，不等待。

代价：JSONL 后端没有 CAS，只能做到「发现 leaf 不一致」。这个不对称写在
`docs/sessions.md` 里，并作为选 `--store jsonl` 时要知道的前提。

### 3.3 `Diverged` 之后自动分叉，而不是报错

**问题**：A 和 B 同时打开同一会话，A 先写，B 再写会撞版本。

**选择**：B 重新加载对方的分支，`fork_at` 到对方叶，把这一条写进新会话，界面提示
新会话 id。显式 `--session <id>` 也分叉，不阻塞。

**为什么**：让用户手动处理冲突，正是多实例变得不好用的那一刻。分叉不会丢任何人的
数据——对方的会话完好，B 的继续写在新会话里。

实现里有两个容易漏的点，都写进了测试：`Diverged` 必须携带真实 leaf（header 没有
checkout 标记时取最后一条 entry）；分叉后新条目的 `parentId` 要改指分叉点，否则
历史会消失。

### 3.4 风险门统一到 `Gate`

**问题**：只有 `WasmTool` 检查 `--allow-risk`；`bash` 与 MCP 工具从不检查。

**选择**：`Gate` 放在 `ToolRegistry::execute`，`Tool` 增加 `risk()`（静态档）与
`call_risk(args)`（组件可按参数上调）。内置工具声明档位：只读 `low`，写与执行
`medium`，`ask_question` `none`。

**为什么**：默认 `--allow-risk medium`，所以默认行为**完全不变**（`bash` 仍然不弹
审批）；只有显式 `--allow-risk low` 才会拦写操作。这样「更严的档位」是可用的，
而升级不会吓到现有用户。

`RiskLevel` 从 `wasm` 移到顶层 `src/risk.rs`：否则 `tools` 要依赖 `wasm` 才能声明
风险，而 `WasmTool` 已经依赖 `tools`。

### 3.5 计划存 entry，不存 `plan.json`

**问题**：设计稿写「目标 → plan.json → HITL → 断点续跑」。

**选择**：`plan_created` / `plan_node_changed` / `plan_replaced` 三种 entry，
`SESSION_VERSION` 3 → 4；`Plan` 由重放重建。

**为什么**：独立文件是第二事实源。崩溃发生在「写 plan.json」与「写 transcript」
之间时，两个文件会分叉，恢复时不知道信谁。entry 方案让 `--resume`、`fork`、
`/tree` checkout、`export` 全部自动支持计划，一条新的恢复路径都不需要。

`blocked` 状态存完整载荷（工具、风险、参数、问题），否则重启后审批面板无法重建——
这是设计稿漏掉的细节。

七态挂在节点上而不是 session 上：一个 session 可以有多轮对话、多个任务，
session 级只需要五个由节点推导出来的状态，且不落盘。

### 3.6 编译缓存自己管，不用 wasmtime 的 `cache` feature

**问题**：7 个组件每次启动都要跑 Cranelift，约 3 秒。

**选择**：`Engine::precompile_component` 写 `<sha256>.cwasm`，下次
`Component::deserialize`。

**为什么**：先按设计稿开了 wasmtime 的 `cache` feature，实测**一个缓存文件都没有**
——它只覆盖 `Module`，`Component::new` 绕过它。自管之后同一台机器上从 3.0 秒降到
0.24 秒（首次 6.3 秒，因为要写缓存）。

顺带删掉 `cache` feature：它什么也没做，却会拉进 zstd（+1 MiB）。

### 3.7 `/instances` 用 events 表，不用心跳文件

**选择**：每次 append 在同一事务里写一行 `events` 并更新 `sessions.owner_token`；
`/instances` 按最近 5 分钟聚合。

**为什么**：心跳文件是独立于写入的状态，两者会不一致（进程活着但会话没动，或者
写完就崩溃）。用写入本身当心跳，「活着」的定义就是「最近写过」，不需要 stale 检测。

### 3.8 明确不做的

见 §2 表格的「不做」行。共同理由：没有真实消费者，或者需要先改对外契约
（WIT、会话格式）。设计稿里「进程级微内核」「内核级消息重排」「运行期加载内核代码」
三条也不做，理由与稿子自己的 §10.2 一致。

### 3.9 装载期能力校验：试过，回退

**问题**：组件声明 `capabilities`，如果宿主不认识其中某个，工具注册后每次调用都
返回 `denied`，看起来像授权问题而不是契约问题。

**尝试**：装载时逐个工具校验，宿主不认识的能力就把工具排除，`/components` 说明原因。

**结果**：单元测试全绿，但端到端测试立即挂了两批——`wt.web` 的工具声明 `html`
（渲染语义），`auth` 组件声明 `job-runner`（作为 `job_start` runner 的标记）。
契约允许 `capabilities` 是自由标签，不是宿主方法白名单，所以「宿主不认识」
无法区分「组件比宿主新」和「组件自己的标签」。

**结论**：回退。未知方法的判断继续留在调用期：`host.call` 一个宿主没实现的
方法返回 `denied: unknown host method: …`，信息已经足够。

**教训**：这条规则纸面上成立，只有跑真实组件才发现语义不对。端到端测试比
单元测试更早发现「契约理解错误」。

### 3.10 组件热插拔默认关闭（已删除，2026-12-10）

**当时的选择**：`--watch-components`，默认关。**现状**：开关、监听线程与重扫实现均已删除；
插件变化只能由 `/plusin load|unload` 显式触发。以下记录当时的取舍理由。

**为什么**：它多一个监听线程和每次文件变动的重扫，而绝大多数运行根本不动组件
目录。风险门统一（§3.4）的教训是默认路径必须保持不变——同一个理由。

实现上有两个细节值得记住：`notify` 把编辑器的一次保存报成多个事件，所以需要
静默期合并；升级会保留工具名，所以 diff 不能只看名字集合，新扫描到的每个工具
都要重装。

## 4. 现状结构

### 4.1 分层（单 crate 内的模块边界）

```
ui      tui/ · cli.rs · assembly.rs（装配）· config.rs
feat    agent/plan.rs · agent/reflect.rs · trust.rs
base    tools/ · ai/ · session/ · wasm/ · mcp.rs · resources.rs · memory.rs
kern    agent/run.rs · agent/events.rs · agent/listener.rs · risk.rs
```

`tests/architecture.rs` 守着三条线：存储层与工具层不引用界面层；agent 只依赖工具
契约（白名单）；装配只发生在 `assembly.rs`。

### 4.2 端口与实现

| 端口 | 实现 | 选择方式 |
| --- | --- | --- |
| `SessionStore` | `JsonlStore`、`SqliteStore` | `--store` / `store` 设置 |
| `Tool` | 内置、`WasmTool`、`McpTool` | `--tools` 等 |
| `Provider` | OpenAI 兼容、Anthropic、Google、Bedrock（`AnyProvider` 枚举） | `--provider` |
| `Reflector` | `None`、`Rule` | `--reflector` |
| 界面通道 | text / json / rpc（`Mode` 枚举） | `--mode` |

「插接」的边界：能力可插，**语义与门禁执行点不可插**——`AgentLoop` 本身、
`Gate` 的唯一入口、会话树规则都是固定的。没有这条约束，极简内核会在半年内变成
「什么都能改的配置系统」。

### 4.3 一次运行的装配

```
config → Assembly::build_tools（内置 → 组件 → MCP → --tools 筛选）
       → Assembly::build_provider
       → SessionManager（经 SessionStore）
       → run_agent_loop（Gate + Reflector + 可选 plan）
```

`cli.rs` 只调用两次 builder，不再出现 `no_tools` / `no_components` 的嵌套判断。

## 5. 使用变化

| 变化 | 说明 |
| --- | --- |
| 默认会话后端 | `sqlite`（`<session_dir>/sessions.db`）；`--store jsonl` 回到一文件一会话 |
| 迁移 | `wind-pi sessions import`，幂等；库为空但目录有 JSONL 时首次启动提醒 |
| 多实例 | 撞版本自动分叉并提示；`/instances` 看谁在写 |
| 风险门 | 默认不变；`--allow-risk low` 现在真的会拦 `bash`/`write`/`edit` |
| 反思 | `--reflector rule`（默认）会在截断/中断/重复调用时各纠正一次；`none` 恢复旧行为 |
| 计划 | `--planner recursive` 生成并注入；`/plan` 展示；会话格式版本 4（旧会话照常可读） |
| 组件 | 编译结果缓存在配置目录旁的 `wasmtime-cache/`；启动 3.0s → 0.24s；插件由 `/plusin` 显式装载 |

## 6. 验证与守卫

| 层 | 手段 |
| --- | --- |
| 领域行为 | 457 个 lib 测试（存储、计划、反思、门禁、注册表、热插拔 diff） |
| 分层 | `tests/architecture.rs` 四条源码断言 |
| 多进程 | `tests/store_multiprocess.rs`：8 个真实进程 × 25 次追加，200 条无丢失 |
| 后端等价 | 同一操作序列在 JSONL 与 SQLite 上产出逐字节相同的 `export` |
| 迁移 | v1 库打开后自动补 `owner_token` 列与 `events` 表 |
| 前端契约 | `tests/cli_contract.rs`：离线、缺 key 不发请求、一行一个 JSON、管道关闭不 panic |

性能基线（release，7 个组件）：首次启动 6.3 秒（编译 + 写缓存），之后 0.24 秒。

## 7. 遗留

| 项 | 触发条件 |
| --- | --- |
| 计划节点的自动推进 | 现在计划是「可审阅的指引」：生成后注入提示词，节点状态由人工或后续功能推进；要自动推进得让模型主动上报（新工具）或宿主推断（不可靠） |
| 接管（A 请求 B 释放会话） | auto-fork 不够用时；需要跨进程轮询与确认 |
| 技能召回 | 技能数量增长到「全量列名」明显挤占提示词预算时 |
| `UiProjection` | 有具体的渲染需求清单（图片、JSON 树、文件预览）而不是抽象想法 |
| 拆 `kern-core` crate | 需要编译期强制边界，而不是测试断言时 |
| 组件签名 | WIT manifest 增加 `sha256` 字段之后 |
