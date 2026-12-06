# 会话与协议

## 存储布局

```
<session_dir>/<YYYY-MM-DD>_<HH-MM-SS>_<session_id8>.jsonl
```

- `<path>`：会话创建时的工作目录，记录在 header 的 `cwd` 字段；不再用于分目录。
- `<YYYY-MM-DD>_<HH-MM-SS>`：创建时刻的本机本地时间（文件头的时间戳仍是 UTC ISO 8601，保持 pi 兼容）。
- `<session_id8>`：UUID v4，文件名里取前 8 位十六进制。
- 默认 `<session_dir>` 为 `<cwd>/sessions`（工作目录下），可用 `--session-dir` 覆盖；`<cwd>/sessions` 不可写时回退到 `<cwd>/.wind-pi/sessions`。
- 所有项目的会话平铺在同一个目录里，不再按 `cwd` 分子目录；归属哪个项目看 header 的 `cwd`，列表、`--continue`、`--session <id>` 都按它过滤。

## 文件格式

JSONL：第一行是 header，之后每行一个 entry。

### SessionHeader

```json
{"type":"session","version":3,"id":"8e5fef44-...","timestamp":"2026-12-02T15:45:09.474Z","cwd":"D:\\github\\wind-pi"}
```

`fork`/`clone` 产生的会话带 `parentSession`。header 不参与 entry 树。

`/tree` checkout 后 header 额外带 `leafId`（当前 leaf 的 entry id），重启时按它恢复分支位置；下一次 append 会把 `leafId` 清掉，此时仍以文件最后一条 entry 为 leaf。pi 读取时会忽略这个字段。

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
- `--continue` 取当前目录最近的会话；`--session <id|path>` 打开指定会话；`--fork` 复制树到新会话；`--no-session` 不持久化。

## 压缩

触发：`estimate_tokens(messages) > min(context_tokens × 80%, context_tokens - reserve_tokens)`（`context_tokens` 来自设置或模型目录）。发生在每次 prompt 前（自动）或 `/compact`（手动）。

- 80% 与 footer 的 `ctx` 变色阈值一致，所以「数字变红」与「已经压缩」不再错开。旧规则只看 `context_tokens - reserve_tokens`，1M 窗口配默认 16k reserve 时要到 98% 才触发。
- token 估算按字符宽度加权：ASCII 约 4 字符 1 token，CJK 等非 ASCII 约 1 字符 1 token。只按 `字符数/4` 估算时，中文会话会被低估约 4 倍，provider 报 84% 而估算只有 20% 左右。
- 单轮内工具调用把上下文顶过 90% 时，`request_start` 会先丢掉最老的整轮保证请求能发出去（这是保底，不是压缩）；正常情况下 80% 处已经摘要过了。

流程：

1. 用当前 provider/model 发送摘要请求，要求结构化摘要（目标、已完成、文件/命令、决策、当前状态、下一步）。
2. 写入 `compaction` entry：`summary`、`firstKeptEntryId`（保留区间起点）、`tokensBefore`。
3. 内存中的请求上下文替换为「摘要消息 + 保留区间」。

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
| `/import <path>` | 读取外部会话，复制 entry 到当前会话目录并打开 |
| `/export [path]` | 默认导出 JSONL；`.html` 生成独立 HTML；当前目录默认文件名 `wind-pi-session-<id>.jsonl` |
| `/clone` | 复制当前会话为新文件（fork 自身） |
| `/share` | 上传为 secret GitHub gist（`GITHUB_TOKEN`/`GH_TOKEN`），返回 URL |
| `/new` | 新建会话（`--no-session` 时仅清空上下文） |
| `/name <name>` | 设置会话名（`session_info` entry） |

会话选择器（`--resume`）：输入过滤（名称/ID/路径），`Ctrl+D` 删除，`Ctrl+R` 重命名，`Enter` 打开，`Esc` 清空过滤/关闭。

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
