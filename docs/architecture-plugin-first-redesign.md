---
AIGC:
  Label: '1'
  ContentProducer: '中移九天人工智能科技（北京）有限公司'
  ProduceID: '490bd981-d8bf-4493-a6a1-69020a9ea1b4'
  ReservedCode1: '1.0'
  ContentPropagator: '中移九天人工智能科技（北京）有限公司'
  PropagateID: '449970a3-c338-41a3-87b7-e1dc579a96d6'
  ReservedCode2: ''
---
# wind-pi 插件优先架构重构设计：极简核心 + 一切皆插接

> 版本：v1.0（设计稿，不含代码改动）
> 目标项目：`D:\code\wind-pi`（Rust 2024，v0.1.0）
> 理念依据：DeepSeek Harness（dsh）「一切皆插接」——统一接口约定、Registry 注册制、配置驱动组合、事件总线解耦、插件即一等公民（本机一手拆解见 `windPenAgent/docs/*`、`windpencilbot/docs/UI层设计对比与功能显性化报告.md`）
> **约束（用户明确）**：
> 1. **agent 是一个人**：单 agent 环，规划/执行/反思内聚在一个人格环内；**不做子代理、不做多智能体、不做黑板协作**。
> 2. **插件从工具面放开到全能力面**：工具、规划策略、反思策略、技能、UI 投影、存储、provider、UI 通道皆可插拔。
> 3. **不考虑 Node.js 生态**：明确排除 TS/jiti/JS 插件；热插拔载体仅 **WASM 组件** 与 **外部进程（stdio JSON-RPC）** 两种。
> 4. **极简核心**：核心 = 环 + 契约 + 注册表 + 总线 + 红线，不含任何业务实现。
> 5. **在现有基础上改进**：不推倒重来，保留 agent loop、tools、wasm、session、ai 等既有实现的工程质量，重构「装配方式」而非「实现逻辑」。

---

## 1. 一句话架构

```
极简核心（kern：AgentLoop + 契约 + Registry + EventBus + ScopeGuard/ApprovalHub + 状态机）
        │ 只认识接口，不认识任何实现
        ▼
Registry 按配置装配（TOML/JSON）
        │
        ├─ 内置组件（编译绑定，默认注册，可配置禁用）
        ├─ WASM 组件（wasmtime 沙箱，目录监听热插拔）——工具/技能/策略面
        └─ 进程组件（stdio JSON-RPC，语言无关热插拔）——工具/技能/策略面
```

- **核心零业务**：`kern` 不 import 任何具体工具/提供方/技能实现；新增能力 = 新增组件 + 注册，核心一行不改。
- **插拔在运行时**：组件目录 `components/` 由 watcher 监听，用户放入/删除/升级组件即生效，不重启、不重编核心。

---

## 2. 设计原则（对照 dsh 架构纪律）

| # | 原则 | 说明 | 违反后果示例 |
| --- | --- | --- | --- |
| R1 | **核心不做业务** | kern 层只有环/契约/注册表/总线/红线；工具、技能、策略、UI 投影全部在外 | 核心依赖具体工具 → 加新能力要重编核心 |
| R2 | **接口在核心，实现在外** | 一切能力用 trait 表达，组件只依赖接口 | 组件 import 具体实现 → 无法替换 |
| R3 | **装配在配置，源码不写死** | `components.toml` 声明启用/参数/风险；`cli.rs` 只读配置装配 | 硬编码装配 → 插件机制失效 |
| R4 | **故障隔离** | 组件 trap/崩溃不影响主循环；实例池重建、进程重启 | 插件崩溃 → 主进程崩 |
| R5 | **红线硬化** | ScopeGuard 在宿主侧强制（任何来源不可绕行）；审批走 ApprovalHub | 依赖 LLM 自觉 → 越权 |
| R6 | **软指引与硬强制分离** | 技能/知识只注入决策上下文，不改变核心 fail-closed | 技能改写安全逻辑 |

---

## 3. 四层分层与现有模块归属

### 3.1 分层模型

