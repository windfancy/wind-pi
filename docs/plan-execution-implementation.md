# 计划驱动执行、量化验收与 goal 模式闭环 —— 实施方案

> 状态：**P0–P5 已实施、修复断链并通过端到端验证**（2026-12-11）。
> 关键修复：目标判据 `goal_criteria[].verdict` 现由 `GoalLoop::verify_criteria` 在判定前统一跑验收写入（此前恒为 None，goal 永远到不了 Achieved）；`analyze` 改为产出结构化 `criteria`（各带可执行 acceptance）；`parse_plan` 不携带 analysis，故 `GoalLoop` 保存 analysis 供 replan 重建判据；prose-only 判据快速报 Unreachable 而非空转。
> 验证：`cargo check/test --workspace --all-targets`、`cargo clippy --all-targets -- -D warnings`、`cargo build --release` 全绿；e2e 测试 `a_goal_run_reaches_achieved_end_to_end` 与 `verify_criteria_fills_objective_evidence_then_achieves` 证明 goal 真正走到 `Achieved`。
> 依据：对 `crates/base/src/plan.rs`、`crates/feat/src/planner.rs`、`crates/feat/src/agent/run.rs`、
> `crates/feat/src/{budget,reflect}.rs`、`crates/kern/src/ports/*`、`crates/base/src/session/*`、
> `src/assembly.rs`、`src/cli.rs`、`crates/ui/src/tui/mod.rs` 的代码审查。
> 阶段：**P0–P4** 实现「分析 → 分解 → 推进 → 验收」；**P5** 在其上补齐 goal 模式闭环（达成判定 + 反馈重规划 + 终止护栏）。
> 修订：**v2** 已并入 `docs/plan-execution-impact-audit.md` 的全部修正——port 收归 feat 层（kern/WIT 不动）、wind-down 禁 replan、无通道快速失败、事件接线、fork notice、turn 计数与取消响应。

## 0. 结论先行

当前实现是「**计划可见、推进靠模型自觉、没有验收、没有目标闭环**」：

- `Plan::start/complete/fail/block/resume/skip`（`plan.rs:170-229`）在整个仓库**只有单元测试调用**，生产代码无一处驱动。
- `assembly.rs:246` 与 `tui/mod.rs:1859` 只写一次 `PlanCreated`、读回后把 `outline()` 拼进 system prompt。
- `NodeKind::Check/Approval` 只是枚举标签，无任何分支执行；`result` 字段仅在 `render_plan`（`tui/mod.rs:1690`）里显示。
- 全仓库无 acceptance / criteria / 验收 / 阈值机制。`budget` 的轮数、`token` 估算、重复调用计数是**资源量化**，不是**任务完成度量化**。
- goal 模式的零件**已造好但未接线**：`PlannerPort::replan(previous, feedback)`（`kern/ports/planner.rs:13`，实现在 `host/wasm/faces.rs:703`、`plugin_assembly.rs:299`、示例 `samples/planner-plugin/src/lib.rs:38`）**零生产调用点**；`Plan::revision`（`plan.rs:110-111`，注释 "capped by the caller"）无人递增；`PlanReplaced` entry（`session/mod.rs:104`）与 `replace_plan()`（`manager.rs:492`）无人写入；`NodeStatus::Failed`（`plan.rs:33`）因 `fail()`（`:191-203`）只产生 `Ready`/`Skipped` 而成为死分支。

本方案把这些接缝接通：P0–P4 形成四步闭环「**分析目标 → 分解任务 → 逐步推进 → 量化验收**」；P5 再加两环「**达成判定 → 反馈重规划**」，成为真正的 goal 模式：**目标没达成就换方法重来，直到达成、判定不可达、或撞上预算上限**。

## 1. 目标、范围与原则

### 1.1 目标

1. **分析目标**：规划前先让模型产出结构化的「目标分析」（约束、完成定义、风险点），而不是直接切步骤。
2. **分解任务**：生成带**验收判据**的 DAG 计划；`check` 节点无判据则拒绝。
3. **逐步推进**：在 turn 边界由驱动器逐节点推进状态，并把「当前步骤」注入提示；状态以 session entry 为权威，可恢复。
4. **量化验收**：客观判据（命令退出码 / 产物检查 / 测试）真正执行，产出通过率、重试次数、完成率报告。
5. **goal 模式闭环**（P5）：以**完成定义**逐条判定目标是否达成；未达成时用「未过判据 + 证据 + 已尝试方法」反馈触发 `replan`，换方法重试；带不可达判定、重规划上限与预算护栏，防止空转与目标漂移。

### 1.2 非目标（本轮明确不做）

- 不做多 agent / 子任务并行：计划节点仍在同一 agent 内串行（与 `plan.rs:5-6` 的既有语义一致）。
- 不改 provider 协议、不改工具风险门、不改会话树/分叉/导入导出语义。
- 不引入外部程序或第三方进程来做验收；判据执行走项目自身的工具系统与端口（见 1.3）。
- 默认行为不变：`--planner static`（默认）时全流程不触发，零额外请求。
- goal 模式（P5）**不自动改写目标**：`replan` 只换方法，`objective` 保持用户原话，除非经 `Approval` 节点由人工批准——防目标漂移。

### 1.3 设计原则（对齐项目既有约定）

