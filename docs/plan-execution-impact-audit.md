# P0–P5 改动影响审计

> 目的：在实施前回答「新编码会不会对其他部分引起不可预知的问题」。
> 方法：逐文件回顾现有代码（分层、端口契约、事件、会话、并发、配置），对每个改动点找依赖方/契约测试/共享状态，推演连锁反应。
> 结论：**有几处确定的编译期正确性问题，以及几处需要显式处理的运行期副作用**。全部在下面列出，且都可在编码阶段消除。未发现会导致架构级返工的问题。

## 0. 全局判断

好消息：项目有三道强约束会在**编译期**抓住绝大多数"改漏了"的错误，因此"不可预知"被大幅压缩：

- `tests/contract_snapshot.rs`：kern 端口与 WIT 接口方法集必须一致（12 个 face）。
- `tests/architecture.rs`：分层 import 检查（session 不引用 tui/cli、agent 只用工具契约、kern 无 IO/业务模块）。
- Rust 穷举 match：`event_json`（`src/cli.rs:704-745`）、`AgentListener::on_event`（`crates/feat/src/agent/listener.rs:13-26`）、`branch_summary`（`manager.rs:696-731`）都是对枚举的穷举，新增变体漏补即编译失败。

坏消息：编译期能抓"结构漏补"，抓不到"语义副作用"。下面 7 条里，只有 1 条是编译期错误，其余 6 条是编译能过、但行为出错的隐患——这才是真正需要警惕的部分。

## 1. 致命：kern 端口不能放 base 的领域类型

- **证据**：`crates/kern/Cargo.toml` 只依赖 `serde_json`，且 `tests/architecture.rs:171-213` 禁止 kern 出现业务模块引用。依赖方向是 `base → kern`（`base/Cargo.toml` 依赖 kern），**反向不成立**。
- **冲突点**：方案 §4.2 写 `PlanDriverPort::snapshot() -> Option<Result<Plan, String>>`，`NodePatch` 含 `VerifyEvidence`；二者都在 `base`。方案 §4.2 的注释还建议"把 `Acceptance` 上移到 kern"——这会让 kern 反向依赖 base，形成循环依赖或违反架构测试。
- **后果**：编译直接失败（循环依赖），或架构测试红。
- **修正（必须改方案）**：
  - kern 端口只收**纯数据 record**（String / serde_json::Value / 原始类型），不出现 `Plan`/`Acceptance`/`VerifyEvidence`。
  - 具体：`snapshot() -> Option<Result<serde_json::Value, String>>`（宿主提供 JSON 版 plan）；`NodePatch` 改成扁平 record（id/status/attempt/result/verdict_json: String）；`VerifierPort` 移出 kern，直接作为 feat 层trait。
  - 或更彻底：`PlanDriverPort`/`VerifierPort` 都不进 kern，作为 feat 层的注入 trait（`Arc<dyn ...>` 已在 feat 内部定义），宿主在 `src/plugin_assembly.rs` 实现。这样完全不碰 kern，也就无需改 WIT/契约快照。
  - **推荐后者**（feat 层 trait），因为这两个 port 不是插件面（无需给 WASM 组件用），塞进 kern 只会凭空触发契约约束。

## 2. 高：契约快照测试只对"插件面"端口生效

- **证据**：`tests/contract_snapshot.rs:14-27` 的 `FACES` 是写死的 12 个 face 列表；新增端口若不在列表里，快照测试不管它。但反过来，如果误把新 port 放进 `wit/plugin/*.wit` 而忘记加进 `FACES`，测试也不会发现——不过也不会运行时出错，只是没有插件化能力。
- **风险**：方案里"端口可替换"的承诺若依赖新增 WIT 接口，就要同时改 4 处（WIT、`FACES`、kern 端口、宿主 face 实现），任一处漏改虽不编译失败，但插件面行为不一致。
- **修正**：明确 `PlanDriverPort`/`VerifierPort` 是**内部 trait，不是插件 face**，不碰 WIT。保持 12 face 不变，避免整条契约链被动。