```
┌─ 界面层 ui ──────────────────────────────────────────┐
│  tui（ratatui）· text/json/rpc 输出 · （远期 web）    │  ← 薄，只消费事件与汇入指令
├─ 功能层 feat ────────────────────────────────────────┤
│  单 agent 角色策略包（如渗透策略、代码助手策略）        │  ← Planner/Reflector/Skill 组件的按领域组合
├─ 基础能力层 base ────────────────────────────────────┤
│  tools（内置工具）· ai（provider）· session/存储        │
│  skills · wasm（插件运行时）· proc（进程插件宿主）      │  ← 全部是「内置组件」，经 Registry 注册
├─ 内核层 kern ────────────────────────────────────────┤
│  AgentLoop(单环) · 契约(trait) · Registry · EventBus  │
│  ScopeGuard · ApprovalHub · 七态状态机 · 审计 span    │  ← 极简核心，零业务
└──────────────────────────────────────────────────────┘
```

### 3.2 现有 `src/` 模块 → 新四层映射（改造落点）

| 现有模块 | 现状职责 | 归属层 | 改造动作 |
| --- | --- | --- | --- |
| `src/agent/run.rs` | agent loop（流式/工具/回填） | **内核** | 抽成 `kern-loop`：注入 Planner/Reflector 策略槽 + 七态状态机 |
| `src/agent/{events,listener}.rs` | 事件契约 | **内核** | 升级为 EventBus 发布主题（保留 `AgentEvent` 兼容） |
| `src/tools/*` | 内置工具 | **基础能力** | 包装为内置 `Tool` 组件，默认注册，可配置禁用 |
| `src/wasm/*` | WASM 插件运行时 | **基础能力** | 保留，扩展为通用组件宿主（工具+技能+策略面） |
| `src/ai/*` | provider（openai/anthropic/google/bedrock） | **基础能力** | 包装为 `Provider` 组件，Registry 注册、配置切换 |
| `src/session.rs` | JSONL 会话树 | **基础能力** | 包装为 `Store` 组件默认实现（接口外置） |
| `src/compaction.rs` | 上下文压缩 | **基础能力** | 保留逻辑，接入 Reflect 的复生路径（compact-and-retry） |
| `src/prompt.rs` | 系统提示词组装 | **基础能力/内核** | 拆出「上下文组装器」（AGENTS/技能注入），供 planner 用 |
| `src/settings.rs` | 分层配置 | **基础能力** | 扩展支持组件配置段（components 声明） |
| `src/cli.rs` | 装配 + 分发 | **界面层薄入口** | 变为「读配置 → Registry::assemble → 启动」，删除硬编码装配 |
| `src/tui/*` | TUI | **界面层** | 消费 `presentation` 投影 + 事件 |
| `src/main.rs` | 入口 | **界面层** | 不变 |

> **改造原则**：先建立 kern 契约 + 适配层，把现有实现「平移注册」为内置组件——**行为零变化**（回归测试保护），再逐面开放热插拔。

---

## 4. 极简核心（kern）定义

### 4.1 kern-core 契约清单（trait 面）

核心只依赖以下接口（`kern-core`），具体实现全部在 Base 层：

