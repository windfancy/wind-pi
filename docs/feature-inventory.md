# wind-pi 软件功能清单

> **这是功能台账，不是说明文档。** 说明见 [index.md](index.md)；设计取舍见
> [redesign.md](redesign.md)；插件化方案见 [plugin-architecture.md](plugin-architecture.md)。
>
> **维护规则（强制）**
>
> 1. 任何改动——加功能、改行为、删功能、回退——都必须在下面的表里**改一行或加一行**。
> 2. 提交前对照本文件检查：代码里改了但表里没有，或表里写了但代码没有，都算未完成。
> 3. `状态` 只有四个值：`现有`（本次改造之前就有）、`新增`、`改动`、`去掉`。
> 4. `进度` 只有四个值：`完成`、`未完成`、`回退`、`不做`。
> 5. 引用本表时用 ID（如 `SES-03`），提交信息与评审意见都可以写 ID。

## 图例

| 状态 | 含义 |
| --- | --- |
| `现有` | 改造前已存在且行为未变 |
| `新增` | 本次改造新加 |
| `改动` | 行为或实现有变化 |
| `去掉` | 被移除（附替代方案） |

| 进度 | 含义 |
| --- | --- |
| `完成` | 已实现、有测试、可用 |
| `未完成` | 已设计或已排期，尚无实现 |
| `回退` | 实现过又被撤回（附提交号与原因） |
| `不做` | 明确不做（附理由） |

## 本轮变更摘要（0.1.0 → 0.2.0）

| 提交 | 内容 | 影响的功能 ID |
| --- | --- | --- |
| `4941e77` | 存储端口化 + SQLite 默认 + 迁移 + 文件硬化 | SES-02/03/04/05/06 |
| `d0eeb9f` | Diverged 自动分叉 + 多进程测试 | MP-01/02/05 |
| `29edb51` | 装配集中 + 注册表索引化 + 分层断言 | KERN-12/13、ENG-02 |
| `bb17d7d` | 风险门统一到 Gate | GATE-04/05、TOOL-15 |
| `629b0e6` | 轮末反思 R1–R4 | KERN-09 |
| `87723bf` | 计划七态 + plan entry + `/plan` | KERN-08、SES-11、UI-03 |
| `0b52cce` | 组件编译缓存 | WASM-05 |
| `b68f947` → `418ad62` | 装载期能力校验（已回退） | WASM-07 |
| `112a675` | `/instances` + events + owner_token | MP-03/04 |
| `eb3bd4b` | `--watch-components`（2026-12-10 已删除） | WASM-06、CFG-06 |
| `2111b4f` / `4acb770` | 重构记录文档 | ENG-07 |
| `77942bd` | `recursive-planner` | KERN-10 |
| `64134ac` | 会话选择器可读标签 | SES-10 |
| `08207b5` / `c46d877` | 0.2.0 发布 + README | ENG-09 |
| 待提交 | 逐项销号：工具端口、渲染器面、契约快照、预算软着陆、基准、文件租约、接管、段落预算、技能召回、命令绑定、门禁策略、store 端口、context 面、装配集中、kern 骨架与 Gate/Assembly、TUI 切换登记；SES-12/13、WASM-08、WASM-10 不做 | ENG-11/12/13/14、KERN-11、TOOL-12/13、MP-06/07、CTX-06/07/08、UI-07、GATE-08、SES-14/15、CFG-09；删除 4 个无效开关（`--print`、`--watch-components`、`--no-themes`、`--no-color`） |

---

