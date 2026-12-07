# wind-pi 0.2.0

首个打 tag 的版本（0.1.0 只作为开发期版本号存在过）。用 Rust 写的极简编码智能体：
单二进制、无运行时依赖、启动不联网。

## 这一版的重点

- **会话存储可插**：`SessionStore` 端口，默认 SQLite（`<session_dir>/sessions.db`），
  `--store jsonl` 保留一文件一会话。多实例靠版本号 CAS 而不是文件锁：撞版本时
  自动分叉到对方叶并提示，不会阻塞、不会覆盖别人的分支。`/instances` 列出最近
  5 分钟内写过库的进程。旧 JSONL 目录用 `wind-pi sessions import` 迁移（幂等）。
- **风险门一致**：此前只有 WASM 组件看 `--allow-risk`，`bash`/`write`/`edit` 与
  MCP 工具完全绕过。现在内置、组件、MCP 三类工具在同一个 `Gate` 判定。
  默认 `--allow-risk medium` 下行为不变；`--allow-risk low` 才拦写操作与命令执行。
- **环有反思**：流中断但有内容时续写，输出被截断且无工具调用时请求更短的答案，
  同一工具调用重复两次时提示「没有进展」。每种纠正每轮最多一次，`--reflector none`
  恢复旧行为。
- **计划可持久化**：`plan_created` / `plan_node_changed` / `plan_replaced` 三种
  session entry，重放即重建，`--resume` 能恢复「第 3 步在等审批」。`--planner
  recursive` 用一次请求生成计划并注入；`/plan` 展示。
- **组件更快更能改**：编译产物按内容 SHA-256 缓存，7 个组件从 3.0 秒降到 0.24 秒；
  `--watch-components` 在 TUI 里热重载组件（默认关闭）。
- **装配集中**：工具/组件/MCP/provider 的构建只在 `src/assembly.rs`，
  注册表按名字索引并对声明做缓存，分层由 `tests/architecture.rs` 守着。

## 兼容性

- 会话格式升到 v4（新增计划条目）。旧会话可以直接打开：没有计划条目就是「没有计划」。
- 默认会话后端从 JSONL 改为 SQLite。首次在仍有 JSONL 的目录启动会提示迁移。
- `--allow-risk low` 的语义变了：现在真的会拦住 `bash` / `write` / `edit`。
- 新增 `--store`、`--reflector`、`--planner`、`--watch-components` 与对应 settings 键。

## 安装

解压 zip，把 `wind-pi.exe` 放进 PATH，无运行时依赖。

## 验证

```text
cargo clippy --all-targets -- -D warnings
cargo test
```

`--mode json` 与 `--mode rpc` 的行为、退出码、JSON 行格式没有变化。