```rust
// 一切能力的最小形态
pub trait Component: Send + Sync + 'static {
    fn id(&self) -> &str;                 // 同 kind 内全局唯一，如 "read" / "static-planner"
    fn kind(&self) -> ComponentKind;
    fn version(&self) -> &str;            // 语义化版本，热插拔替换依据
    fn description(&self) -> String;      // 组件清单展示
    fn status(&self) -> ComponentStatus;  // Loaded/Failed/Disabled/Obsolescent
    fn as_any(&self) -> &dyn std::any::Any; // 供 downcast 回具体类型
}

// 可插拔能力面（一个 kind = 一个插接面）
pub enum ComponentKind {
    Tool,        // 工具（已有：内置 + WASM）
    Provider,    // LLM 供应商（已有：openai/anthropic/google/bedrock）
    Planner,     // 规划策略（新：static/recursive/…）
    Reflector,   // 反思策略（新：rule/…）
    Skill,       // 技能包（新：SKILL.md 检索注入）
    Store,       // 存储后端（现有：JSONL 会话树；可换 sqlite）
    UiProjection,// UI 投影（新：工具的结果展示形态）
    UiChannel,   // 界面通道（现有：tui / json / rpc）
}

// 注册表：一切皆插接的统一点
pub struct Registry { /* HashMap<(ComponentKind, String), Arc<dyn Component>> */ }
impl Registry {
    pub fn register(&mut self, comp: Arc<dyn Component>) -> Result<(), RegistryError>; // 同 kind+id 重复返回 Err
    pub fn resolve(&self, kind: ComponentKind, id: &str) -> Option<Arc<dyn Component>>;
    pub fn list(&self, kind: ComponentKind) -> Vec<ComponentInfo>;
    pub fn assemble_from(config: &ComponentsConfig) -> Result<Registry, AssemblyError>; // 配置驱动装配
    pub fn deregister(&mut self, kind: ComponentKind, id: &str) -> Result<(), RegistryError>; // 热卸载
}

// 事件总线：组件间解耦（tokio broadcast）
pub trait Bus: Clone {
    fn publish(&self, event: AggregatedEvent); // SessionStarted/ToolCalled/ResultObserved/TurnDone/ApprovalRequested/Error/ComponentChanged
    fn subscribe(&self) -> Receiver<AggregatedEvent>;
}

// 环的输入输出契约
pub trait ToolExecutor: Send + Sync {          // 工具执行（kern 只管契约）
    async fn execute(&self, ctx: &ExecContext) -> ToolResult;
}
pub trait Planner: Send + Sync + Component {   // 规划策略槽
    async fn plan(&self, objective: &Objective, ctx: &PlanningContext) -> Result<Plan, PlanError>;
    async fn replan(&self, plan: &Plan, feedback: &ReplanFeedback) -> Result<Plan, PlanError>;
}
pub trait Reflector: Send + Sync + Component { // 反思策略槽
    fn reflect(&self, plan: &Plan, task: &Task, obs: &Observation) -> ReflectDecision;
                                                // Accept / Retry{attempt,adjust} / Abandon / Replan
}
```

### 4.2 kern-loop：单 agent 环（T/A/O/R）

```rust
pub struct AgentLoop {
    planner:   Arc<dyn Planner>,
    executor:  Arc<ToolExecutorDyn>,   // 内部按 Tool 组件注册表分发
    reflector: Arc<dyn Reflector>,
    bus:       Bus,
    guard:     Arc<ScopeGuard>,
    approval:  Arc<ApprovalHub>,
    store:     Arc<dyn Store>,
}
pub async fn run(&mut self, objective: Objective) -> LoopOutcome;
```

- **单环**：无子代理、无黑板；同一个人格依次完成 Think→Act→Observe→Reflect。
- **策略即插槽**：`static-planner`（单步=现有行为）、`recursive-planner`（任务 DAG + HITL）是可替换组件；`rule-reflector`（四路决策）是可替换组件。
- **七态状态机**：`created → queued → running → paused ↕ done` / `→ blocked(审批) → queued` / `→ failed → queued(重试)|abandoned`——状态序列持久化到 session（断点续跑）。
- **失败自愈矩阵**（内置 rule-reflector 实现）：确定性错误→修正参数限次重试（attempt 递增，防死循环）；Length 截断→缩小预算重发；上下文溢出→compact-and-retry；计划失效→Replan(feedback)。

### 4.3 红线（保留并提升为内核职责）

- `ScopeGuard`：从 `wasm::scope` 提升为 `kern-core` 契约，**工具、WASM 组件、进程组件统一过闸**（回环默认放行、`--allow-host/--allow-private/--allow-any`）。
- `ApprovalHub`：TUI `ApprovalHandle` 抽象为 Hub，接入 Planner 的 `human_approval` 节点与高风险工具调用；`blocked` 状态由此驱动。

---

## 5. 插件热插拔机制（运行时）

### 5.1 两种插件形态（不依赖 Node.js）

| 形态 | 运行时 | 适用面 | 安全模型 | 现状 |
| --- | --- | --- | --- | --- |
| **WASM 组件** | wasmtime 44（已有） | 工具 / 技能辅助 / 策略逻辑 | fuel + epoch deadline + 内存上限 + host.call 能力白名单 + Scope | 已有完整宿主，**扩展面**即可 |
| **外部进程** | stdio JSON-RPC（新） | 工具 / 技能 / 策略（语言无关） | 子进程生命周期 + 输出配额 + 超时 + Scope 过闸 | 需新增（类似 MCP client 无 node 依赖） |