| 原则 | 落实方式 |
| --- | --- |
| 分层边界（`tests/architecture.rs`） | feat 层只依赖 base 的 `plan` 领域类型与 kern 端口；**不直接依赖 session**。状态读写经 feat 层 trait，由宿主桥接。 |
| 端口归属（**审计修正**） | `PlanDriverPort`/`VerifierPort` 是 **feat 层内部 trait**，不进 kern、不进 WIT、不动 12 face 列表——它们是宿主给 feat 的注入点，不是插件面。 kern 只依赖 `serde_json`（`crates/kern/Cargo.toml`），依赖方向 `base → kern` 单向，任何 kern 中出现 `Plan`/`Acceptance`/`VerifyEvidence` 都会造成循环依赖或违反 `tests/architecture.rs:171-213`。沿用 `budget_face`/`hook_registry` 的 `Arc<dyn ...>` 注入模式；goal 重规划直接复用**已有**的 `PlannerPort::replan`（kern 已有，含 WIT），不另造端口。 |
| entry 为权威 | 每次状态变化追加 `plan_node_changed` / `plan_verdict`，重放即可重建；`--resume` 恢复「第 3 步在跑」而非猜测。重规划复用现成的 `PlanReplaced`，goal 终态另加 `plan_goal_outcome`。 |
| 宿主通用、插件领域 | 宿主只做通用能力（执行命令、判退出码、读写文件、存 entry、发重规划请求）；「什么算通过」「什么算达成」写在计划的判据/完成定义里，属领域语义。 |
| 独立实现 | 验收执行复用内置 `bash` 工具与 `ToolRegistry`，不调用任何外部程序兜底。 |
| UI 双铁律 | 判据配置、达成状态、重规划次数显性化进 `/plan` 面板，用户点选即可查看/启用，无需手改配置文件。 |
| 闭环有界 | goal 模式必须同时具备 `max_revisions` 上限、无进展检测、全局预算护栏；无限重规划是缺陷不是特性。 |

## 2. 现状差距（代码证据）

| 环节 | 现状 | 证据 |
| --- | --- | --- |
| 分析目标 | 一次请求直接出 JSON，无分析阶段 | `planner.rs:41-67`、`SYSTEM_PROMPT:69-81` |
| 列出任务 | **已落地**：校验充分 | `planner.rs:104-152`（id/title/依赖/Kahn 查环） |
| 逐步推进 | 状态机空壳 | `plan.rs:170-229` 仅测试调用；`assembly.rs:246`、`tui/mod.rs:1859` 只写快照 |
| 量化验收 | 无 | 无 `NodeKind` 分支；`result` 仅展示于 `tui/mod.rs:1690`；无判据/阈值代码 |
| **达成判定** | **无**（节点跑完 != 目标达成；`Skipped` 被算作 settled） | `plan.rs:143,259`（`Done|Skipped` 均为 settled）、`status():241-282` |
| **反馈重规划** | **零件齐全、零调用** | `replan` 端口/实现见 §0；`revision` 无人改；`PlanReplaced` 无人写；`Failed` 死分支 |

## 3. 总体架构

```
用户目标
   │
   ├─(可选) 阶段1 analyze ──> ObjectiveAnalysis{约束, 完成定义, 风险点}
   │
   └─ 阶段2 decompose ──> Plan{nodes:[Step|Check|Approval], acceptance, goal_criteria}
                              │ 写入 PlanCreated entry + outline 注入 system prompt
                              ▼
        ┌──────────── turn 循环 (run.rs:110) ────────────┐
        │ 每轮开始: driver.begin_turn() → 注入"当前步骤" │
        │ ... 流式 → 工具 → 写回 ...                       │
        │ 每轮结束: driver.end_turn(turn_outcome)          │
        │   ├─ Step: 证据判定 → complete / fail (重试≤2)   │
        │   ├─ Check: 执行 acceptance → pass/fail          │
        │   └─ Approval: block → 人工裁决 → resume/skip    │
        └──────────────────────────────────────────────────┘
                              │ 每次状态变化 → plan_node_changed entry
                              ▼
                    PlanVerdict{完成率, 通过率, 重试数, 耗时, token}
                              │ plan_verdict entry
                              ▼
        ┌──────── goal 闭环 (P5, goal_loop.rs) ────────┐
        │ 逐条核对 GoalCriterion.verdict                │
        │   ├─ 全部通过 → GoalOutcome::Achieved → 结束  │
        │   ├─ 未达成 + 未撞上限 + 有进展                │
        │   │    → replan(反馈) → revision+1             │
        │   │    → PlanReplaced entry → 回到 turn 循环   │
        │   └─ 无进展 / 超上限 / 预算尽 / 需人工          │
        │        → GoalOutcome::{Unreachable,BudgetExhausted,NeedHuman} │
        └────────────────────────────────────────────────┘
                              │ plan_goal_outcome entry + /plan 面板
```

**新增组件（4 个，全部在 feat 层；kern/WIT 完全不动）**：
- `PlanDriver`（feat 层）：把 turn 结果映射成节点状态迁移，持有 `Arc<dyn PlanDriverPort>`（**feat 内部 trait，非 kern 端口**）。
- `Verifier`（feat 层）：执行 `Acceptance`，经注入的工具运行器，返回客观证据；`VerifierPort` 同样是 feat 内部 trait。
- `ObjectiveAnalyzer`（feat 层）：规划前的一次结构化分析请求。
- `GoalLoop`（feat 层，P5）：以完成定义判定达成；未达成则构造反馈调用 `PlannerPort::replan`（**复用 kern 已有的插件面**），管理 revision、无进展检测与终止条件。