## 3. 高：`AllDone` 分支与预算 wind-down 的语义冲突

- **证据**：`run.rs:118-138` 的 `Action::Stop => break Ok(())`；wind-down 轮 `tools_allowed = !wound_down`，最后一轮无工具（`run.rs:145-157`），且 `if !budget.tools_allowed()` 分支直接 `return Ok(())`（`run.rs:301`）。
- **冲突点**：方案 §6.1 把 goal 判定接在 `AllDone` 上，但 `AllDone` 可能来自 wind-down 后的自然结束——此时 `budget_face` 若存在，`tools_allowed=false` 已强制结束。若在 `AllDone` 里触发 replan，新计划要求工具，但预算已耗尽，`max_turns` 会让下一轮立刻 `Stop`，形成"重规划了却跑不动"的死状态（用户看到反复 replan 但无进展）。
- **后果**：goal 模式在预算耗尽时行为不确定——可能空转 replan 若干次后才落终态，甚至绕过 wind-down 的收尾保证。
- **修正**：
  - `GoalDecision::Replan` 必须检查 `wound_down`（或 `budget.tools_allowed()`），为 false 时直接落 `BudgetExhausted`，不重规划。
  - wind-down 轮不注入 plan 步骤（`begin_turn` 跳过），避免向模型提出它无法用工具完成的任务。

## 4. 高：PlanDriver 每轮写 entry 与跨进程会话冲突

- **证据**：`manager.rs:476-489` 的 `start_plan`/`record_plan_node` 经 `append` 写会话；`assembly.rs:421-464` 的 `open_shared_session` 处理多实例接管/分叉；`tui/mod.rs:1706-1730` 的 `append_to_session` 已处理 fork notice。
- **冲突点**：方案让 PlanDriver 每轮写 `plan_node_changed`，但 `run.rs` 循环里**没有 session 引用**（`AgentContext` 只有 messages，`agent/mod.rs:27-29`），所以 driver 必须经 port 拿到 session。若 port 实现只调 `record_plan_node` 而不检查 `take_fork_notice()`，多实例下会话被分叉后，计划状态会写进新会话而界面仍显示旧会话，用户收到不一致的 `/plan`。
- **后果**：多开场景下目标状态"看似完成"实则写到分叉会话；并发写还会放大 `#4` 的锁竞争。
- **修正**：
  - port 实现里每次 `record` 后调用 `take_fork_notice()` 并经 listener 发 `Notice`（复用 `append_to_session` 的模式）。
  - 明确 driver 持有的 session 与 TUI 持有的 session 是同一个 `Arc<StdMutex<SessionManager>>`（装配时注入同一实例，见 `assembly.rs:156-159` 的 store 共享模式）。

## 5. 中：新增 `AgentEvent` 变体的双刃剑

- **证据**：`events.rs:8-37` 是穷举枚举；`listener.rs:13-26` 的 `on_event` 默认分派对 `AgentStart|MessageStart|AgentEnd` 显式忽略；`src/cli.rs:704-745` 的 `event_json` 穷举转 JSON。
- **风险**：
  - 编译期：`on_event` 与 `event_json` 都会因漏补新变体编译失败——这是**保护**，但要记得补。
  - 运行期静默：`on_event` 默认分派对未映射变体是**静默忽略**。若 TUI 的 `ChannelListener` 只 override 便利方法（`on_text_delta` 等，见 `tui/mod.rs:2178-2221`），则 `PlanVerdict`/`GoalOutcome` 不会显示，除非显式给 `AgentListener` 加便利方法并在 `on_event` 里分派。
  - json/rpc 模式：`event_json` 补了新 type 即可对外输出，但下游消费方（外部脚本）可能不认识新 type——属兼容边界，文档注明即可。
- **修正**：给 `AgentListener` 新增 `on_plan_step`/`on_plan_verdict`/`on_goal_outcome` 便利方法，在 `on_event` 默认分派里接线；TUI 的 `ChannelListener` override 这些方法转 `RenderEvent`。