### 5.2 组件清单（manifest）

统一元数据，两种形态共用：

```toml
[component]
id = "vuln-scan"          # 同 kind 内唯一
kind = "tool"             # tool | provider | planner | reflector | skill | store | ui_projection | ui_channel
version = "1.2.0"
entry = "wasm/scan.wasm"  # 或 ["proc", "python scan.py"]（stdio JSON-RPC）
permissions = ["net:connect", "fs:read:project"]   # 能力白名单（宿主侧强制）
risk = "low"              # none/low/medium/high/critical，进 --allow-risk 门禁
```

### 5.3 目录监听与装配刷新（watcher）

```
components/
├── <id>/            # 一个插件一个目录
│   ├── component.toml   # 清单（如上）
│   ├── wasm/*.wasm / run.*（进程入口）
│   └── assets/          # 技能包 assets 等
├── skills/           # 技能包（纯 SKILL.md 数据，无代码）
└── components.toml   # 全局装配声明（可选，覆盖/禁用）
```

- `notify` crate 监听 `components/`：新增/删除/版本变化 → **增量装配**：
  - 新目录 → `validate(manifest, permissions) → register → init`；
  - 版本升级 → 标 `Obsolescent`，无活跃引用后替换（热升级不停服）；
  - 删除 → `stop → deregister`，集群工具清单即时变化，Provider 的 tools 列表下一轮携带新集合。
- 工具面热插拔**即时有效**；策略/UI 投影面热插拔在**下一轮循环**采用（`agent/run.rs` 轮询 Registry 变更版本号，低成本实现）。
- 启动装载与运行装载分离：启动先加载内置组件（秒级），WASM/进程组件**异步后台装载**——解决现有 5 秒启动延迟。

### 5.4 WASM 扩展为通用组件宿主（现有 `src/wasm/` 改造）

现有 `WasmTool` 只实现 `Tool` trait（工具面）。扩展：

- 组件 **manifest 声明 `kind`**：`tool` / `skill-helper` / `planner` / `reflector` 均可由 WASM 组件实现：
  - `tool`：现有路径（`core.tools()` 声明 → `WasmTool`）；
  - `planner`/`reflector`：组件导出对应接口函数（策略面开放，组件内可用 `host.call` 访问宿主能力）；
  - 实例池（无状态组件最多 4 实例、session/store/kv 组件 1 实例）、trap 重建、fuel/epoch、`detail→presentation` 全部保留复用。
- 组件 **data 目录**（`<component-data>/<id>/raw|kv|kb|audit.jsonl`）保留为技能/策略组件的持久化面。

### 5.5 新进程组件宿主（`src/proc/`）

```rust
pub struct ProcComponent { /* 子进程 + stdio JSON-RPC */ }
// 协议：单行 JSON 请求 {id, method, args} / 响应 {id, ok, summary, detail, presentation}
// 生命周期：spawn → validate(manifest语法/入口存在) → handshake → ping 保活（idle-close）→ terminate(tree)
```

- 面向「已有 Python/Go/PowerShell 脚本生态」快速接入；语言无关，无 node 依赖。
- 安全：`kill_on_drop` 进程树清理（复用 `tools/bash.rs` 的进程树方案）、输出配额、超时；Scope/风险与内置工具同一门禁。
- 工具面先落地，策略面（`planner` 省外进程跑 python）后续。

---

## 6. 插件放开到其他方面的具体设计

### 6.1 工具面（已有 → 统一为 Tool 组件）
内置 9 工具 + WASM 组件工具 + 进程组件工具全部成为 `ComponentKind::Tool` 组件；`--tools/--exclude-tools/--no-tools` 过滤逻辑不变（作用于组件清单）。

### 6.2 规划面（新）
- `static-planner`（内置，默认）：单步规划 = **现有行为**（无规划阶段，模型直接 tool-call 循环）——保证升级默认不改变行为。
- `recursive-planner`（内置可选）：目标 → plan.json（任务 DAG `{id,type,dep,tool_hint,human_approval}`）→ HITL 审批 → 断点续跑。
- 第三方 planner：WASM 组件 / 进程组件声明 `kind="planner"` 注册；`--planner <id>` 或配置切换。