## 4. 数据结构设计

### 4.1 验收判据（base 层，`plan.rs`）

```rust
/// 一个节点如何算"完成"——客观优先，模型自报兜底。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Acceptance {
    /// 执行命令，按退出码/输出判定。判据是通用能力，命令内容属领域。
    Command {
        command: String,
        #[serde(default = "default_exit")]
        expect_exit: i32,
        #[serde(default)]
        stdout_contains: Option<String>,
    },
    /// 产物存在性（可带最小字节数）。
    Artifact {
        path: String,
        #[serde(default)]
        min_bytes: Option<u64>,
    },
    /// 由后续 Check 节点或人工判定，本节点不自证。
    Deferred,
    /// 需人工确认（与 NodeKind::Approval 搭配）。
    Manual,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyEvidence {
    pub passed: bool,
    pub detail: String,
    pub exit_code: Option<i32>,
    pub elapsed_ms: u64,
}
```

`PlanNode` 增加（全部 `#[serde(default)]`，保证旧 entry 可重放）：
```rust
#[serde(default)]
pub acceptance: Option<Acceptance>,
#[serde(default)]
pub verdict: Option<VerifyEvidence>,
#[serde(default)]
pub started_at_ms: Option<u64>,
#[serde(default)]
pub finished_at_ms: Option<u64>,
```

`Plan` 增加 `analysis: Option<ObjectiveAnalysis>`（同样 default）：
```rust
pub struct ObjectiveAnalysis {
    pub restated: String,      // 复述目标
    pub constraints: Vec<String>,
    pub definition_of_done: Vec<String>,
    pub risks: Vec<String>,
}
```

### 4.2 注入 trait（feat 层内部，**不进 kern、不碰 WIT**）

> **审计修正**：原设计把这些 port 放进 `crates/kern/src/ports/`，但 `crates/kern/Cargo.toml` 只依赖 `serde_json`，依赖方向是 `base → kern`，kern 不能反向引用 `Plan`/`Acceptance`/`VerifyEvidence`（循环依赖 + 违反 `tests/architecture.rs:171-213`）。它们也不是给 WASM 组件用的插件面，因此**收归 feat 层内部 trait**，宿主在 `src/plugin_assembly.rs` 实现并注入。`kern` 与 `wit/plugin/*.wit` **完全不动**，12 个 face 的契约快照保持不变。

新文件 `crates/feat/src/plan_driver.rs`（trait 与实现同处 feat 层，领域类型来自已依赖的 `wind_pi_base`）：

```rust
/// 宿主实现并注入；feat 层只用契约，不知道 session 的具体实现。
pub trait PlanDriverPort: Send + Sync {
    /// 从权威来源（session）重建当前计划。
    fn snapshot(&self) -> Option<Result<Plan, String>>;
    /// 追加一个节点变更 entry；实现内部必须调用 take_fork_notice() 并经 listener 上报。
    fn record(&self, patch: NodePatch) -> Result<(), String>;
    /// 追加验收结论 entry。
    fn record_verdict(&self, verdict: PlanVerdict) -> Result<(), String>;
}

pub struct NodePatch {
    pub id: String,
    pub status: NodeStatus,
    pub attempt: u32,
    pub result: Option<String>,
    pub verdict: Option<VerifyEvidence>,
}
```

新文件 `crates/feat/src/verifier.rs`：

```rust
pub trait VerifierPort: Send + Sync {
    /// 执行判据；内置实现走 ToolRegistry 的 bash（经风险门）。
    fn verify(&self, acceptance: &Acceptance) -> impl Future<Output = Result<VerifyEvidence, String>> + Send;
}
```

> goal 重规划**不新增端口**，直接复用**已有的** `PlannerPort::replan(previous, feedback)`（`kern/ports/planner.rs:13`，内置实现在 `plugin_assembly.rs:299`）——这是唯一真正需要 kern/WIT 面参与的能力，且已经存在，无需改动契约。

### 4.3 验收结论与量化报告（base 层）

```rust
pub struct PlanVerdict {
    pub objective: String,
    pub total: usize,
    pub done: usize,
    pub skipped: usize,
    pub failed: usize,
    pub passed_checks: usize,
    pub total_checks: usize,
    pub total_attempts: u32,
    pub elapsed_ms: u64,
    pub tokens: u64,
}

impl PlanVerdict {
    pub fn completion_rate(&self) -> f64 { /* done+skipped / total */ }
    pub fn pass_rate(&self) -> f64 { /* passed_checks / total_checks */ }
}
```

### 4.4 goal 闭环数据结构（base 层，`plan.rs`，P5）