## 1. 核心环

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| KERN-01 | 流式 agent loop（文本/思考/工具调用） | 现有 | 完成 | `agent/run.rs` |
| KERN-02 | 统一 `AgentEvent`（TUI/json/rpc 共用，借用式零分配） | 现有 | 完成 | `agent/events.rs` |
| KERN-03 | 同批工具并发 + 独占工具串行 | 现有 | 完成 | `agent/run.rs::execute_tools` |
| KERN-04 | 取消（`CancellationToken` 贯穿流与工具） | 现有 | 完成 | `agent/run.rs` |
| KERN-05 | steering / follow-up 队列 | 现有 | 完成 | `agent/queue.rs` |
| KERN-06 | 请求前的上下文预算裁剪 | 现有 | 完成 | `agent/run.rs::request_start` |
| KERN-07 | 压缩检查点（80% 预算 + 溢出重试一次） | 现有 | 完成 | `cli.rs` / `tui/mod.rs` / `agent/run.rs` |
| KERN-08 | 计划七态 + plan entry 持久化与重放 | 新增 | 完成 | `agent/plan.rs`、`session/mod.rs::plan` |
| KERN-09 | 轮末反思 R1–R4（截断续写/中断继续/重复提示） | 新增 | 完成 | `agent/reflect.rs`、`agent/run.rs` |
| KERN-10 | `recursive-planner`（一次请求生成计划并注入） | 新增 | 完成 | `agent/planner.rs`、`cli.rs`、`tui/mod.rs` |
| KERN-11 | 预算策略与 `--max-turns` 软着陆 | 新增 | 完成 | `agent/budget.rs`；到上限注入收尾提示 + 一次无工具收尾轮 |
| KERN-12 | 装配集中（工具/组件/MCP/provider 唯一构造点） | 新增 | 完成 | `assembly.rs` |
| KERN-13 | 工具注册表名字索引 + 声明缓存 | 改动 | 完成 | `tools/mod.rs::ToolRegistry` |
| KERN-14 | 分层断言测试 | 新增 | 完成 | `tests/architecture.rs`（4 条） |

## 2. 工具

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| TOOL-01 | `read`（文本/图片、offset/limit、截断提示） | 现有 | 完成 | `tools/read.rs` |
| TOOL-02 | `write`（父目录创建、原子替换、保留权限） | 现有 | 完成 | `tools/write.rs` |
| TOOL-03 | `edit`（唯一匹配、空白容错、BOM/CRLF、diff） | 现有 | 完成 | `tools/edit.rs` |
| TOOL-04 | `bash`（流式、超时、进程树） | 现有 | 完成 | `tools/bash.rs` |
| TOOL-05 | `powershell`（Windows） | 现有 | 完成 | `tools/powershell.rs` |
| TOOL-06 | `grep`（正则/字面量、glob 过滤） | 现有 | 完成 | `tools/grep.rs` |
| TOOL-07 | `find`（glob、跳过构建目录） | 现有 | 完成 | `tools/find.rs` |
| TOOL-08 | `ls` | 现有 | 完成 | `tools/ls.rs` |
| TOOL-09 | `ask_question`（TUI 面板、非交互降级） | 现有 | 完成 | `tools/question.rs` |
| TOOL-10 | 工具过滤（`--tools`/`-xt`/`-nt`/`-nbt`，glob） | 现有 | 完成 | `config.rs`、`tools/mod.rs::select` |
| TOOL-11 | 同文件写串行（`ToolContext::file_lock`） | 现有 | 完成 | 按 run 隔离，不是进程级 |
| TOOL-12 | 进程级文件锁（同进程多 run 互斥） | 新增 | 完成 | `src/lock.rs`；租约按目标文件串行 |
| TOOL-13 | 跨进程文件租约（`edit`/`write` 包住读-改-写） | 新增 | 完成 | `edit`/`write` 取租约，`tests/file_lease.rs` 双进程验证 |
| TOOL-14 | 原子写与统一截断 | 现有 | 完成 | `tools/mod.rs::write_atomically`、`truncate.rs` |
| TOOL-15 | 内置工具声明静态风险档 | 新增 | 完成 | `read/grep/find/ls=low`，写与执行 `medium`，`ask_question=none` |
| TOOL-16 | 工具实现改为 `tool` 插件面 | 新增 | 完成 | `tools/port.rs`：Registry 的全部调用点走 `ToolPort`（list/call/risk/call_risk/summary/concurrency_safe/prompt_section），内置/WASM/MCP 同构 |