### 6.3 反思面（新）
- `rule-reflector`（内置，四路决策 + 失败自愈矩阵）。
- 第三方 reflector：`kind="reflector"` 注册；`--reflector <id>` 切换。

### 6.4 技能面（新）
- `skills/` 目录纯数据包（`SKILL.md` + procedures/ + references/ + assets/），注册为 `Skill` 组件；
- `build_system_prompt` 改为「上下文组装器」：AGENTS.md + 命中的技能（召回 1-3 个，渐进披露注入）；技能声明的 risk 进 `--allow-risk` 门禁（软指引与硬强制分离）。

### 6.5 UI 投影面（新）
- `UiProjection` 组件：声明 `{kind, id} → presentation 渲染规则`（diff/JSON 树/文件预览/终端）；工具/插件输出带 `presentation` 字段，TUI 按规则渲染。
- 现有 TUI「工具调用统一文本行」→ 按投影渲染结构化卡片（edit diff 着色、JSON 键值树、文件打开动作）；`detail` 保持落盘/审计。

### 6.6 存储面（新，远期）
- `Store` 组件接口：`load_session/save_entry/list_sessions/...`
- 内置 `jsonl-store`（现有 session.rs 平移注册）；远期可换 `sqlite-store`/`sled`，配置一行切换。

### 6.7 provider 面（已有 → 统一组件化）
- `AnyProvider` 枚举 → `Provider` 组件桶；openai/anthropic/google/bedrock 分别注册；`--provider` / base-url 推断逻辑保留为「默认 Provider 选择器」组件。

### 6.8 UI 通道面（已有 → 组件化）
- `UiChannel` 组件：`tui` / `json` / `rpc` 各自注册；事件经 `Bus` 派发到当前通道；远期加 `web`（axum，可选依赖，不引入 node 生态）。

---

## 7. 配置样例（components.toml）

```toml
[core]
planner = "recursive-planner"     # 默认 static-planner
reflector = "rule-reflector"

[components.tool]
builtin = ["read","write","edit","bash","grep","find","ls"]  # 内置默认全开
exclude = []                      # --exclude-tools 同义

[components.wasm]
dirs = ["./components-wasm"]      # 与现有 --components 兼容
allow_risk = "medium"

[components.proc]
dirs = ["./components-proc"]

[components.skill]
dirs = ["./skills"]

[store]
driver = "jsonl"                  # 远期可换 sqlite
```

CLI 保持向后兼容：现有 `--components/--allow-risk/--tools/--exclude-tools` 继续有效，映射到上述配置。

---

## 8. 实施路线（在现有基础上逐步改造，每步可回归）

### M0（保真重构，行为零变化）
1. 建立 `src/kern/`：`Component`/`ComponentKind`/`Registry`/`Bus`/`ScopeGuard`/`ApprovalHub` 契约 + 单测；
2. 现有 `ToolRegistry` 重构为 `Registry` 工具桶；内置工具注册为 `Tool` 组件（`assemble_from` 从 TOML 读默认装配）；
3. `cli.rs` 变为「读配置 → 装配 → 启动」，删除硬编码装配；`cargo test` 全绿证明行为不变。

### M1（面开放）
4. `Provider` 组件桶（AnyProvider → 注册制）；
5. `Planner`/`Reflector` 策略槽 + `static-planner`（默认等价现状）+ `rule-reflector`（四路决策 + compact-and-retry/Length 重试/失败重试）；
6. 七态状态机 + plan.json（recursive-planner 可选开启）。

### M2（热插拔）
7. watcher（notify）+ 增量装配/热升级/热卸载；WASM 扩展 kind 支持（tool/planner/reflector/skill-helper）；
8. `src/proc/` 进程组件宿主（stdio JSON-RPC）；
9. 异步后台装载（解决 5 秒启动）。

### M3（全能力面）
10. `Skill` 组件 + 提示词组装器（AGENTS + 技能渐进披露）；
11. `UiProjection` 组件 + TUI 结构化卡片；
12. `Store` 组件接口（jsonl 平移注册）+ `UiChannel` 组件化（tui/json/rpc）。

> 每个里程碑都以「`cargo test` + `cargo clippy` 零告警 + 冒烟」为出口，先平移后开放，避免改造期行为漂移。

---

## 9. 验证与验收

