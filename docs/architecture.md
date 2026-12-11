# 架构

## 分层

```
                 ┌──────────────────────────────┐
                 │  main.rs / cli.rs            │
                 │  参数、配置、会话、模式分派   │
                 └──────┬───────────┬───────────┘
                        │           │
              ┌─────────▼──┐   ┌────▼─────────────┐
              │ TUI        │   │ text / json / rpc │
              │ (ratatui)  │   │ 一次性与协议接口   │
              └─────┬──────┘   └────┬─────────────┘
                    │               │
                    └───────┬───────┘
                            │  AgentListener / AgentEvent
                    ┌───────▼────────┐
                    │ agent/run.rs   │  工具调度、事件、压缩检查
                    └───┬────────┬───┘
                        │        │
             ┌──────────▼──┐  ┌──▼────────────┐
             │ ai/         │  │ tools/        │
             │ provider    │  │ read/write/…  │
             └─────────────┘  └───────────────┘
                        │
              ┌─────────▼─────────┐
              │ session/ settings │
              │ JSONL 树、配置     │
              └───────────────────┘
```

## 模块表

| 文件 | 职责 | 关键类型 |
| --- | --- | --- |
| `src/main.rs` | 入口、`auth` 子命令分派、退出码 | — |
| `src/cli.rs` | 加载配置/会话、text/json/rpc 分派、一次性运行 | `RunContext`、`JsonListener` |
| `src/config.rs` | CLI 解析、参数覆盖 | `Config`、`Overrides`、`Mode`、`SessionChoice` |
| `crates/kern/src/` | 内核层：12 面端口 trait（根包 re-export）、`Slot`/`Registry`/`Bus`；不含 IO 与业务类型 | `ports`、`Slot`、`Registry`、`Bus` |
| `crates/base/src/` | 基础层：消息/事件/风险/计划/provider trait/压缩/会话域与后端/工具/输入/文件租约 | `types`、`event`、`risk`、`plan`、`provider`、`compaction`、`session`、`tools`、`input`、`lock` |
| `crates/feat/src/` | 功能层：预算、轮末反思、计划器、计划驱动执行、验收、goal 闭环、提示词段落仲裁 | `budget`、`reflect`、`planner`、`plan_driver`、`verifier`、`goal_loop`、`planning`、`prompt` |
| `crates/ui/src/` | UI 层：内置通道（text/json/rpc）、渲染器注册表、TUI、键位 | `channel`、`renderers`、`tui`、`keybindings` |
| `crates/host/src/` | 宿主层：WASM 组件宿主（含 WIT 契约）、MCP stdio、组件装载 | `wasm`、`mcp`、`assembly` |
| `src/settings.rs` | 全局/项目配置、环境变量、设置草稿 | `Settings`、`SettingsDraft`、`CompactionSettings` |
| `src/models.rs` | 内置模型元数据、`models.json` 覆盖 | `ModelCatalog`、`ModelInfo` |
| `src/assembly.rs` | 唯一的装配点：store/会话/工具/组件/MCP/provider/资源/memory/初始 prompt，按配置与信任决定 | `Assembled`、`assemble`、`build_tools` |
| `src/context.rs` | 内置 context 来源（工具规则/skills/memory），实现 `ContextPort` | `append_system_sections` |
| `src/renderers.rs` | 渲染器插件面：注册表 + 内置 markdown/plain，输出语义色数据 | `Renderers`、`MarkdownRenderer`、`PlainRenderer` |
| `src/ai/pull.rs` | provider 拉取式适配器：async 推送流 → 有界同步批量拉取 | `PullProvider`、`decode_done` |
| `src/channel.rs` | 非交互通道：text/json/rpc 的 `ChannelPort` 实现与输出框架 | `LineChannel` |
| `src/tui/channel.rs` | TUI 通道：渲染事件的 JSON 编解码与 `ChannelPort` 实现 | `RenderEvent`、`TuiChannel` |
| `src/session/` | 会话树、分支、压缩条目、导出；持久化经 `SessionStore` 端口 | `SessionManager`、`SessionStore`、`JsonlStore`、`SqliteStore`、`EntryData` |
| `src/prompt.rs` | 系统提示词、项目上下文（AGENTS.md） | `build_system_prompt` |
| `src/input.rs` | `@path` 展开、图片 base64 | `ExpandedInput`、`Image` |
| `src/compaction.rs` | 摘要请求、压缩策略 | `CompactionSettings`、`maybe_compact` |
| `src/share.rs` | GitHub gist 分享 | `share_gist` |
| `src/auth.rs` | `auth` 子命令实现 | `AuthCommand` |
| `src/ai/types.rs` | 消息、content block、usage、tool spec | `Message`、`Content`、`ToolCall`、`Model` |
| `src/ai/event.rs` | provider 流事件 | `AssistantEvent` |
| `src/ai/sse.rs` | SSE 行读取、字节流读取（空闲超时） | `read_lines`、`read_chunks` |
| `src/ai/openai.rs` | OpenAI Chat Completions | `OpenAiProvider` |
| `src/ai/anthropic.rs` | Anthropic Messages | `AnthropicProvider` |
| `src/ai/google.rs` | Google Generative AI | `GoogleProvider` |
| `src/ai/bedrock.rs` | Bedrock Converse（SigV4 + event stream） | `BedrockProvider` |
| `src/ai/mod.rs` | provider trait、自动选择 | `Provider`、`AnyProvider`、`ChatRequest` |
| `src/agent/events.rs` | 统一 agent 事件 | `AgentEvent` |
| `src/agent/listener.rs` | 前端回调接口 | `AgentListener` |
| `src/agent/run.rs` | agent loop：流式、工具、中止、裁剪 | `run_agent_loop` |
| `src/agent/reflect.rs` | 轮末反思：截断/中断/重复调用的纠正 | `Reflector`、`Reflect` |
| `src/agent/budget.rs` | 轮预算：到上限后收尾一轮（无工具），然后结束 | `Budget`、`Action` |
| `src/ports/*.rs` | 12 个插件面的端口 trait 与自有 record；与 `wit/plugin/` 由契约快照测试对齐 | `ToolPort`、`ProviderPort`、`StorePort` 等 |
| `src/agent/plan.rs` | 计划节点与七态，纯领域（持久化在 session entry） | `Plan`、`PlanNode`、`NodeStatus` |
| `crates/feat/src/plan_driver.rs` | 计划推进：turn 边界推进节点，经注入端口持久化 | `PlanDriver`、`PlanDriverPort`、`DelegatePlanDriver` |
| `crates/feat/src/verifier.rs` | 客观验收：按判据跑命令/查产物，走工具风险门 | `VerifierPort`、`ToolVerifier` |
| `crates/feat/src/goal_loop.rs` | goal 闭环：跑判据、写证据、未达成带反馈重规划 | `GoalLoop`、`GoalDecision`、`criteria_from` |
| `crates/feat/src/planning.rs` | 一次性装配 driver/verifier/goal 栈 | `assemble`、`PlanningStack`、`NoPlanner` |
| `src/agent/summary.rs` | 工具调用一行摘要 | `summarize_call` |
| `src/tools/mod.rs` | Tool trait、注册表（名字索引 + 声明缓存）、文件锁、原子写 | `Tool`、`ToolRegistry`、`ToolOutput` |
| `src/tools/gate.rs` | 风险门：内置/WASM/MCP 工具的唯一判定点；策略可换 | `Gate`、`Admission`、`RiskPolicy` |
| `src/lock.rs` | 跨进程文件租约：`edit`/`write` 的读改写事务 | `acquire`、`FileLease` |
| `src/tools/*.rs` | 工具实现 | — |
| `src/tools/question.rs` | `ask_question` 与前端提问通道 | `AskQuestionTool` |
| `src/wasm/*.rs` | WASM 组件加载、`WasmTool`、最小 WASI shim | `load_components`、`WasmComponent`、`provider_name` |
| `src/tui/app.rs` | TUI 状态、输入、键位、转写模型 | `App`、`Input`、`Item`、`Action` |
| `src/tui/ui.rs` | 布局与渲染 | — |
| `src/tui/theme.rs` | 主题 | `Theme` |
| `src/tui/markdown.rs` | Markdown 与 diff 渲染 | `render` |
| `src/tui/mod.rs` | 终端生命周期、事件循环、agent task 桥接 | `Session`、`ChannelListener` |
| `src/resources.rs` | skills 与 prompt templates 扫描、prompt 段落 | `Resources`、`LoadOptions` |
| `src/keybindings.rs` | 动作 id、键解析、`keybindings.json` | `Action`、`KeyBindings` |
| `src/mcp.rs` | MCP stdio 客户端与工具包装 | `load`、`McpTool`、`Client` |
| `src/trust.rs` | 项目信任决定与资源清单 | `Trust`、`project_resources` |
| `src/agent/queue.rs` | steering / follow-up 队列 | `MessageQueue` |
| `src/providers.rs` | 国内模型服务商与模型预设（手写维护的模型目录） | `catalog` |