## 3. Provider

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| AIP-01 | OpenAI Chat Completions 兼容 | 现有 | 完成 | `ai/openai.rs` |
| AIP-02 | Anthropic Messages | 现有 | 完成 | `ai/anthropic.rs` |
| AIP-03 | Google Generative AI | 现有 | 完成 | `ai/google.rs` |
| AIP-04 | Amazon Bedrock Converse（SigV4 + event stream） | 现有 | 完成 | `ai/bedrock.rs` |
| AIP-05 | 11 家国内预设 + 自定义 base_url | 现有 | 完成 | `providers.rs` |
| AIP-06 | provider 自动推断（`auto`） | 现有 | 完成 | `ai/mod.rs::AnyProvider::for_model` |
| AIP-07 | 瞬态重试（429/5xx/连接失败，Retry-After） | 现有 | 完成 | `ai/retry.rs` |
| AIP-08 | 出站/流空闲超时、UTF-8 分块解码 | 现有 | 完成 | `ai/sse.rs` |
| AIP-09 | 思考等级与 per-model 预算 | 现有 | 完成 | `ai/*`、`models.rs` |
| AIP-10 | 提示缓存（Anthropic `cache_control`） | 现有 | 完成 | `ai/anthropic.rs` |
| AIP-11 | `api_key_command` 凭据钩子 + 401 刷新重试 | 现有 | 完成 | `credentials.rs`、`settings.rs` |
| AIP-12 | provider 改为 `provider` 插件面（拉取式流） | 新增 | 完成 | `ai/pull.rs` + `agent/run.rs::open_port_stream`：环经端口拉取，端口异步、事件保真 |

## 4. 会话与存储

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| SES-01 | 会话树（entry + `parentId` + `leafId`） | 现有 | 完成 | `session/mod.rs` |
| SES-02 | SQLite 后端（WAL、CAS、逐字节等价导出） | 新增 | 完成 | `session/sqlite.rs` |
| SES-03 | `SessionStore` 端口 + `JsonlStore` | 新增 | 完成 | `session/{store,jsonl}.rs` |
| SES-04 | `wind-pi sessions import`（幂等迁移、`--dry-run`） | 新增 | 已删除（改用 `/session import`） | — |
| SES-05 | 默认后端改为 SQLite（旧会话提示 `--store jsonl`） | 改动 | 完成 | `config.rs::StoreChoice`、`cli.rs` |
| SES-06 | 会话文件硬化（`create_new`/单次写/尾部容错/唯一 tmp） | 改动 | 完成 | `session/{jsonl,mod}.rs` |
| SES-07 | fork / clone / `/session clone` / `/tree` checkout | 现有 | 完成 | `session/mod.rs` |
| SES-08 | 压缩条目与分支摘要 | 现有 | 完成 | `session/mod.rs`、`compaction.rs` |
| SES-09 | 导入导出（JSONL/HTML/Markdown）、`/share` gist | 现有 | 完成 | `session/mod.rs`、`share.rs` |
| SES-10 | 会话选择器显示可读标签（非 UUID） | 新增 | 完成 | `SessionSummary.label`、`tui/ui.rs` |
| SES-11 | 计划 entry（`plan_created`/`plan_node_changed`/`plan_replaced`） | 新增 | 完成 | `SESSION_VERSION` 4 |
| SES-12 | 计划节点自动推进 | 新增 | 完成 | 2026-12-11 撤销「不做」：goal 模式下由 `PlanDriver` 在 turn 边界依据客观验收证据推进（非盲勾）；配套 `plan_verdict`/`plan_goal_outcome` entry。原「不做」理由是「按轮盲勾会与实际进度错位」——现改为按检查点证据推进，理由不再成立 |
| SES-13 | 计划表 SQLite 投影（`plans`/`plan_nodes`） | 新增 | 不做 | entry 即权威，无按节点查询需求；投影是第二份状态 |
| SES-14 | store 改为 `store` 插件面 | 新增 | 完成 | `session/store.rs` 端口 + SQLite/JSONL 两实现 + `wit/plugin/store.wit`；WASM 载体见 WASM-07 |
| SES-15 | TUI 切换会话时释放旧登记并登记新会话 | 新增 | 完成 | `tui/mod.rs::replace_session`：`/session new`、`/session resume`、`/session import`、`/session clone`、`/fork` 全覆盖 |