```rust
/// 从 ObjectiveAnalysis.definition_of_done 派生，每条完成定义绑定一个客观判据。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalCriterion {
    pub id: String,
    pub text: String,              // 完成定义原文
    pub acceptance: Acceptance,    // 如何客观验证这一条
    /// 是否为达成目标的必要条件。审计修正：Skipped 步骤上的必需判据一律视为未过，
    /// 避免"节点全 settled → PlanStatus::Done"与"目标未达成"自相矛盾。
    #[serde(default = "default_true")]
    pub is_required: bool,
    #[serde(default)]
    pub verdict: Option<VerifyEvidence>,
}

/// 交给 PlannerPort::replan 的结构化反馈（序列化成 feedback 字符串）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplanFeedback {
    pub objective: String,         // 固定为原始目标，不允许改
    pub revision: u32,
    pub unmet: Vec<String>,        // 未通过的 GoalCriterion.id
    pub evidence: Vec<VerifyEvidence>,
    pub tried: Vec<String>,        // 已尝试且失败的步骤原因
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalOutcome {
    Achieved,
    Unreachable { reason: String },      // 连续无进展
    BudgetExhausted { reason: String },  // revision / turn / token 上限
    NeedHuman { reason: String },        // 不可逆或目标需变更
}

/// GoalLoop 每轮结束后的决策。
#[derive(Debug, Clone, PartialEq)]
pub enum GoalDecision {
    Continue,
    Replan { feedback: ReplanFeedback },
    Finish { outcome: GoalOutcome },
}
```

`Plan` 增加（default 兼容旧 entry）：
```rust
#[serde(default)]
pub goal_criteria: Vec<GoalCriterion>,
```
`Plan::revision` 复用：每次 `replan` 成功后 `+= 1`，由 `SessionManager::replace_plan` 落 `PlanReplaced` entry（现有 `manager.rs:492` 已能持久化并重放，只需调用方递增）。

### 4.5 配置（`base/src/settings.rs`、`base/src/settings/spec.rs`）

- 新增 `planner_analyze: bool`（默认 `false`，保持兼容）：开启两阶段分析。
- 新增 `plan_verify: bool`（默认 `true`，仅 recursive 时有意义）：是否执行客观判据。
- 新增 `goal_enabled: bool`（默认 `false`）、`max_revisions: u32`（默认 `2`，`0` 表示禁用重规划）：P5 开关与上限。
- CLI：`--planner-analyze` / `--no-plan-verify` / `--goal` / `--max-revisions <n>`（`base/src/config.rs` 的 usage 与 parser）。
- settings key：`PLANNERS` 旁新增键；`config keys` 可见。
- 前置约束：`goal_enabled` 要求 `planner == Recursive` 且 `planner_analyze == true`（没有完成定义就无法判定达成）；不满足时给 warning 并降级为 P0–P4，不报错。

## 5. 逐文件改动清单