## 一次请求的数据流

1. `cli::run` 读取 settings（全局 + 项目 + env + CLI）和会话（新建/恢复/fork）。
2. 构造 `ToolRegistry`（按 `--tools` 过滤）和 `AnyProvider`（按 base URL/模型/`--provider`）。
3. 系统提示词：会话里已有 system message 则复用，否则构建并写入会话。
4. 用户输入（`@path` 展开、图片收集）写入会话和 `AgentContext`。
5. `run_agent_loop`：
   - 检查中止令牌与上下文预算；必要时压缩（`prepare` 阶段）。
   - 构造 `ChatRequest`（借用 transcript 切片），provider 同步构建 wire body 后启动流任务。
   - 消费 `AssistantEvent`（text/thinking/tool call；`length` 截断的 tool calls 直接失败）。
   - assistant 消息与 tool result 写入 `AgentContext`；`AgentListener` 收到 `AgentEvent`。
   - 同一批 tool call 并发执行；write/edit 按路径串行化；结果按源顺序写回。
   - 有 tool call 则下一轮，否则结束。
6. 前端（TUI/JSON/RPC）消费事件；会话在每条消息到达时追加（同步写 JSONL）。

## 任务模型

- `tokio::main` 多线程 runtime；agent 运行在独立 task 中，通过 `mpsc` 把 `UiEvent` 发给 TUI。
- TUI 主循环用 `tokio::select!` 等待：键盘事件（专用阻塞线程 + channel）、UI 事件、100ms tick（刷新耗时/状态）。
- `AgentContext` 用 `tokio::sync::Mutex` 保护（跨 await）；`SessionManager` 用 `std::sync::Mutex`（内部同步文件 IO，锁不跨 await）。
- 取消通过 `tokio_util::sync::CancellationToken`；流读取与工具执行都在 `select!` 中响应取消。

