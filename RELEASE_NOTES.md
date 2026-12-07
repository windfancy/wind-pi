# wind-pi 0.1.0

首个公开版本：用 Rust 写的极简编码智能体，单二进制、无运行时依赖。

## 内容

- 流式 agent loop，工具调用与结果一一对应；同批工具并发，同文件写操作串行化。
- 工具：`read`、`write`、`edit`、`bash`、`powershell`（Windows）、`grep`、`find`、`ls`。
- Provider：OpenAI 兼容、Anthropic Messages、Google Generative AI、Amazon Bedrock Converse。
- 会话：JSONL v3 树、自动保存、继续/恢复/分支/导入导出、压缩与分支摘要。
- TUI：Markdown/diff 渲染、多行编辑、补全、滚动、主题、会话选择器、设置面板、`Ctrl+G` 外部编辑器（`$VISUAL` / `$EDITOR`）。
- 接口：text、`--mode json`、`--mode rpc`；下游关闭管道不会 panic。
- 凭据：`api_key_command`，Key 被端点拒绝时自动重跑一次命令并重试该请求。
- WASM 组件工具：WIT `windtoolkit:wt@1.0.0`（未改动），`host.call` 提供 HTTP/TCP/DNS/存储，Scope 与风险审批；三层边界见 `docs/boundaries.md`。

## 安装

解压 zip，把 `wind-pi.exe` 放到 PATH 中即可，无运行时依赖。

## 验证

```text
cargo clippy --all-targets -- -D warnings
cargo test
```
