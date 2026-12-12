# 会话与协议

会话通过 `SessionStore` 端口（`src/session/store.rs`）持久化，默认后端是
`<session_dir>/sessions.db`（SQLite，见下）。`--store jsonl` 切回文件后端，
下面的目录布局只在那个后端适用。

## 存储布局（`--store jsonl`）

```
<session_dir>/<YYYY-MM-DD>_<HH-MM-SS>_<session_id8>.jsonl
```
- `<path>`：会话创建时的工作目录，记录在 header 的 `cwd` 字段；不再用于分目录。
- `<YYYY-MM-DD>_<HH-MM-SS>`：创建时刻的本机本地时间（文件头的时间戳仍是 UTC ISO 8601，跟随时区无关）。
- `<session_id8>`：UUID v4，文件名里取前 8 位十六进制。
- 默认 `<session_dir>` 为 `<cwd>/sessions`（工作目录下），可用 `--session-dir` 覆盖；`<cwd>/sessions` 不可写时回退到 `<cwd>/.wind-pi/sessions`。
- 所有项目的会话平铺在同一个目录里，不再按 `cwd` 分子目录；归属哪个项目看 header 的 `cwd`，列表与 `/session <id>` 都按它过滤。

会话通过 `SessionStore` 端口（`src/session/store.rs`）持久化。默认后端是
`SqliteStore`（`--store sqlite`）；`JsonlStore` 是文件后端，就是上一节
描述的目录与文件。域逻辑（entry 树、分支、导出、压缩）在
`src/session/mod.rs`，不直接碰文件系统。新增后端时实现该 trait 即可，
`SessionManager::create_with` / `open_with` 接受任意 `Arc<dyn SessionStore>`。

两个后端的能力差异是刻意的：JSONL 没有比较并交换，第二个写者只能靠 leaf
不一致被发现，适合单实例与网络盘；数据库后端用 `SessionData::version` 做
乐观并发，冲突时返回 `StoreError::Diverged`。

### SQLite 后端（默认）

```
<session_dir>/sessions.db          # 主库
<session_dir>/sessions.db-wal      # WAL 日志
<session_dir>/sessions.db-shm      # 共享内存索引
```

- 默认后端；`--store jsonl` 或 `store = "jsonl"` 切回文件后端，`--session-dir` 指向库（或目录）所在位置。
- 旧 JSONL 目录不迁移也能读：用 `--store jsonl` 直接指过去，无需任何导入命令。
  在还有 JSONL 文件、而库为空的目录里首次启动，会在 stderr（TUI 里是 notice）提醒这一点。
- WAL + `BEGIN IMMEDIATE`：多个实例可以同时追加同一会话；每次写是毫秒级短事务，
  等待上限 5 秒（`busy_timeout`），超时返回 busy，不会无限等待。
- `sessions.version` 是乐观并发令牌：拿旧版本号写会得到 `Diverged`（带对方 leaf），
  不会静默覆盖别人的分支。宿主收到 `Diverged` 后把这一条写到对方叶的分叉上，
  并在 TUI notice（非交互模式是 stderr）里给出新会话 id。
- `header_json` 原样保存第一行 header，`entries.data_json` 原样保存每个 entry，
  所以 `export` 出来的 JSONL 与文件后端逐字节相同。
- 库内多项目共享一个文件，按 `cwd` 列过滤；列表里的消息数是近似值（`message_count`）。
- 网络盘（SMB/NFS）上 WAL 不可靠，那种场景用 `--store jsonl`。
- 每次写入同时留一行 `events`（实例 id、会话、时间），`sessions.owner_token` 记最后一次写者；
  `/session instances` 据此列出最近 5 分钟内写过库的进程。旧库在打开时自动补上这一列和这张表。
- 打开会话时写一条 `session_announce`（关闭写 `session_release`）。别的实例要打开同一会话时
  可以写 `takeover_request` 并等 2 秒：持有者接受则继续，拒绝或超时才分叉。TUI 每 5 秒应答一次，
  接受只是撤回登记——之后在本实例继续写会触发 `Diverged`，照样分叉，不会丢工作。
  schema v3 给 `events` 补了 `payload` 列，旧库打开时自动迁移。

## 文件格式

JSONL：第一行是 header，之后每行一个 entry。

### SessionHeader

```json
{"type":"session","version":4,"id":"8e5fef44-...","timestamp":"2026-12-02T15:45:09.474Z","cwd":"D:\\github\\wind-pi"}
```

`fork`/`clone` 产生的会话带 `parentSession`。header 不参与 entry 树。

`/tree` checkout 后 header 额外带 `leafId`（当前 leaf 的 entry id），重启时按它恢复分支位置；下一次 append 会把 `leafId` 清掉，此时仍以文件最后一条 entry 为 leaf。不认识这个字段的读取方会忽略它。

