# 能力边界与路线图

## 已实现

### 内核

- 流式 agent loop：文本/thinking/tool call 事件、并行工具、取消、长度截断保护。
- 消息模型：content blocks、`toolResult` 角色、usage、camelCase serde。
- UTF-8 跨网络分块解码；SSE/事件流空闲超时；响应头 90s 超时。
- 瞬态失败（429 / 5xx / 408 / 连接失败）最多三次尝试，遵循 `Retry-After`，否则指数退避（0.5s 起、8s 封顶）；4xx 不重试。
- 流中断或用户中止时，已收到的文本入库并标 `error` / `aborted`，未完成的 tool call 丢弃。
- 提示缓存：Anthropic 请求在 system 块上带一个 `cache_control` 断点（同时覆盖 tools 与 system），不认识的网关会收到一次无断点重试。
- 统一 `AgentEvent`，TUI/JSON/RPC 共用。

### Provider

- OpenAI Chat Completions 兼容（DeepSeek reasoning、字段降级重试）。
- Anthropic Messages（tool use/result、thinking budget）。
- Google Generative AI（functionCall、thinkingBudget）。
- Amazon Bedrock Converse（SigV4、AWS event stream）。
- 11 家国内预设（OpenAI 兼容端点）+ 自定义 `base_url`。

### 工具

- `read`（文本/图片、offset/limit、截断提示）、`write`（原子写）、`edit`（唯一匹配、空白容错、BOM/CRLF、unified diff）、`bash`（流式捕获、超时、进程树）、`powershell`（Windows）、`grep`/`find`/`ls`。
- 工具过滤（`--tools` + glob、`--exclude-tools`、`--no-tools`、`--no-builtin-tools`）；同批并发；文件锁。
- `ask_question`（TUI 面板；非交互模式立即返回错误结果）。
- steering / follow-up 队列（TUI：Enter / Alt+Enter / Alt+Up；RPC：`steer` / `follow_up`）。

### 资源、扩展与边界

- skills、prompt templates、主题 JSON、`keybindings.json`；`/reload` 重新扫描。
- 运行时控制：`/tools on|off`、`/components`、`/mcp reload`、`/trust on|off`、`/cd`、`/theme <path>`。
- MCP stdio 客户端：`tools/list` 自动注册，工具名 `mcp__<server>__<tool>`。
- 项目信任：`--approve` / `--no-approve` / `/trust`，未信任时跳过项目 settings、MCP、组件与 skills。**信任只管加载，不是执行沙箱**（三层边界见 [boundaries.md](boundaries.md)）。
- WASM 组件工具：scope（默认仅回环）、风险档、`host.call` 能力、每次调用写 `audit.jsonl`、TUI 审批。
- 模型目录手写在 `src/providers.rs`（国内 11 家预设）；单价按 USD 字段留空，需要时在 `models.json` 覆盖。
- 凭据：`api_key_command` 在 Key 为空时执行一条命令，取首个非空输出行；显式 Key 优先，不写回配置，不落日志。

### 会话与配置

- JSONL 树（v3）、自动保存、恢复、fork/import/export/clone、名称、选择器（过滤/重命名/删除）。
- 压缩（摘要 entry、自动 + `/compact`）：切点不会落在 `tool_result` 上，`assistant` 与其 user turn 同进同出；摘要附带读/改过的文件清单，跨多次压缩累积。
- 分支摘要（`/tree-summary`）、`/tree` checkout。
- `/session share`（GitHub gist）。
- 分层配置（全局/项目）、环境变量/命令行覆盖、模型目录、`auth` 子命令、主题。
- TUI：Markdown/diff 渲染、多行编辑器、补全、键盘滚动、终端原生选择复制、设置面板、`Ctrl+G` 外部编辑器。

### 接口

- text、`--mode json`（JSONL 事件 + `message_update` 增量）、`--mode rpc`（并发 prompt、abort/steer/follow_up）。
- 一次性 `!command`、`@path`、图片附件。

## 能力边界

这个工具刻意做小：单二进制、无运行时依赖、启动不联网、边界由 scope 与风险档负责。因此下面这些不是“还没做”，而是**不做**。

### 不做：会多一条执行路径

| 能力 | 原因 |
| --- | --- |
| 模型自写脚本批量调工具（codemode 类） | 需要第二个执行引擎，scope/审计/审批要在新链路上重新证一遍 |
| 工具内部再调用工具（nested tool calls） | 会推翻“一批调用 = 一个扁平结果序列”的模型：并发、结果顺序、同文件串行化、组件实例池都要重做 |
| 虚拟模型 / 决策模型 / 图片生成 | 别名映射已有 `ModelProfile`；后两者是另一个 API 家族，不服务写代码这个主场景 |

### 不做：引入第三方生态契约

| 能力 | 原因 |
| --- | --- |
| 进程内 TS 扩展与注册面（工具/命令/快捷键/flags/渲染器） | 等于把内部结构永久变成对外 API，之后每次重构都是破坏性变更 |
| 包管理与 npm 资源包 | 需要 registry 语义与供应链信任模型；“整个目录拷走就是一份安装”是当前的优势 |
| 自定义工具渲染器 | 没有扩展系统就没有注册者 |
| 压缩扩展钩子 | 真实需求用 `compaction` 配置项即可满足 |
| 跨语言 SDK | `--mode rpc` 与 `--mode json` 已覆盖脚本化；SDK 面向的是“用别的语言写应用嵌 agent” |