| 验收项 | 方法 |
| --- | --- |
| 核心零业务 | `cargo tree` / 模块依赖检查：`kern` 无 `base-*`、`feat-*` 依赖 |
| 加能力不改核心 | 新增一个 WASM 工具 + 一个进程工具，`cli.rs`/`kern` 零改动 |
| 热插拔 | 运行中放入/删除组件目录，工具清单变化且旧调用不受影响 |
| 行为保持 | M0 结束后 `cargo test` 全绿（186+ 单测不变） |
| 单 agent 约束 | 代码中无 sub-agent/黑board；Planner/Reflector 是策略组件而非独立环 |
| 无 node.js | 依赖树无 node/npm/ts/jiti；插件仅 WASM + 进程两种形态 |

---

*本设计基于 wind-pi 现有代码（src/ 全量阅读）+ dsh 一手拆解（windPenAgent/docs/project-plan.md、插件开发规范.md、windpencilbot/docs/UI层设计对比与功能显性化报告.md）。仅设计，未改动代码。*

> MobileWork AI生成

---

## 10. Linux 内核/微内核理念借鉴调优（在原计划基础上的增量）

> 借鉴姿势先摆正：**不照搬微内核**（进程级隔离、消息重排、内核级调度对单进程 Rust 应用是负债不是资产）；取两样东西——**Linux 宏内核 + LKM 模块系统的运维纪律**（依赖解析/版本校验/热卸载/用户可见性/签名）与**微内核的机制与策略分离**。下面每条都是原 1–9 章缺的具体闭环。

### 10.1 调优清单（按价值排序）

| # | 借鉴来源 | 调优内容 | 原计划薄弱点（被补上） | 代码落点 | 里程碑 |
| --- | --- | --- | --- | --- | --- |
| T1 | 微内核「机制/策略分离」+ Linux 调度策略外置（EEVDF/sched_ext） | **执行预算策略化**：新增 `Budget` 组件（单轮工具次数上限、并发上限、上下文预算、总时长、Length 截断后的预算缩减），kern-loop 只调「预算原语」（当前额度/扣减/超限中断），预算算法可插拔 | 现在 `--max-turns`/token 预算硬在 CLI 参数，参数即策略、策略即代码 | `src/kern/` 新增 `budget.rs`（trait Budget + 原语）；`rule-budget` 内置组件 | M1 |
| T2 | 微内核「IPC 为核心通信」 | **组件间协作消息层**：`Channel`（request/response 消息，携带 caller=组件身份 + 权限上下文），组件可声明服务端点，宿主统一 Scope 审计每条消息；配**背压 + 每组件消息配额（cgroup 配额思想）+ 响应超时** | 现在两插件无法互调（只能靠 agent 中继），EventBus 只有单向广播 | `src/kern/channel.rs`；WASM host.call 与 proc JSON-RPC 统一走该层 | M2 |
| T3 | LKM depmod/modprobe 依赖解析 | **依赖图与反依赖热卸载**：manifest 增 `depends_on: [kind:id]`；装配时拓扑排序 + **循环依赖检测**；热卸载查引用计数，被引用则拒绝或级联停（`rmmod -r` 语义）；热升级先满足依赖再替换 | 现在无依赖概念，热升级可能拆掉被引用能力 | `registry.rs` 加依赖图 + `unregister` 引用检查 | M2 |
| T4 | Linux vermagic/契约版本校验 | **契约版本兼容**：manifest 增 `api_version`（如 `wt:1.0.0`）；装载时校验「组件要求的契约 ≤ 宿主提供」，不匹配拒绝装载并报**结构化错误方言 `ContractMismatch`** | 现在 WASM 无 API 版本概念，升级组件可能静默破坏 | loader 校验阶段 + `ToolError::ContractMismatch` | M1 |
| T5 | sysfs/udev 用户可见性 | **组件视图 + uevent 状态事件**：`Registry::dump()` 输出全部组件（id/kind/version/status/依赖/权限）；TUI 加 `/components` Tab（即 C7「状态皆可见」落地）；`ComponentChanged(loaded/upgraded/failed/removed)` 事件全订阅广播 | 现在插件装载/失败对用户不可见，只能查日志 | `tui/components_tab.rs`；Bus 新增事件类型 | M2 |
| T6 | 微内核最小信任基（TCB）+ Linux ring 分级 | **环分级**：ring0 = `kern`（AgentLoop/Registry/ScopeGuard/ApprovalHub/Channel/沙箱边界，**独立 crate、固定编译、不可运行期加载**）；ring1 = 内置组件；ring2 = 第三方插件。权限按 ring 分级：ring2 默认白名单更严、需显式 enable。`cargo tree` 断言 kern 零业务依赖（TCB 可审计） | 现在 kern 只是模块目录，无物理边界，插件改动就能触及「红线区」 | Cargo workspace 拆 `kern-core` crate；manifest 加 `ring` 字段 | M3 |
| T7 | Linux module signature | **组件完整性校验**：装载时校验 manifest + 二进制 SHA-256，可选签名验证；被篡改组件拒绝装载 | 现在 components/ 目录被改写无感知，静默投毒 | loader 校验阶段（sha256 强制、签名可选开关） | M3 |
| T8 | devicetree compatible 能力匹配 | **能力语义检索**：组件声明 `capabilities: []`（如 `shell_exec/net_scan/mail_read`）；Registry 增 `resolve_by_capability(kind, cap)`；内置工具打 tags | 现在只能按 kind+id 直取，语义检索缺口（未来声明式提示词/按能力组装的底座） | `registry.rs` 检索 API + 内置工具 tags | M3 |

