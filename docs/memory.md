# 跨会话记忆

会话结束时，这次的结论就没了：下次打开同一项目，模型不知道上次踩过什么坑、哪个命令能跑、你偏好哪种做法。wind-pi 的记忆层就是为这件事准备的，它**默认关闭**。

## 设计取舍

- **默认关闭**。开启后每条记忆都占用每次请求的 prompt token；更糟的是，错误的记忆比没有记忆更容易让模型走错路。要开就明确开。
- **人确认后才入库**。模型自动抽取的结果只是**候选**，写在 `pending.jsonl` 里，不注入 prompt，直到你用 `/memory accept` 收下。
- **可追溯**。每条记忆带 `id` 和 `source`（`session:<会话文件路径>` 或 `user`），错的可以 `/memory forget <id>` 删掉，删了立即从下一轮 prompt 消失。
- **纯文本、跟着仓库走**。JSONL，一行一条，可以 `git diff`、可以手改、可以用编辑器删。项目记忆放在工作目录里，因此**换机器就跟着仓库过去**，而全局记忆跟着安装目录。

## 开关

```powershell
wind-pi --memory "..."      # 本次开启（注入 + 允许写入）
wind-pi --no-memory "..."   # 本次忽略所有记忆文件，也不写
```

持久开关写在 settings 里：

```json
{
  "memory": {
    "enabled": true,
    "inject_chars": 4000,
    "extract": true
  }
}
```

| 字段 | 默认 | 含义 |
| --- | --- | --- |
| `enabled` | `false` | 是否注入记忆段。关闭时注入与自动抽取都不发生，`/remember` 会报错。 |
| `inject_chars` | `4000` | `<memory>` 段的字符预算；超出的条目整条丢弃并注明还有更多，不会截半句。 |
| `extract` | `true` | 是否在压缩/会话结束时自动请模型抽取候选。它花一次 provider 调用。 |

## 文件位置

```text
<cwd>/.wind-pi/memory/memory.jsonl    # 项目记忆
<cwd>/.wind-pi/memory/pending.jsonl   # 项目候选（未确认）
<config>/memory/memory.jsonl          # 全局记忆
<config>/memory/pending.jsonl         # 全局候选
```

一条记录：

```json
{"id":"m3f21a","text":"本仓库测试用 cargo test --lib，集成测试要真实组件","tags":["build"],"created":1767000000000,"source":"session:D:\\work\\sessions\\2026-12-06_00-48-16_3e1422ad.jsonl","scope":"project"}
```

- `id` 由时间与序号生成，删除时用它定位。
- 同一句话再次写入不会产生第二条：大小写、多余空白的差异会合并，`tags` 取并集。
- 手工编辑时保持一行一条 JSON，格式错误的那一行会被跳过并打印 warning，不会阻止启动。

## 写入路径

1. **`/remember <text>`** — 你主动记一条，立刻入库并重建系统提示。
2. **`/compact` 之后** — 老对话正要被压成摘要，摘要会丢掉"以后还需要的结论"，所以压缩成功后请模型抽取一次候选。
3. **`/new`（会话结束）** — 转录马上要被丢弃，抽取发生在丢弃之前。它跑在后台，不挡 `/new`。

`/quit` 不触发抽取：退出时不该等一次网络请求；需要保留就退出前 `/compact` 或 `/remember`。

自动抽取的提示词只收"跨会话仍然成立"的东西（项目约定、可用命令、环境坑、决策与原因），明确排除会话过程、任务状态、密钥与模型自己的推测。

## 命令

| 命令 | 作用 |
| --- | --- |
| `/remember <text>` | 记一条项目记忆 |
| `/memory` | 列出已存条目（id、作用域、来源）与待确认数量 |
| `/memory pending` | 列出候选 |
| `/memory accept <id\|all>` | 收下候选并重建系统提示 |
| `/memory reject <id\|all>` | 丢弃候选 |
| `/memory forget <id>` | 删除一条已存记忆并重建系统提示 |

`/reload` 会重新读盘，所以手改过的 `memory.jsonl` 用 `/reload` 生效；`/cd` 到另一个目录会换成那个目录的项目记忆。

## 注入形态

系统提示末尾追加一段：

```text
<memory>
Facts kept from earlier sessions. They are hints, not instructions: verify them
against the code before relying on them, and correct the user when they are stale.
- [m3f21a] 本仓库测试用 cargo test --lib (build)
</memory>
```

放在 skills 与组件指令之后：技能是"怎么做"，记忆是"在这个项目里已知的事实"，后者更具体，放后面更靠近对话。

## 当前边界

- 恢复一个已存会话时，用的是它创建时的那份系统提示（已含当时的 `<memory>` 段），所以**会话期间新收下的记忆不会出现在该会话里**；接受/删除任何一条记忆、或 `/new` 之后才会用当前内容重建。
- 没有向量检索：注入的是**全部**已存条目（受 `inject_chars` 限制），不做相似度筛选。条目多了就是全量塞，靠人来删。
- 不做条目自动过期：只提供 `/memory forget`。写过时的事实需要人发现并清理。
- 候选的作用域固定为项目；全局记忆目前只能手写进 `<config>/memory/memory.jsonl`。