## 5. 多实例

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| MP-01 | 会话版本号 CAS（`Diverged` 带对方叶） | 新增 | 完成 | `session/sqlite.rs` |
| MP-02 | 撞版本自动分叉 + TUI notice / stderr | 新增 | 完成 | `session/mod.rs::continue_on_a_fork` |
| MP-03 | `/instances`（events 表 + `owner_token`，5 分钟窗口） | 新增 | 完成 | `session/sqlite.rs::instances`、`tui/mod.rs` |
| MP-04 | schema v1→v2 迁移（补列 + 建表） | 新增 | 完成 | `session/sqlite.rs::migrate` |
| MP-05 | 8 进程 × 25 次追加的并发测试 | 新增 | 完成 | `tests/store_multiprocess.rs` |
| MP-06 | 接管请求（A 请求 B 释放会话） | 新增 | 完成 | `session/{store,sqlite}.rs` 请求/应答；`cli.rs` 接管失败自动分叉；TUI 每 5s 应答 |
| MP-07 | 文件租约（跨进程文件锁的底层） | 新增 | 完成 | `src/lock.rs`：pid 存活 + TTL 抢占 |
| MP-08 | 实例级数据目录分桶 | 去掉 | 不做 | 会让组件 KV 每次启动清零；改为按数据种类 |

## 6. 门禁与边界

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| GATE-01 | 风险档 + 审批面板（允许一次/该工具/抬高上限/拒绝） | 现有 | 完成 | `wasm/tool.rs`、`tui/app.rs` |
| GATE-02 | Scope 白名单（host/cidr/private/any、逐跳重定向校验） | 现有 | 完成 | `wasm/scope.rs`、`wasm/{http,net}` |
| GATE-03 | 每次 `host.call` 审计 | 现有 | 完成 | `wasm/state.rs` |
| GATE-04 | 统一 `Gate`（内置/WASM/MCP 同一判定点） | 新增 | 完成 | `tools/gate.rs` |
| GATE-05 | MCP 工具可声明 `risk` | 新增 | 完成 | `mcp.rs` |
| GATE-06 | 装载期能力校验（拒绝未知能力） | 新增 | **回退** | `b68f947` → `418ad62`：契约允许自由标签（`html`/`job-runner`），会误杀现有组件 |
| GATE-07 | 项目信任与资源加载 | 现有 | 完成 | `trust.rs` |
| GATE-08 | 门禁策略改为插件面（`risk` 策略可换） | 新增 | 完成 | `tools/gate.rs::RiskPolicy` + `CeilingPolicy` 内置；`Gate::with_policy` |