| 文件 | 动作 | 改动点 | 阶段 |
| --- | --- | --- | --- |
| `crates/base/src/plan.rs` | 修改 | 加 `Acceptance`、`VerifyEvidence`、`ObjectiveAnalysis`、`PlanVerdict`；`PlanNode`/`Plan` 加 default 字段；加 `Verdict` 状态与迁移；测试补向量 | P0 |
| `crates/base/src/plan.rs` | 修改 | 加 `GoalCriterion`、`ReplanFeedback`、`GoalOutcome`、`GoalDecision`；`Plan` 加 `goal_criteria`；补达成判定与重放兼容测试 | P5 |
| `crates/base/src/session/mod.rs` | 修改 | `EntryData` 加 `PlanAnalysis`、`PlanVerdict`；`format.rs` 补 type 映射 | P0/P4 |
| `crates/base/src/session/mod.rs` | 修改 | `EntryData` 加 `PlanGoalOutcome { outcome }`；`format.rs` 补 `"plan_goal_outcome"` | P5 |
| `crates/base/src/session/manager.rs` | 修改 | 加 `record_plan_analysis` / `record_verdict`；`plan()` 重放合并新字段；加 `plan_verdict()` | P0/P4 |
| `crates/base/src/session/manager.rs` | 修改 | 加 `record_goal_outcome`；`plan()` 重放合并 `goal_criteria` 与终态 | P5 |
| ~~`crates/kern/src/ports/plan.rs`~~ | **取消** | 原方案新增 kern port 会反向依赖 base（循环依赖 + 违反架构测试），已收归 feat 层；kern/WIT 不动 | — |
| `crates/feat/src/plan_driver.rs` | **新增** | `PlanDriverPort` trait + `PlanDriver`：`begin_turn`/`end_turn`，状态迁移与注入文本生成 | P1 |
| `crates/feat/src/verifier.rs` | **新增** | `VerifierPort` trait + `Verifier`：执行 `Acceptance`，产出 `VerifyEvidence` | P2 |
| `crates/feat/src/goal_loop.rs` | **新增** | `GoalLoop`：`evaluate`（达成判定）、`replan`（反馈重规划）、无进展检测、终态落盘 | P5 |
| `crates/feat/src/planner.rs` | 修改 | 加 `analyze()`；`validate` 拒绝无判据的 `check`；`PlannedNode` 接受 `acceptance`；`outline` 显示判据摘要 | P0/P3 |
| `crates/feat/src/planner.rs` | 修改 | 加 `replan()` 封装：调 `PlannerPort::replan` → `parse_plan`（objective 固定）；供 `GoalLoop` 调用 | P5 |
| `crates/feat/src/agent/mod.rs` | 修改 | `AgentConfig` 加 `plan_driver`、`verifier`、`goal_loop` 三个字段 | P1/P2/P5 |
| `crates/feat/src/agent/run.rs` | 修改 | 142 行注入"当前步骤"；365 行附近 `end_turn`；验收失败走 `fail`/重试；统计 token/耗时 | P1/P2 |
| `crates/feat/src/agent/run.rs` | 修改 | `AllDone` 分支先查 `wound_down`/`budget.tools_allowed()`（预算尽则不 replan、直接落终态），再交 `goal_loop.evaluate()`；replan 前显式推进 turn 计数，避免预算空转 | P5 |
| `crates/feat/src/agent/events.rs` | 修改 | 加 `PlanStepStart`/`PlanStepEnd`/`PlanVerdict`/`PlanReplanned`/`GoalOutcome` 事件 | P1/P4/P5 |
| `crates/feat/src/agent/listener.rs` | 修改 | 新增 `on_plan_step`/`on_plan_verdict`/`on_goal_outcome` 便利方法，并在 `on_event` 默认分派里接线（否则新事件被静默忽略） | P1/P4/P5 |
| `crates/feat/src/lib.rs` | 修改 | 导出新模块（含 `goal_loop`） | P1–P5 |
| `src/plugin_assembly.rs` | 修改 | 实现并装配 feat 层的 `PlanDriverPort`（桥接 SessionManager，写后查 `take_fork_notice` 上报）、`VerifierPort`（桥接 ToolRegistry）；`PlannerPort` 供 GoalLoop 复用 | P1/P2/P5 |
| `src/assembly.rs` | 修改 | 两阶段分析；把 port 注入 `AgentConfig`；构造 `GoalLoop`（注入 `PlannerPort`、`max_revisions`） | P3/P5 |
| `src/cli.rs` | 修改 | 3 处 `AgentConfig` 构造（217/381/546 行）补新字段；接入 verdict / goal outcome 输出 | P1–P5 |
| `crates/ui/src/tui/mod.rs` | 修改 | 1774 行 `AgentConfig` 补字段；`Action::ShowPlan` 扩展显示判据/证据/量化报告 | P1–P5 |
| `crates/ui/src/tui/mod.rs` | 修改 | `render_plan` 增加 goal 段：达成状态、revision/上限、未过判据；区分"步骤完成"与"目标达成"两种状态避免自相矛盾；`ChannelListener` override 新便利方法转 `RenderEvent` | P5 |
| `crates/ui/src/tui/app.rs` | 修改 | `PlanReplanned`/`GoalOutcome` 事件的渲染分支 | P5 |
| `crates/ui/src/channel.rs` | 修改 | json/rpc 事件转发新事件 | P1–P5 |
| `crates/base/src/config.rs` | 修改 | usage 文本 + parser 新开关（`--goal`、`--max-revisions`） | P5 |
| `crates/base/src/settings/spec.rs` | 修改 | 新 settings 键 | P5 |
| `docs/{architecture,sessions,configuration,cli,feature-inventory}.md` | 修改 | 文档同步（含 goal 模式说明） | P4/P5 |
| `tests/architecture.rs` | 修改 | 断言 plan_driver/verifier/goal_loop 不依赖 session 具体实现；kern 仍无业务类型（保持原检查即可，不新增 face） | P1/P5 |

## 6. 关键流程伪代码

### 6.1 turn 边界驱动（`run.rs`）

```rust
// 每轮开始，steering 注入之后（142 行附近）
if let Some(driver) = &config.plan_driver {
    // 审计修正：wind-down 轮不注入步骤——模型已无工具，不能给它做不到的任务
    if budget.tools_allowed() {
        driver.begin_turn(context, listener)?;   // start 当前节点 + 注入"当前步骤"提示
    }
}

// ... 原有流式/工具/写回逻辑不变 ...

// 每轮结束，TurnEnd 事件之后（365 行附近）
if let Some(driver) = &config.plan_driver {
    let outcome = TurnOutcome { turn, message: &message, tool_results: &turn_results, tokens: usage };
    match driver.end_turn(outcome)? {
        StepDone { id }   => { /* 继续下一轮 */ }
        CheckPassed { id } => { /* 继续 */ }
        CheckFailed { id } => { push_note(失败证据); /* fail→重试或 skip */ }
        NeedApproval { payload } => {
            // 审计修正：一次性/JSON/RPC 模式 approval=None、questions=None（cli.rs:223,225）
            // 无法等人工，必须以 NeedHuman 终态失败，不能 block 后永远不 resume
            if config.approval.is_none() && config.questions.is_none() {
                if let Some(goal) = &config.goal_loop {
                    goal.persist(GoalOutcome::NeedHuman { reason: "no approval/question channel".into() })?;
                }
                bail!("plan needs a human decision but no channel is attached");
            }
            block; /* TUI 等人工 */
        }
        AllDone { verdict } => {
            listener.on_event(AgentEvent::PlanVerdict { verdict });
            // 审计修正：预算已耗尽（wind-down）时禁止重规划，直接落终态
            let spent = !budget.tools_allowed();
            match config.goal_loop.as_ref().map(|g| g.evaluate(&verdict, spent)) {
                Some(GoalDecision::Finish { outcome }) => {
                    goal_loop.persist(outcome)?;
                    listener.on_event(AgentEvent::GoalOutcome { outcome });
                    return Ok(());
                }
                Some(GoalDecision::Replan { feedback }) => {
                    // 审计修正：replan 的 await 必须响应取消，否则 Esc 后仍多花一次请求
                    let new_plan = tokio::select! {
                        result = goal_loop.replan(feedback) => result?,
                        _ = config.cancel.cancelled() => bail!("aborted"),
                    };
                    // revision+1 + PlanReplaced；port 内部已处理 fork notice
                    driver.adopt(&new_plan, context, listener)?;   // 重新注入 outline
                    turn += 1;  // 显式推进：turn 预算跨 replan 累计，避免空转
                    continue;   // 回到 turn 循环；下一轮 :139 的 cancel 检查会生效
                }
                None | Some(GoalDecision::Continue) => return Ok(()), // 未启用 goal 模式
            }
        }
    }
}
```