## 设计决策

- **provider trait 返回 owned future**：`stream(&self, model, &ChatRequest)` 同步构建请求体，返回 `'static` future，调用方不必持有 transcript。
- **事件流单一入口**：`AgentEvent` 是 TUI、JSON、RPC 的共同契约；便利回调（`on_text_delta` 等）是其默认分发。
- **工具并发 + 文件锁**：只读工具天然并发；写工具通过按路径的异步锁串行化，避免同文件竞争。
- **原子写**：临时文件 + rename，保留原权限；中断不会留下半文件。
- **UTF-8 安全**：SSE 按字节缓冲到完整行再解码，中文不会因网络分块变成 U+FFFD。
- **会话树**：entry 有 `id`/`parentId`；`--tree` checkout 只移动 leaf，历史不删除。
- **压缩是摘要条目**：`compaction` entry 记录 summary 与 `firstKeptEntryId`；重建上下文时替换旧消息，原始 entry 保留。
- **错误边界**：provider 失败通过 `AssistantEvent::Error` 或 `Result` 返回，不 panic；工具失败变成 error tool result，模型始终收到每个调用的结果。
- **溢出重试**：`provider.stream` 返回上下文超限错误时，内存中压缩一次并重试（每轮一次），失败则把错误交给调用方。
- **RPC 并发**：prompt 在 `tokio::spawn` 中运行，主循环继续读 stdin，所以 `abort`/`steer`/`follow_up` 在运行期间有效；运行标志是 `AtomicBool`。
- **队列**：`MessageQueue` 由前端与 agent 共享；steering 在每个 turn 开始注入，follow-up 在 agent 本该结束时注入。
- **资源与信任**：未信任的项目只跳过 `.wind-pi/` 与 `Component/`，用户级资源仍加载。