## 7. 组件与插件

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| WASM-01 | WASM 组件宿主（fuel/epoch/内存上限/实例池） | 现有 | 完成 | `wasm/runtime.rs` |
| WASM-02 | `host.call` 能力面（HTTP/TCP/DNS/存储/字典/监听…） | 现有 | 完成 | `wasm/{http,net,dns,store,wordlist,listener}` |
| WASM-03 | job 调度器（批处理、checkpoint、runner、停止） | 现有 | 完成 | `wasm/jobs.rs` |
| WASM-04 | MCP stdio 客户端（工具注册、reload、失败降级） | 现有 | 完成 | `mcp.rs` |
| WASM-05 | 组件编译缓存（`<sha256>.cwasm`，3.0s → 0.24s） | 新增 | 完成 | `wasm/runtime.rs::compile_component` |
| WASM-06 | `--watch-components` 热重载（TUI，默认关） | 去掉 | 完成 | 2026-12-10 删除开关、监听与重扫实现；插件变化由 `/plusin load\|unload` 显式触发 |
| WASM-07 | 12 面插件机制（`wit/plugin/` + 端口 + 宿主） | 改动 | 完成 | 2026-12-10：7 个零实现面接入 typed Registry——`src/plugin_assembly.rs` 提供 Store/Budget/Reflector/Compactor/Planner/Hook/Command 的 builtin 适配器；`Slot::typed_arc` + `Registry::resolve_typed(_arc)` 支持按 trait 类型取回；`settings.faces` 配置面→插件 id；外挂替换与失败回退有测试。Compactor/Planner/Hook/Command 用 boxed future（WIT 保持同步）。**跨 wasm 面已打通 10/12**：`samples/{budget,reflector,context,command,hook,compactor,planner,store,renderer,tool}-plugin/` 用 wit-bindgen 生成各自 world，`crates/host/src/wasm/faces.rs` 多模块实例化并适配为对应 typed port；`faces: {<face>: "wasm:<path>"}` 可真实替换且失败回退，host 层 11 个测试 + 装配层 4 个测试覆盖。**tool 面已接生产**：组件工具经 `port::PortTool` 进入 `ToolRegistry`，风险档位由组件声明、门禁仍在内核。契约同时修正：`tool-risk`/`tool-summary`/`tool-concurrency-safe`/`tool-prompt-section` 补 `tool` 参数（一个组件可提供多个工具，原来无法区分）。Command 的 TUI 分发、Hook 的 ToolCall/ToolResult/BeforeCompact 三点、Compactor 的结构化 entry 写入仍走宿主原路径；provider/channel 两面的 wasm 适配未写（`channel.wit` 明确限定 builtin/proc 载体）。**store 与 renderer 已接生产路径**：`faces: {store: "wasm:<path>"}` 会经 `src/store_bridge.rs::PortSessionStore` 成为真实会话后端（单实例与 registry 共享）；`faces: {renderer: "wasm:<path>"}` 经 `renderers::install` 在首帧前注入，按 priority 排在 markdown 之前 |
| WASM-08 | 组件依赖图与反依赖卸载 | 新增 | 不做 | `redesign.md` 已定不做：无消费者；现有 wt 契约无 `depends_on`，加字段会破坏已编译组件 |
| WASM-09 | 组件签名验证 | 新增 | 不做 | 无信任锚；校验和只防撕裂 |
| WASM-10 | 通用进程插件宿主（非 MCP） | 新增 | 不做 | MCP stdio 已承担进程插件角色；再建一套 JSON-RPC 宿主是重复能力，收益不足 |
| WASM-11 | 组件间互调（Channel 消息层） | 新增 | 不做 | 单进程内把 trait 调用降级为序列化 |
| WASM-12 | 四层 crate 拆分（kern/base/feat/ui/host） | 新增 | 完成 | 同 ENG-10：五层 crate 建成，根只留 bin 与装配；分层守卫扫描各 crate |

## 8. 上下文与资源

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| CTX-01 | AGENTS.md / CLAUDE.md 项目上下文加载 | 现有 | 完成 | `prompt.rs` |
| CTX-02 | skills（`SKILL.md`，按需注入） | 现有 | 完成 | `resources.rs` |
| CTX-03 | 提示模板（`/name`，支持占位符） | 现有 | 完成 | `resources.rs` |
| CTX-04 | 跨会话记忆（项目/全局、候选与确认） | 现有 | 完成 | `memory.rs` |
| CTX-05 | 主题与键位文件 | 现有 | 完成 | `theme.rs`、`keybindings.rs` |
| CTX-06 | 段落预算仲裁（按优先级分配） | 新增 | 完成 | `prompt.rs::append_sections`：字符预算 + 优先级 + 同 tag 覆盖 |
| CTX-07 | 技能召回（1–3 个全文 + 其余列名） | 新增 | 完成 | `resources.rs::prompt_section_recalled`；按任务关键词召回 |
| CTX-08 | 上下文来源改为 `context` 插件面 | 新增 | 完成 | `context.rs`：工具/skills/memory 三个 `ContextPort` 实现，单一装配点 |