TUI 的 `/tree` 打开交互式树：`*` 标记活动分支，输入过滤 id/类型/摘要，`Enter` checkout，`Esc` 关闭。`/fork <id>` 可从句中任意 entry 分叉（复制该 entry 之前在活动分支上的历史）。

### EntryBase

```json
{"id":"6f0168a1","parentId":null,"timestamp":"2026-12-02T15:45:09.632Z","type":"message", "...": "..."}
```

- `id`：8 位十六进制。
- `parentId`：父 entry，root 为 `null`。
- `timestamp`：ISO 8601 UTC（毫秒）。
- `type`：entry 类型。

### entry 类型

| type | 字段 | 说明 |
| --- | --- | --- |
| `message` | `message` | system/user/assistant/toolResult 消息 |
| `model_change` | `provider`, `modelId` | 会话内切换模型 |
| `thinking_level_change` | `thinkingLevel` | thinking level 变更 |
| `compaction` | `summary`, `firstKeptEntryId`, `tokensBefore` | 上下文压缩 |
| `branch_summary` | `summary` | 离开分支时的摘要 |
| `label` | `label` | 保留给标记 |
| `session_info` | `name` | 会话名称 |
| `plan_created` | `plan` | 计划快照（节点列表、依赖、状态） |
| `plan_node_changed` | `node`, `status`, `attempt`, `blocked`, `result` | 一个节点的状态变化（增量） |
| `plan_replaced` | `plan`, `reason` | 重规划后的新快照，覆盖之前的 |

计划由 `--planner recursive` 生成（一次请求），以 entry 为权威：重放条目就能重建当前计划，所以重新打开一个会话恢复的是
“node 3 在等审批”，而不是根据 transcript 猜。`blocked` 里保存完整载荷
（工具名、风险、参数、问题文本），否则重启后审批面板无法重建。崩溃留下的
`running` 节点在加载时回退为 `ready` 重跑。

消息示例：

```json
{"type":"message","id":"a1","parentId":null,"timestamp":"...","message":{"role":"user","content":"Hello","timestamp":1733234401000}}
{"type":"message","id":"b2","parentId":"a1","timestamp":"...","message":{"role":"assistant","content":[{"type":"text","text":"Hi"}],"api":"openai-completions","provider":"openai-completions","model":"gpt-4o-mini","usage":{"input":10,"output":2,"cacheRead":0,"cacheWrite":0,"totalTokens":12,"cost":{"input":0,"output":0,"cacheRead":0,"cacheWrite":0,"total":0}},"stopReason":"stop","timestamp":1733234402000}}
{"type":"message","id":"c3","parentId":"b2","timestamp":"...","message":{"role":"toolResult","toolCallId":"call_1","toolName":"read","content":[{"type":"text","text":"file body"}],"isError":false,"timestamp":1733234403000}}
```

content block：

- `{"type":"text","text":"..."}`
- `{"type":"thinking","thinking":"..."}`
- `{"type":"toolCall","id":"...","name":"...","arguments":{...}}`
- `{"type":"image","data":"<base64>","mimeType":"image/png"}`

`usage` 的 `totalTokens` 是 input+output+cacheRead+cacheWrite；`cost` 当前为 0。

## 树与 leaf

- 每个 entry 通过 `parentId` 连接到树；当前活动分支是从 root 沿 `parentId` 到 leaf 的链。
- 追加时新 entry 的 `parentId` 是当前 leaf，然后 leaf 更新为新 entry。
- 恢复文件时 leaf 取最后一条 entry。
- `/tree <id>`（或 `checkout`）把 leaf 移到已有 entry；后续追加在该点分支。原始分支保留在文件中。

## 恢复

- 读取 header 与全部 entry；`messages()` 只返回活动分支上的消息，跳过 system（system prompt 单独取最新一条）。
- 系统提示词：会话中有非空 system message 则复用；否则用当前构建的提示词并写入一条 system message。
- 每次运行都新建会话（`--no-session` 则不持久化）。继续/选择/切换/改名/克隆会话都在 TUI 的 `/session` 里：
  `/session continue`、`/session resume`、`/session <id>`、`/session rename`、`/session clone`；
  命令行上的 `-c/--continue`、`--resume`、`--session`、`--fork`、`--name` 已删除。

## 压缩

触发：`estimate_tokens(messages) > min(context_tokens × 80%, context_tokens - reserve_tokens)`（`context_tokens` 来自设置或模型目录）。发生在每次 prompt 前（自动）或 `/compact`（手动）。