> 审计修正清单（已体现在上）：① wind-down 轮不注入步骤；② 无审批通道时 `NeedHuman` 快速失败而非挂起；③ `evaluate` 接收预算耗尽标志，禁止空转 replan；④ replan await 监听 `cancel`；⑤ replan 前显式 `turn += 1`（预算跨 replan 累计，属预期语义）；⑥ driver 的每次 entry 写入由宿主 port 实现查 `take_fork_notice` 上报（`append_to_session` 同款模式，`tui/mod.rs:1706-1730`）。

### 6.2 验收执行（`verifier.rs`）

```rust
fn verify(&self, a: &Acceptance) -> Result<VerifyEvidence> {
    match a {
        Command { command, expect_exit, stdout_contains } => {
            let out = self.tool_runner.run_bash(command)?;  // 内置工具，非外部兜底
            let passed = out.exit_code == *expect_exit
                && stdout_contains.as_ref().map_or(true, |s| out.stdout.contains(s));
            VerifyEvidence { passed, exit_code: Some(out.exit_code), ... }
        }
        Artifact { path, min_bytes } => { /* 走通用 fs 能力 */ }
        Deferred | Manual => VerifyEvidence { passed: false /* 待定 */, ... },
    }
}
```

### 6.3 规划两阶段（`planner.rs`）

```rust
// analyze：一次请求输出 ObjectiveAnalysis（JSON，含完成定义）
// decompose：把 analysis + 原始 objective 交给现有 generate()
// 任何一步失败 → 降级到现有单阶段，或整体降级 static；绝不阻断 run
```

### 6.4 达成判定与反馈重规划（`goal_loop.rs`，P5）

```rust
fn evaluate(&self, verdict: &PlanVerdict, plan: &Plan, budget_spent: bool) -> GoalDecision {
    // 1. 达成判定：完成定义逐条客观判据全过才算达成（节点跑完不算）
    //    审计修正：Skipped 的步骤若挂载必须通过的判据，其 verdict 视为未过
    let unmet: Vec<_> = plan.goal_criteria.iter()
        .filter(|c| c.is_required && !c.verdict.as_ref().is_some_and(|v| v.passed))
        .map(|c| c.id.clone()).collect();
    if unmet.is_empty() {
        return GoalDecision::Finish { outcome: GoalOutcome::Achieved };
    }

    // 2. 终止护栏：上限 / 无进展 / 预算
    //    审计修正：wind-down 轮（budget_spent）绝不重规划——否则新计划无工具可用，空转
    if budget_spent {
        return GoalDecision::Finish { outcome: GoalOutcome::BudgetExhausted {
            reason: "turn/token budget spent; no replan in wind-down".into() } };
    }
    if plan.revision >= self.max_revisions {
        return GoalDecision::Finish { outcome: GoalOutcome::BudgetExhausted {
            reason: format!("revisions {} >= {}", plan.revision, self.max_revisions) } };
    }
    if self.no_progress(&unmet, plan.revision) {   // 连续两轮未过判据集合相同
        return GoalDecision::Finish { outcome: GoalOutcome::Unreachable {
            reason: "no progress across replans".into() } };
    }
    if self.budget_exhausted() {
        return GoalDecision::Finish { outcome: GoalOutcome::BudgetExhausted {
            reason: "turn/token budget spent".into() } };
    }

    // 3. 反馈重规划：结构化反馈，objective 固定
    GoalDecision::Replan { feedback: ReplanFeedback {
        objective: plan.objective.clone(),          // 目标固定，只换方法
        revision: plan.revision,
        unmet,
        evidence: plan.goal_criteria.iter().filter_map(|c| c.verdict.clone()).collect(),
        tried: plan.nodes.iter().filter_map(|n| n.result.clone()).collect(),
    }}
}

async fn replan(&self, fb: ReplanFeedback) -> Result<Plan> {
    let text = self.planner.replan(&self.previous_text, &fb.to_string()).await?;
    let mut plan = parse_plan(&text, &fb.objective)?;   // 复用现有严格校验
    plan.revision = fb.revision + 1;
    plan.goal_criteria = self.derive_criteria(&plan)?;  // 从完成定义重建判据
    self.driver.replace_plan(&plan, "goal not satisfied")?;  // PlanReplaced entry
    self.previous_text = text;
    Ok(plan)
}
```

### 6.5 终止条件一览