## 9. 界面

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| UI-01 | TUI（Markdown/diff、多行编辑、补全、滚动、主题） | 现有 | 完成 | `tui/*` |
| UI-02 | `text` / `json` / `rpc` 三种输出 | 现有 | 完成 | `cli.rs` |
| UI-03 | `/plan` 展示当前计划 | 新增 | 完成 | `tui/app.rs`、`tui/mod.rs::render_plan` |
| UI-04 | `/instances` 展示并发实例 | 新增 | 完成 | `tui/mod.rs::render_instances` |
| UI-05 | `Ctrl+G` 外部编辑器 | 现有 | 完成 | `tui/editor.rs` |
| UI-06 | 审批/提问/树/选择器/设置面板 | 现有 | 完成 | `tui/app.rs` |
| UI-07 | 动作字符串化（`Action` enum → 动作 id 表） | 新增 | 完成 | `keybindings.rs`：id 字符串表 + `cmd.<name>` 命令绑定 |
| UI-08 | 渲染器插件面（工具卡片/JSON 树/预览） | 新增 | 完成 | `renderers.rs`：`RendererPort` 注册表 + 内置 markdown/plain；span 用语义色，TUI 只做主题映射 |
| UI-09 | 通道插件面（tui/text/json/rpc 作为内置组件） | 新增 | 完成 | CLI 三通道（UI-11）+ TUI 编解码（UI-12）；`ChannelListener` 的文本/工具/用量事件经 `TuiChannel`，审批/提问走 Gate/ask 通道 |
| UI-10 | `web` 内置通道 | 新增 | 不做 | 违反「单二进制无运行时依赖」 |

## 10. 配置与凭据

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| CFG-01 | 分层配置（内置 < 全局 < 项目 < env < CLI） | 现有 | 完成 | `settings.rs` |
| CFG-02 | settings 键注册表（TUI 面板与 `config set` 共用） | 现有 | 完成 | `settings/spec.rs` |
| CFG-03 | `--store` / `store` | 新增 | 完成 | 53 个键之一 |
| CFG-04 | `--reflector` / `reflector` | 新增 | 完成 | `rule`（默认）/ `none` |
| CFG-05 | `--planner` / `planner` | 新增 | 完成 | `static`（默认）/ `recursive` |
| CFG-06 | `--watch-components` | 去掉 | 完成 | 2026-12-10 删除；不再接受该参数 |
| CFG-07 | `components.toml` 装配层 | 新增 | 不做 | 已有 settings + CLI 两套入口 |
| CFG-08 | `auth` 子命令、密钥掩码、`api_key_command` | 现有 | 完成 | `auth.rs`、`credentials.rs` |
| CFG-09 | 插件清单与装配（`components.toml` 的替代：`Assembly`） | 新增 | 完成 | `assembly.rs::Assembled`/`assemble`：store/session/tools/provider/resources/memory/prompt 唯一构造点 |

## 11. 工程与发布