### 10.2 明确不做（防止过度设计，守住单进程收益）

- **不做进程级微内核**：不把每个插件跑独立进程当作隔离手段——WASM 沙箱已是隔离边界，进程仅是语言载体（T2 消息层 + 配额已给足够保护）；主进程单进程模型收益远大于拆分复杂度。
- **不做内核级消息重排/优先级调度**：agent 环本身是串行协商者，「配额 + 超时 + 审批」已覆盖滥用场景，引入内核调度器是负债。
- **不做 host 侧运行期加载内核代码**：LKM 是宏内核模块，此处「内核」= ring0 kern；kern 固定编译、不可热载——安全上等同可信 TCB，也规避 Rust 无稳定 ABI 的坑（WASM 组件负责「运行期变能力」）。
- 保留既有裁定：单 agent（无子代理/黑板）、无 node.js 生态、插件仅 WASM + 进程两种形态、Scope/风险 gate fail-closed。

### 10.3 对里程碑的增补

| 里程碑 | 原计划 | 本版增补 |
| --- | --- | --- |
| M1 | Registry + 三层分离 + 反思 | **+T1 Budget 预算策略化、+T4 api_version 契约校验** |
| M2 | 热插拔（watcher）+ proc 宿主 | **+T2 组件消息层 Channel、+T3 依赖图与反依赖热卸载、+T5 组件视图 /components Tab + uevent 事件** |
| M3 | 技能/投影/存储/通道 | **+T6 ring 分级（kern-core 独立 crate）、+T7 组件签名校验、+T8 能力语义检索** |

### 10.4 验收增补（并入第 9 章验收表）

| 验收项 | 验证方法 |
| --- | --- |
| 循环依赖拒绝 | 两个组件互相 `depends_on` → `Registry::assemble` 返回 Err |
| 反依赖热卸载 | 删掉被引用的组件 → 拒绝卸载或级联停用；`cargo test` 单测 |
| 契约不兼容拒载 | 组件 `api_version=0.9` 装到宿主 `1.0` → 拒载并报 `ContractMismatch` |
| 预算策略可换 | 换一种 `Budget` 组件，`kern-loop` 零改动、行为随策略变化 |
| 组件刷消息被配额拦截 | 某组件超配额发布 → Channel 背压丢弃 + `ComponentThrottled` 事件 |
| kern 零业务依赖（TCB） | `cargo tree -p kern-core` 断言无 `base-*/feat-*` 依赖 |
| 组件视图即时反映插拔 | 运行中增删组件目录，TUI `/components` Tab 与 uevent 事件同步更新 |
| 篡改拒载 | 修改组件二进制后装载 → SHA-256 校验失败拒载 |

*本增补在 `architecture-plugin-first-redesign.md` v1.0 基础上提出，未改动代码；采纳后更新至 v1.1。*

> MobileWork AI生成
