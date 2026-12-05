# 路线图与差距

## 已实现

### 内核

- 流式 agent loop：文本/thinking/tool call 事件、并行工具、取消、长度截断保护。
- 消息模型对齐 pi：content blocks、`toolResult` 角色、usage、camelCase serde。
- UTF-8 跨网络分块解码；SSE/事件流空闲超时；429/5xx 重试一次。
- 统一 `AgentEvent`，TUI/JSON/RPC 共用。

### Provider

- OpenAI Chat Completions 兼容（DeepSeek reasoning、字段降级重试）。
- Anthropic Messages（tool use/result、thinking budget）。
- Google Generative AI（functionCall、thinkingBudget）。
- Amazon Bedrock Converse（SigV4、AWS event stream）。

### 工具

- `read`（文本/图片、offset/limit、截断提示）、`write`（原子写）、`edit`（唯一匹配、空白容错、BOM/CRLF、unified diff）、`bash`（流式捕获、超时、进程树）、`powershell`（Windows）、`grep`/`find`/`ls`。
- 工具过滤（`--tools` + glob、`--exclude-tools`、`--no-tools`、`--no-builtin-tools`）；同批并发；文件锁。
- `ask_question`（TUI 面板；非交互模式立即返回错误结果）。
- steering / follow-up 队列（TUI：Enter / Alt+Enter / Alt+Up；RPC：`steer` / `follow_up`）。

### 资源、扩展与信任

- skills、prompt templates、主题 JSON、`keybindings.json`；`/reload` 重新扫描。
- 运行时控制：`/tools on|off`、`/components`、`/mcp reload`、`/trust on|off`、`/cd`、`/theme <path>`。
- MCP stdio 客户端：`tools/list` 自动注册，工具名 `mcp__<server>__<tool>`。
- 项目信任：`--approve` / `--no-approve` / `/trust`，未信任时跳过项目 settings、MCP、组件与 skills。
- 模型目录手写在 `src/providers.rs`（国内 11 家预设）；单价按 USD 字段留空，需要时在 `models.json` 覆盖。

### 会话与配置

- JSONL 树（v3）、自动保存、恢复、fork/import/export/clone、名称、选择器（过滤/重命名/删除）。
- 压缩（摘要 entry、自动 + `/compact`）、分支摘要（`/tree-summary`）、`/tree` checkout。
- `/share`（GitHub gist）。
- 分层配置（全局/项目）、环境变量/命令行覆盖、模型目录、`auth` 子命令、主题。
- TUI：Markdown/diff 渲染、多行编辑器、补全、键盘滚动、终端原生选择复制、设置面板。

### 接口

- text、`--mode json`（JSONL 事件 + `message_update` 增量）、`--mode rpc`（并发 prompt、abort/steer/follow_up）。
- 一次性 `!command`、`@path`、图片附件。

## 与 pi 的差距

| 能力 | pi | wind-pi | 优先级 |
| --- | --- | --- | --- |
| OAuth 登录（Copilot/Codex 等） | 有 | 无 | 高 |
| WASM/TS 扩展系统 | TS 进程内 | WASM 组件 + host.call + TUI 审批已支持 | 高 |
| MCP 服务器 | 有 | stdio 客户端，工具自动注册 | 完成 |
| 项目信任（trust） | 有 | 有（settings/MCP/组件/skills） | 完成 |
| 图片剪贴板粘贴/终端内渲染 | 有 | 仅 `@图片` 与 read 图片 | 中 |
| TUI markdown/diff | 有 | 有（基础） | — |
| TUI 主题/鼠标 | 有 | 主题有；不捕获鼠标（键盘滚动） | — |
| 多行编辑器/补全 | 有 | 有（基础） | — |
| 会话选择器搜索/重命名/删除 | 有 | 有 | — |
| `/tree` 交互式树导航 | 有 | 有（过滤/移动/checkout） | 完成 |
| 分支摘要 | 有 | 有（/tree-summary） | — |
| 压缩 compact-and-retry | 有 | 有（溢出后压缩一次并重试） | 完成 |
| JSON 事件 delta（message_update） | 有 | 有（text/thinking delta） | 完成 |
| RPC 运行中 abort | 有 | 有（后台任务 + abort/steer/follow_up） | 完成 |
| TypeScript SDK | 有 | 无 | 低 |
| 成本/计费统计 | 有 | 本地按目录单价估算（`/session`、footer） | 完成 |
| Skills / prompt templates / themes 包 | 有 | 文件格式兼容 pi，无 npm 包管理 | 部分 |
| 命令行参数面 | 60+ | 核心子集 | 中 |

## 建议顺序

1. **TUI 增强**：图片协议与剪贴板、交互式 `/tree`、输入历史、语法高亮。
2. **WASM 扩展**：从工具扩到 commands 与 hooks。
3. **Provider**：Azure、Vertex、Copilot 等更多兼容端点。
4. **图片剪贴板**：`arboard` 读图片 → PNG → user 消息。
5. **MCP**：HTTP 传输、资源与提示模板、`/mcp` 管理命令。
6. **TUI 增强**：图片协议、会话选择器排序、输入历史、语法高亮。
7. **工程**：拆 crate、provider wire 测试矩阵、TUI 快照测试。

## 已知限制

- OAuth 与 TypeScript 扩展不实现（定位不同）；WASM 组件支持网络/存储与 TUI 审批。
- Bedrock 缺少端到端集成测试（SigV4/event stream 有单元测试）。
- RPC 同一时间只能运行一个 prompt（并发提示会返回错误）。
- 图片：无剪贴板粘贴、无终端内图片渲染。

- 费用只做本地估算，没有跨会话汇总与预算上限。
- `/share` 只支持 secret gist，没有 Radius。
- `/tree` 已支持交互式导航（过滤/移动/checkout）；checkout 的 leaf 写入 header `leafId` 并在重启时恢复。
- JSON 模式不输出 tool call 参数增量（`toolcall_delta`）。