- 80% 与 footer 的 `ctx` 变色阈值一致，所以「数字变红」与「已经压缩」不再错开。旧规则只看 `context_tokens - reserve_tokens`，1M 窗口配默认 16k reserve 时要到 98% 才触发。
- token 估算按字符宽度加权：ASCII 约 4 字符 1 token，CJK 等非 ASCII 约 1 字符 1 token。只按 `字符数/4` 估算时，中文会话会被低估约 4 倍，provider 报 84% 而估算只有 20% 左右。
- 单轮内工具调用把上下文顶过 90% 时，`request_start` 会先丢掉最老的整轮保证请求能发出去（这是保底，不是压缩）；正常情况下 80% 处已经摘要过了。

流程：

1. 用当前 provider/model 发送摘要请求，要求结构化摘要（目标、已完成、文件/命令、决策、当前状态、下一步）。
2. 写入 `compaction` entry：`summary`、`firstKeptEntryId`（保留区间起点）、`tokensBefore`。
3. 内存中的请求上下文替换为「摘要消息 + 保留区间」。

### 保留区间从哪里切

`keep_recent_tokens` 只给出候选位置，真正落到哪由 transcript 格式决定（`compaction::align_cut`）：

- 切点不会落在 `tool_result` 上：结果必须与发起它的 `assistant` 消息同进同出，否则 provider 会拒绝（结果没有对应的调用）。
- `assistant` 消息与开启这轮的 user 消息同进同出，避免模型回答一个已经不在上下文里的问题。
- 两条规则都可能把保留区间撑过预算。这是有意的：超一点还能跑，孤立 `tool_result` 直接报错。

### 摘要里的文件清单

摘要末尾固定附上本轮读过的与改过的文件：

```
Files read: src/a.rs, src/b.rs
Files modified: src/c.rs
```

清单从工具调用参数里用代码提取，不靠模型自己写：摘录用的 transcript 渲染会把过长的参数截断，而上下文最大时恰好最需要这份清单。再次压缩时，上一份摘要里的清单会被解析回来并与新条目合并，因此清单跨多次压缩累积，不需要给会话格式加字段。

重建时 `messages()` 取最后一个 compaction：先放一条 `Summary of earlier conversation` 的 user 消息，再从 `firstKeptEntryId` 开始收集。原始 entry 不删除。

## 分支摘要

`/tree-summary <id>`：

1. 取目标 entry 之后（将被离开）的消息。
2. 用模型生成摘要。
3. checkout 到目标 entry。
4. 在新 leaf 上追加 `branch_summary` entry。

重建时 `messages()` 把分支摘要作为一条 `Summary of the abandoned branch` 的 user 消息插入。

## 导入/导出/克隆/分享

| 操作 | 说明 |
| --- | --- |
| `/session import <path>` | 读取外部会话，复制 entry 到当前会话目录并打开 |
| `/session export [path]` | 默认导出 JSONL；`.html` 生成独立 HTML；当前目录默认文件名 `wind-pi-session-<id>.jsonl` |
| `/session clone` | 复制当前会话为新文件（fork 自身） |
| `/session share` | 上传为 secret GitHub gist（`GITHUB_TOKEN`/`GH_TOKEN`），返回 URL |
| `/session new` | 新建会话（`--no-session` 时仅清空上下文） |
| `/session rename <name>` | 设置会话名（`session_info` entry） |

会话选择器（`/session resume`）：输入过滤（名称/ID/路径），`Ctrl+D` 删除，`Ctrl+R` 重命名，`Enter` 打开，`Esc` 清空过滤/关闭。

## 事件（JSON 模式）

`--mode json` 先输出 header（有会话时），然后每行一个事件：

```json
{"type":"agent_start"}
{"type":"turn_start","turn":0}
{"type":"message_start","message":{...}}
{"type":"message_end","message":{...}}
{"type":"tool_execution_start","toolCallId":"call_1","toolName":"read","args":{"path":"a.txt"}}
{"type":"tool_execution_end","toolCallId":"call_1","toolName":"read","result":"...","isError":false}
{"type":"turn_end","message":{...},"toolResults":[...]}
{"type":"agent_end"}
```

文本/thinking 的增量 delta 不输出（只输出消息边界）。stdout 只放 JSONL；诊断写 stderr。

## RPC 模式

`--mode rpc` 从 stdin 读命令，每行一个 JSON 对象：

```json
{"type":"prompt","message":"hello"}
{"type":"shutdown"}
{"type":"abort"}
```

- `prompt`：运行一轮 agent（上下文跨命令保留），期间输出与 JSON 模式相同的事件；结束后输出 `{"type":"response","command":"prompt","success":true|false,"error"?}`。
- `shutdown`：输出响应并退出。
- `abort`：当前实现顺序处理命令，运行中的 prompt 不支持 abort；在 prompt 之外返回 `success:false` 与错误说明。
- 未知命令/无效 JSON：输出 `{"type":"response","success":false,"error":...}`。