| 条件 | GoalOutcome | 后续 |
| --- | --- | --- |
| 全部 `GoalCriterion` 判据通过 | `Achieved` | 落 `plan_goal_outcome`，结束 |
| 连续两轮未过判据集合相同 | `Unreachable` | 落终态 + 部分完成报告，结束 |
| `revision >= max_revisions` 或 turn/token 预算尽 | `BudgetExhausted` | 落终态 + 已完成清单，结束 |
| 不可逆操作或目标本身需改 | `NeedHuman` | `Approval` 节点 block，人工裁决后 `resume`/`skip` |

## 7. 测试策略

- **纯领域测试**（`plan.rs`）：新增状态迁移向量；旧 entry 无新字段时重放结果一致（兼容测试）。
- **规划校验测试**（`planner.rs`）：
  - `check` 节点无 `acceptance` → 拒绝；
  - `acceptance` 中命令含 shell 元字符 → 转义/拒绝策略；
  - 两阶段输出合并后节点仍满足 DAG 约束；
  - `replan` 返回的 objective 与原目标不一致 → 强制改回（目标固定测试）。
- **驱动测试**（新 `plan_driver_tests`）：用 `FakePlanDriverPort` 记录 patch，断言：
  - Step 完成 → `complete`；失败两次 → `Skipped`（沿用 `plan.rs:191-203` 语义）；
  - Check 判据 pass/fail 分别落 `verdict`；
  - `begin_turn` 注入的提示含当前步骤 id 与判据摘要。
- **验收测试**（新 `verifier_tests`）：用 `ScriptedToolRunner`（假退出码/输出），不依赖真实外部程序；覆盖退出码、stdout 包含、产物大小、超时。判据命令若命中高风险档必须被风险门拒绝（不因 goal 自动执行而绕过 gate）。
- **事件接线测试**（审计新增）：`FakeListener` 断言 `on_plan_step`/`on_plan_verdict`/`on_goal_outcome` 被 `on_event` 默认分派调用；TUI `TestBackend` 断言这些事件渲染进转写。防止新事件静默丢失。
- **分叉写入测试**（审计新增）：模拟 `take_fork_notice` 有值，断言 `PlanDriverPort` 实现经 listener 上报 Notice 且写进当前会话，而非静默写入分叉会话。
- **goal 闭环测试**（新 `goal_loop_tests`，P5）：用 `ScriptedProvider` + `FakePlanDriverPort`：
  - 全部判据通过 → `Achieved`，且不调用 `replan`；
  - 一条判据失败 → `Replan`，feedback 含该判据 id、证据、objective 未变；
  - `revision` 递增且 `PlanReplaced` entry 写入；
  - 连续两轮 `unmet` 集合相同 → `Unreachable`，`replan` 调用次数被上限截断；
  - 达到 `max_revisions` → `BudgetExhausted`；
  - wind-down 轮触发 `AllDone` → 直接结束，不再 `replan`（与 budget 交互）。
- **端到端**（`tests/` 新套件）：`ScriptedProvider` 脚本化「规划回复 + 若干 turn 回复 + 验收命令 + 两轮 replan」，断言最终 `GoalOutcome`、`PlanVerdict` 数值与 entry 序列（含 `PlanReplaced`）。
- **架构测试**（`tests/architecture.rs`）：feat 层不引用 `crate::session`/`SessionManager`；只用 base 领域类型与 kern 已有端口。kern 的 12 face 契约快照保持原样（`contract_snapshot.rs` 不需改动）。
- **回归**：`cargo test`、`cargo clippy --all-targets -- -D warnings` 三条口径全绿。

## 8. 分阶段顺序与验收标准

| 阶段 | 交付物 | 验证 | 完成标准 |
| --- | --- | --- | --- |
| **P0 数据底座** | 4.1/4.3 的数据结构、entry variant、重放兼容 | `cargo test -p wind-pi-base` | 旧 entry 重放不变；新字段 round-trip 通过 |
| **P1 推进执行器** | `PlanDriverPort`（feat 内部 trait）+ `PlanDriver` + `run.rs` 边界接入 + 注入提示 + listener 便利方法 + fork notice 上报 | feat 层测试 + 架构测试 + 事件接线测试 | 状态机在生产路径被真正调用；新事件在 TUI 可见；`--planner static` 行为零变化 |
| **P2 客观验收** | `VerifierPort` + `Verifier` + check 节点判据执行 | verifier 脚本化测试 + e2e | check 节点按退出码/产物判定；失败可追溯证据 |
| **P3 分析阶段** | `analyze()` + 配置开关 + 降级 | planner 测试 | 分析失败降级不阻断；完成定义进入计划 |
| **P4 量化与界面** | `PlanVerdict` 落盘 + `/plan` 面板 + 文档 | e2e + TUI TestBackend 断言 | 完成率/通过率可见；`/plan` 无需手改配置 |
| **P5 goal 闭环** | `GoalLoop` + 达成判定 + `replan` 接线 + 终态护栏 + `/plan` goal 段 | goal_loop 测试 + 两轮 replan 的 e2e | 判据全过才 `Achieved`；无进展/超上限正确落终态；revision 与 `PlanReplaced` 一致；objective 不被改写 |

每阶段独立可验证、可单独回退；P1 是价值拐点（接通"逐步推进"），P2 是验收拐点，**P5 是 goal 模式拐点**（接通"未达成即换方法重来"）。P5 依赖 P0/P2/P3/P4（需要完成定义、客观判据、量化报告），不依赖 P1 的内部实现细节。