## 6. 中：goal 判定依赖的"完成定义"与"节点完成"语义不一致

- **证据**：`plan.rs:143,259` 把 `Done|Skipped` 都算 settled，`status():241-282` 据此算 `PlanStatus::Done`。
- **冲突点**：方案 §6.4 用 `goal_criteria` 的判据判定达成，但节点 `Skipped`（失败重试耗尽，`plan.rs:191-203`）时其验收判据可能从未执行。若 `Skipped` 被算作 settled，会出现"节点全 settled → 旧 `PlanStatus::Done`"但"判据未全过 → goal 判定未达成"的双重结论，`/plan` 面板与 goal 终态自相矛盾。
- **后果**：用户看到计划显示"完成"但 goal 显示"未达成"，信任崩塌。
- **修正**：
  - `/plan` 面板区分两层：`PlanStatus`（节点层）与 `GoalOutcome`（目标层），文案明确"步骤已完成 ≠ 目标已达成"。
  - `Skipped` 的步骤若挂载必须通过的 `GoalCriterion`，判据一律视为未过（§9 已提及，需在实现里强制）。

## 7. 中：replan 重开 turn 循环时的计数与取消状态

- **证据**：`run.rs:110-378` 的循环里 `turn` 单调递增，`cancel` 是 `CancellationToken`（`agent/mod.rs:49`）；`Action::Stop => break Ok(())`（`:137`）。
- **冲突点**：方案 §6.1 用 `continue` 回到 turn 循环顶部实现 replan，但：
  - `turn` 不重置，而 `budget.check(turn)` 用的是累计值——replan 后留给新计划的轮数比首次少，符合"预算全局"意图，但需在文档说清，否则误以为是 bug。
  - `cancel` 若已被触发，`continue` 后下一轮 `:139` 的 `if config.cancel.is_cancelled() { bail!("aborted") }` 会立刻中止——这是正确行为，但要确保 replan 的 await（`planner.replan`）本身响应取消，否则 Esc 后仍会多花一次模型请求。
- **修正**：`replan()` 的 await 包在 `tokio::select!` 里监听 `cancel`；文档注明 turn 预算跨 replan 累计。

## 8. 低：持久化格式兼容（已基本安全，需守住）

- **证据**：`settings.rs:59-60` 的 `Settings` 带 `#[serde(default)]`；`plan.rs` 的 `PlanNode`/`Plan` 新字段方案已要求 `#[serde(default)]`；`session/mod.rs:58-108` 的 `EntryData` 是 `#[serde(tag="type")]`。
- **判断**：旧 config.json 缺新键 → default 兜底，安全；旧会话缺新字段 → default 兜底，`plan()` 重放不炸；新增 entry variant 不影响旧条目反序列化。
- **守住的点**：
  - `PlanNode`/`Plan` 的每个新字段**必须** `#[serde(default)]`，否则旧会话 `--resume` 直接反序列化失败。
  - 新增 entry variant 不要改已有 variant 的字段顺序/类型（会破坏 `#[serde(tag)]` 的线格式）。
  - `format.rs:344,372-380` 的 match 要补新 variant（编译期会强制）。

## 9. 实施前必须做的三件事（把风险关进笼子）

1. **改方案 §4.2**：把两个 port 收归 feat 层内部 trait， kern 与 WIT 完全不动（消除 #1/#2）。
2. **在 §6.1 伪代码加两道闸**：`AllDone` 分支先检查 `wound_down`/`budget.tools_allowed()`（消除 #3）；replan await 监听 cancel（消除 #7）。
3. **补一层 listener**：`AgentListener` 加便利方法 + `ChannelListener` override，TUI 才看得到 goal 事件（消除 #5）。

其余 #4/#6/#8 在实现时按上文对应修正即可。全部处理完后，这套改动的影响面是**可控且局部的**——不会波及 provider、工具门、WASM 组件或会话树的核心语义。