### 不做：依赖外部服务

| 能力 | 原因 |
| --- | --- |
| 遥测与分析 | 需要服务端、隐私声明与同意流程；单机自托管工具默认上报是负资产 |
| 崩溃自动上报 | 会话 JSONL 就在本地 `sessions/`，用户自己贴即可 |

### 暂缓：有明确触发条件

| 能力 | 触发条件 |
| --- | --- |
| OAuth / 订阅式登录 | 先做通用凭据钩子（见路线图），它无法满足真实需求时再考虑，且只做一种通用流程 |
| Azure OpenAI 等厂商标端点 | 有用户明确要在该平台部署；它是第一个“厂商标分支”，先不开这个口子 |
| Vertex / Cloudflare 专有认证 | 一家云一套凭据发现逻辑，性价比低；纯 OpenAI 兼容端点仍可手填 `base_url` |
| 剪贴板图片 | 零新原生依赖才做（否则破坏“依赖全固定 + 无 C/C++ 工具链”） |
| 自更新 | 分发渠道定下来再谈；若走包管理器则不必自建 |
| 模型目录远程刷新 | 出现“目录过时导致报错”的真实反馈；离线可用优先 |
| MCP HTTP 传输与 resources | 出现远程 MCP 的真实需求；远程 MCP 会牵出它自己的鉴权 |

### 保持：有意为之的设计差异

- **不捕获鼠标**：终端原生拖选与复制照常可用，滚动走 `PageUp`/`PageDown`。
- **`/session share` 只做 secret gist**：没有托管服务就不假装有；要渲染效果用 `/session export x.html`。
- **终端内不渲染图片**：图片进模型的路径（`@png` + `read`）已通，人要看直接开文件。
- **配置项数量与别人无关**：功能不做，开关就不加。

## 后续计划

按“保护核心闭环 → 降低接入摩擦 → 低频但便宜”的顺序。三项硬约束：不动 `wit/` 契约；改 settings 三处同步（`settings.rs` / `settings/spec.rs` / 文档）；新增测试必须离线。

### P0 核心闭环

1. **不变量测试集**（已完成）：已覆盖工具调用与结果配对、截断与字节上限、会话树往返、压缩后无孤立 `tool_result`、四协议坏帧解码、组件级 scope 拒绝（`tests/wasm_scope.rs`）。
2. **网络健壮性**（已完成）：重试与 `Retry-After`、响应头超时、流中断保留已收内容。
3. **提示缓存**（已完成）：Anthropic system 块上的 `cache_control`，不认识的网关自动降级一次。
4. **凭据钩子**（已完成）：`api_key_command`；Key 被拒绝时（401/403、Google 的 `API_KEY_INVALID`）重新执行一次并重试该请求，显式 Key 不被替换。

### P1 低频但便宜

5. **外部编辑器**（已完成）：`Ctrl+G`（`app.editor.external`）把输入交给 `$VISUAL` / `$EDITOR`，非零退出等于放弃，临时文件 0600 且用完即删，1 MiB 上限；输入线程在这段时间里暂停读键，子进程退出后重绘。
6. **逐模型 thinking 预算覆盖**（已完成）：`models.json` 的 `thinking_budgets`，键是小写档位名；Anthropic 与 Google 走它，OpenAI 兼容端点仍是 `reasoning_effort` 档位字符串。
7. **边界文档**（已完成）：[boundaries.md](boundaries.md) 说明信任 / 风险 / Scope / 隔离四层各自拦什么、不拦什么，以及三层都不提供的隔离能力。

### 工程（不在功能差距表里，但更该做）

8. **重量预算进 CI**（大部分完成）：`ci.yml` 的 `weight` job 检查 release 产物 ≤ 30 MiB 与顶层依赖 ≤ 30 条；冷启动到首帧没有自动化，靠手动计时。
9. **离线可用性回归**（已完成）：`tests/cli_contract.rs` 用计数监听器断言 `--version`、`config`、缺 key 三条路径零请求。
10. **管道友好度**（已完成）：退出码与 JSON 行格式写进 [cli.md](cli.md)；`tests/cli_contract.rs` 覆盖离线、缺 key 不发请求、每行一个对象、以及下游关闭管道时不 panic（stdout 写入错误一律忽略，退出码仍为 0）。

## 已知限制

- 流中断时保留的是文本，未完成或已完成的 tool call 一律丢弃（下一轮请求不能带没有结果的 `tool_call`）。
- Bedrock 缺少端到端集成测试（SigV4/event stream 有单元测试）。
- RPC 同一时间只能运行一个 prompt（并发提示会返回错误）。
- 图片：无剪贴板粘贴、无终端内图片渲染。
- 费用只做本地估算，没有跨会话汇总与预算上限。
- `/session share` 只支持 secret gist。
- JSON 模式不输出 tool call 参数增量（`toolcall_delta`）。