## 9. 风险、取舍与未决问题

1. **模型自报不可靠**：Step 节点靠模型声明"完成"会被骗。对策：**判据客观化**——关键步骤后紧跟 Check 节点，用命令/产物判定；Step 自报只作为推进信号，不作为验收结论。此限制需在文档明示。
2. **恢复时的驱动器状态**：`--resume` 后 `Running` 节点被 `demote_running()` 打回 `Ready`（`manager.rs:468`），驱动器需据此重跑当前步，不能假设已完成。P5 还需确保重规划后的新 plan 在重放时覆盖旧 plan（依赖 `PlanReplaced` 的既有重放逻辑，`manager.rs:444`）。
3. **与压缩/分叉的交互**：压缩只保留近期消息，但计划 entry 在会话树上，需确认 `align_cut`（`compaction.rs`）不截断计划 entry；分叉后 `plan()` 只重放当前分支，符合预期。goal 的 revision 与终态同样按分支重建。
4. **成本**：两阶段分析 + 每轮注入步骤提示 + 每次 replan 一次额外请求，token 开销显著。默认关闭 analyze 与 goal；注入文本控制在 ~200 token；`max_revisions` 默认 2。
5. **验收命令安全**：判据命令走既有风险门（`--allow-risk`），高危命令仍需审批；不得绕过 gate。goal 自动重规划**不得**自动批准高危操作——`Approval` 节点必须落 `NeedHuman`。**审计补充**：一次性/json/rpc 模式的 `approval=None`、`questions=None`（`cli.rs:223,225`），此时 `NeedHuman` 无法等人工裁决，必须快速失败并落 `NeedHuman` 终态，不能 block 后永久挂起。
6. **类型归属（已定案，原建议作废）**：`Acceptance`/`VerifyEvidence`/`PlanVerdict` 留在 **base**（领域类型，与 `Plan` 同处）；`PlanDriverPort`/`VerifierPort` 收归 **feat 内部 trait**，宿主实现。**不进 kern、不碰 WIT**——kern 只依赖 `serde_json`（`crates/kern/Cargo.toml`），依赖方向是 `base → kern`，反向引用会造成循环依赖并违反 `tests/architecture.rs:171-213`。goal 重规划复用已有的 `PlannerPort::replan`，12 个 face 的契约快照保持不变。
7. **goal 模式空转**（P5 特有）：最大风险是无限 replan。必须同时启用 `max_revisions` 上限与「无进展检测」——二者缺一不可。无进展判定口径见 §10。
8. **目标漂移**（P5 特有）：模型可能在 replan 时偷改 objective 以迁就失败。对策：`replan()` 内强制把 `objective` 改回原始值；确需改目标时走 `NeedHuman` 人工批准。
9. **达成误判**（P5 特有）：节点全 `done/skipped` 时 `Plan::status()`（`:241-282`）返回 `Done`，但 `Skipped` 可能掩盖未验证的判据。对策：达成判定**只看** `GoalCriterion.verdict`，不看节点状态；`Skipped` 的必需判据（`is_required=true`）一律视为未过，`/plan` 面板区分"步骤完成"与"目标达成"两层状态。
10. **wind-down 与 replan 冲突**（审计新增）：预算耗尽时 `run.rs:301` 会强制结束，但 `AllDone` 分支若仍 replan，新计划无工具可用，变成反复重规划却跑不动。对策：`evaluate()` 接收 `budget_spent` 标志，为 true 直接落 `BudgetExhausted`；wind-down 轮不注入步骤提示。
11. **多实例分叉写入**（审计新增）：`PlanDriverPort` 每次写 entry 后必须调用 `take_fork_notice()` 并经 listener 上报（`append_to_session` 同款，`tui/mod.rs:1706-1730`），否则会话被分叉后计划状态写进新会话而界面仍显示旧会话。装配时确保 driver 与 TUI 持有同一个 `Arc<StdMutex<SessionManager>>`（参照 `assembly.rs:156-159` 的 store 共享）。

> 以上 1–11 的完整代码证据与触发推演见配套文档 `docs/plan-execution-impact-audit.md`。

## 10. 需你拍板的决策点

1. 验收判据的**可信度策略**：是否强制「每个 Step 后必须有 Check 节点」？（强：最可靠但计划变长；弱：灵活但可能被模型自报蒙混）
2. 两阶段分析是否**默认开启**？（方案默认关闭以兼容；goal 模式要求开启）
3. `Acceptance::Command` 是否需要**白名单/审批**与超时上限？（涉及安全边界）
4. 量化报告**落在哪里**：仅 session entry，还是同时导出 `reports/<日期>/` 文件？
5. goal 模式是否**默认开启**？（方案默认关闭；开启需 `recursive + analyze`）
6. **无进展判定口径**：判据 id 集合完全相同即判无进展（宽松、更早停止），还是连证据文本也未变化才判（严格、可能多耗一轮）？建议前者。
7. `max_revisions` 默认值（建议 2）与「达到上限后」的行为：直接 `BudgetExhausted` 收尾，还是先请求人工（`NeedHuman`）再决定？
8. goal 判定 `Unreachable` 时是否自动开一条新会话分支保留现场（便于复盘），还是仅在终态 entry 里记录？（当前会话树已支持 fork，可作选项）
