# wind-pi 0.3.0

计划不再只是「可审阅的指引」——这一版把它接成了一个闭环：**以目标为终点，而不是以计划跑完为终点**。

## 这一版的重点

- **goal 模式**：`/goal`（或启动时 `--goal`）。先用一次分析把目标变成「完成定义」，
  再拆成带依赖的步骤；执行时由 `PlanDriver` 在 turn 边界推进节点，检查点用**可执行的
  验收**（命令退出码、产物存在）核验；全部跑完后 `GoalLoop` 逐条核对完成定义，
  未达成则带着「哪些判据没过、试过什么」重新规划，最多 `max_revisions` 轮。
  - **只认客观证据**：模型声称完成不算数，判据必须是命令或产物；只有文字、无法验收
    的判据会直接报「不可达」，不空转。
  - **`/goal` 一步到位**：开启时自动设为 `recursive` 规划并打开分析；
    `/goal status` 看状态，`/goal off` 退回普通模式。
  - 一次性模式（无审批通道）不启用 goal，避免「需要人工裁决却无人裁决」时挂起。

- **`--planner-analyze`**：分解之前先分析目标，产出目标、约束、风险与完成定义。

- **计划驱动的持久化**：新增 `plan_analysis` / `plan_verdict` / `plan_goal_outcome`
  三类 session entry 与节点 verdict 增量，重放即重建；`/plan` 展示量化结论
  （完成率、检查通过率）。

- **显性化的配置**：`goal_enabled` / `planner_analyze` / `max_revisions` 进 settings，
  与 `--goal` / `--planner-analyze` / `--max-revisions` 同名同义。

## 兼容性

- 会话格式向后兼容：新 entry 带 `serde(default)`，旧会话可直接打开重放。
- 未开启 goal 时行为与 0.2.0 一致；`--planner recursive` 仍可用。
- `--mode json` / `--mode rpc` 的行格式与退出码不变。

## 安装

解压 zip，把 `wind-pi.exe` 放进 PATH，无运行时依赖。

## 验证

```text
cargo clippy --all-targets -- -D warnings
cargo test --workspace --all-targets
cargo build --release
```

端到端测试 `a_goal_run_reaches_achieved_end_to_end` 断言 goal 真正走到 `Achieved`
（而非仅编译通过）；`goal_contract.rs` 守着分析与判据的 JSON 契约。

---

上一版（0.2.0）的重点见 [CHANGELOG.md](CHANGELOG.md)。