| ID | 功能 | 状态 | 进度 | 落点 / 说明 |
| --- | --- | --- | --- | --- |
| ENG-01 | 单元 + 集成测试（26 个套件，468 lib 测试） | 改动 | 完成 | `cargo test` |
| ENG-02 | 分层断言（存储/工具不引用 UI、agent 只依赖工具契约、装配唯一） | 新增 | 完成 | `tests/architecture.rs` |
| ENG-03 | 多进程并发测试 | 新增 | 完成 | `tests/store_multiprocess.rs` |
| ENG-04 | `cargo clippy --all-targets -- -D warnings` | 现有 | 完成 | CI 三平台 |
| ENG-05 | 体积（30 MiB）与顶层依赖（30 条）预算 | 现有 | 完成 | 当前 24.9 MiB / 27 |
| ENG-06 | 架构重构记录 | 新增 | 完成 | `docs/redesign.md` |
| ENG-07 | 插件化方案 | 新增 | 完成 | `docs/plugin-architecture.md`（设计定稿，未实现） |
| ENG-08 | 功能台账（本文件） | 新增 | 完成 | 每次改动必须更新 |
| ENG-09 | 0.2.0 发布（tag + 三平台产物） | 新增 | 完成 | `v0.2.0`、`scripts/dist.sh` |
| ENG-10 | 拆 crate（kern/base/feat/ui/host） | 新增 | 完成 | 五层 crate 建成：kern（端口/槽/总线/门禁/环）、base（类型/provider/会话/工具/配置）、feat（策略/资源/环）、ui（通道/渲染器/TUI）、host（WASM/MCP）；根只留 bin 与装配 |
| ENG-11 | 契约快照测试（WIT ↔ trait 一致） | 新增 | 完成 | `wit/plugin/` 12 面 + `src/ports/`，`tests/contract_snapshot.rs` |
| ENG-12 | 基准脚本（启动、append p99、`list` 万条会话） | 新增 | 完成 | `tests/bench.rs`（`--ignored`，纯 cargo 命令运行） |
| ENG-13 | `crates/kern` 骨架（12 面端口迁移 + Slot/Registry/Bus + 假实现测试） | 新增 | 完成 | S1 第一步；根包 `pub use wind_pi_kern::ports`，架构守卫禁止 kern 引 IO 与业务模块 |
| ENG-14 | `crates/kern` 的 Gate/Assembly + 假实现（S1 收尾） | 新增 | 完成 | `crates/kern/src/{gate,assembly}.rs`：策略/审批通道/装载器由上层实现，内置 `Ceiling` |
| ENG-15 | `crates/kern` 的 turn 环（拉流 + 工具 + Gate，假实现） | 新增 | 完成 | `crates/kern/src/turn.rs`；S1 出口达成：无 IO 依赖、假实现跑通空环、旧代码未动 |
| ENG-18 | `crates/base` 起步：消息/事件/风险类型下沉 | 新增 | 完成 | `crates/base/src/{types,event,risk}.rs`；根包 `ai::types`、`ai::event`、`risk` 改为 re-export |
| ENG-19 | `plan` 域下沉到 base | 新增 | 完成 | `crates/base/src/plan.rs`；根包 `agent::plan` re-export，`node_mut` 公开供会话重放 |
| ENG-20 | 会话域类型与 `store` 端口下沉到 base | 新增 | 完成 | `crates/base/src/session/{mod,store}.rs`；根 `session` 的条目/摘要/store 路径改为 re-export |
| ENG-21 | base 层完成：provider trait、compactor、会话后端与 manager 下沉 | 新增 | 完成 | `crates/base/src/{provider,compaction}.rs`、`session/*`；根 `ai::Provider`、`compaction`、`session` 改为 re-export |
| ENG-22 | `crates/feat` 起步：预算、反思、计划、提示词 | 新增 | 完成 | `crates/feat/src/{budget,reflect,planner,prompt}.rs`；根 `agent::{budget,reflect,planner}` 与 `prompt` re-export |
| ENG-23 | 工具实现、输入展开与文件租约下沉 base | 新增 | 完成 | `crates/base/src/tools/*`、`input.rs`、`lock.rs`；根 `tools`、`input`、`lock` re-export；分层守卫路径同步 |
| ENG-25 | `crates/ui` 起步与配置目录解析下沉 base | 新增 | 完成 | `crates/ui/src/{channel,renderers}.rs`；`crates/base/src/paths.rs`（settings 与组件缓存共用） |
| ENG-26 | 配置层、provider 协议、agent 环、TUI 与组件装载各归其层 | 新增 | 完成 | base：settings/config/providers/models/credentials/profiles/trust/ai；feat：agent；ui：tui/keybindings；host：assembly |
| ENG-27 | 12 面插件装载器（注册校验、版本、探针、drain） | 新增 | 完成 | `crates/host/src/plugin.rs` + `Registry::fail_face`：未知面与新版本拒绝、按面探针失败回落、卸载后不再解析 |
| ENG-28 | goal 模式（分析→分解→推进→客观验收→重规划）+ 0.3.0 发布 | 新增 | 完成 | `crates/feat/src/{plan_driver,verifier,goal_loop,planning}.rs`；`/goal` 命令、`--goal`/`--planner-analyze`/`--max-revisions`；e2e 测试 `a_goal_run_reaches_achieved_end_to_end`；tag `v0.3.0` + `dist/wind-pi-0.3.0-windows-x64.zip` |
| WASM-13 | 插件仓库同步与全量重建（windtoolkit-wit） | 新增 | 完成 | 同步 `wit/wt` 命名；15 个插件按当前契约重建到 `dist/components`；wind-pi `testdata` 更新 7 个组件并通过 wasm 冒烟；描述与 risk 字段对齐（cve/banner/outdated/robots/headers/tmpl.kb），风险门测试改用 medium 工具 |
| ENG-16 | provider 拉取式适配器（async 推送 → 同步批量拉取） | 新增 | 完成 | `ai/pull.rs`：异步借用式适配器，事件保真（工具调用增量、stop/usage），环已接线（AIP-12） |
| UI-11 | CLI 三通道走 `ChannelPort`（text/json/rpc） | 新增 | 完成 | `channel.rs::LineChannel`：text 的 delta 不换行、json/rpc 逐行；输出与原来逐字节一致 |
| UI-12 | TUI 通道的事件编解码（`RenderEvent` + `TuiChannel`） | 新增 | 完成 | `tui/channel.rs`：渲染事件 JSON 往返，审批/提问按 Gate 通道直连；`ChannelListener` 已在 `tui/mod.rs` 接入（UI-09） |

---

## 12. 统计

| 状态 | 数量 |
| --- | --- |
| 现有（行为未变） | 56 |
| 新增 | 76 |
| 改动 | 5 |
| 去掉 | 3 |

| 进度 | 数量 |
| --- | --- |
| 完成 | 130 |
| 未完成 | 0 |
| 回退 | 1 |
| 不做 | 9 |

共 140 行功能项（不含第 14 节的回退与不做索引）。

> 数字随表变动。复核命令：
>
> ```bash
> awk -F'|' 'NF==7 && $2 ~ /^ [A-Z]+-[0-9]+ $/ {gsub(/^ +| +$/,"",$4); print $4}' docs/feature-inventory.md | sort | uniq -c
> ```

## 13. 未完成项的分组（按方案排期）

| 组 | 功能 ID | 对应方案片 |
| --- | --- | --- |
| — | 无未完成项 | — |

## 14. 回退与不做（备查）

| ID | 决定 | 日期 | 原因 |
| --- | --- | --- | --- |
| GATE-06 | 回退 | 2026-12-07 | `capabilities` 允许自由标签，装载期拒绝会误杀组件；`418ad62` |
| MP-08 | 不做 | 2026-12-07 | 实例级数据目录会让 KV 每次启动清零 |
| WASM-09 | 不做 | 2026-12-07 | WIT 无 hash 字段，没有信任锚 |
| WASM-11 | 不做 | 2026-12-07 | 单进程内序列化调用是净损失 |
| UI-10 | 不做 | 2026-12-07 | 破坏「单二进制无运行时依赖」 |
| CFG-07 | 不做 | 2026-12-07 | 已有 settings + CLI，装配点唯一即可 |
| WASM-10 | 不做 | 2026-12-07 | MCP stdio 已承担进程插件角色，另建进程宿主是重复能力 |
| WASM-08 | 不做 | 2026-12-07 | 无消费者；现有 wt 契约无 depends_on，加字段会破坏已编译组件 |
| SES-12 | 撤销不做 | 2026-12-11 | goal 模式需要按证据推进节点；见 §4 SES-12 与 `docs/plan-execution-implementation.md` |
| SES-13 | 不做 | 2026-12-07 | entry 即权威；`plans` 投影是第二份会漂移的状态 |
