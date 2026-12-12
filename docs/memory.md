# 跨会话记忆

会话结束时，这次的结论就没了：下次打开同一项目，模型不知道上次踩过什么坑、哪个命令能跑、你偏好哪种做法。wind-pi 的记忆层就是为这件事准备的，它**默认关闭**。

## 设计取舍

- **默认关闭**。开启后每条记忆都占用每次请求的 prompt token；更糟的是，错误的记忆比没有记忆更容易让模型走错路。要开就明确开。
- **人确认后才入库**。模型自动抽取的结果只是**候选**，写在 `pending.jsonl` 里，不注入 prompt，直到你用 `/memory accept` 收下。
- **可追溯**。每条记忆带 `id` 和 `source`（`session:<会话 id>#<第几次评估>` 或 `user`），错的可以 `/memory forget <id>` 删掉，删了立即从下一轮 prompt 消失。
- **纯文本、跟着仓库走**。JSONL，一行一条，可以 `git diff`、可以手改、可以用编辑器删。项目记忆放在工作目录里，因此**换机器就跟着仓库过去**（首次写入时 wind-pi 会在 `.wind-pi/` 里留一个 `.gitignore`，把缓存挡在外面、把 `memory/` 留在里面），而全局记忆跟着安装目录。
- **可以中途开关**。`/memory on|off` 对本次会话生效：关掉之后不再注入、不再写入，已加载的条目仍留在内存里，`/memory` 照旧列得出来。
- **新的优先**。注入按 `created` 倒序，预算不够时先丢最老的条目：过时的事实最该被挤出去。
- **预算按 token 算**。一个汉字约一个 token，按字符算会让中文条目实际占用的上下文是预算的四倍。
- **两个实例不互相覆盖**。写入前先取目录租约、重读磁盘再合并，A 存的条目不会被 B 的旧副本抹掉。

## 开关

```powershell
wind-pi --memory "..."      # 本次开启（注入 + 允许写入）
wind-pi --no-memory "..."   # 本次忽略所有记忆文件，也不写
```

两个都作用于本次进程。区别在于 `--no-memory` 是**硬关闭**：文件既不读也不写，`/memory on` 也打不开它。什么都不加时记忆是「关但可开」——不读盘，`/memory on` 立刻读盘并注入。

持久开关写在 settings 里：

```json
{
  "memory": {
    "enabled": true,
    "inject_tokens": 1000,
    "eval_mode": "task"
  }
}
```

| 字段 | 默认 | 含义 |
| --- | --- | --- |
| `enabled` | `false` | 是否注入记忆段。关闭时注入与自动评估都不发生，`/remember` 会报错。`/memory on` 可在会话内临时覆盖它。 |
| `inject_tokens` | 未设置 | `<memory>` 段的 **token** 预算；超出的条目整条丢弃并注明还有更多，不会截半句。 |
| `inject_chars` | `4000` | 旧字段，仅兼容保留：按 4 字符 = 1 token 折算后当作 `inject_tokens` 用（默认折算为 1000 token）。 |
| `eval_mode` | `task` | 何时请模型评估四层：`off` / `task`（任务结束、压缩之后、会话结束）/ `turn`（run 内每 N 轮）。**它是唯一的抽取开关**，压缩与会话结束都走同一个评估器。 |

`<memory>` 段整体装不进 section 预算时会被整段放弃；反过来，它不会被 `<skills>` 挤掉——section 预算先分给「保留」段（工具规则与记忆），技能列表是唯一可以被丢弃的那个。

## 文件位置

```text
<cwd>/.wind-pi/memory/
  long-term.jsonl               # 项目记忆（L3）
  pending.jsonl                 # 项目候选（未确认）
  sessions/<id>.summary.json    # 短期摘要（L1）
  sessions/index.jsonl          # L1 索引
  days/YYYY-MM-DD.md            # 每日摘要（L2）
  state.json                    # 评估游标与失败记录
<config>/memory/long-term.jsonl # 全局记忆
<config>/memory/pending.jsonl   # 全局候选
```

旧名 `memory.jsonl` 只在首次启动时迁移成 `long-term.jsonl`，保留一个版本只读兼容。

`.wind-pi/` 里还放着 `wasmtime-cache` 这种可丢弃的缓存。为了不让 `git check-ignore .wind-pi/` 一棍子把记忆也挡掉，wind-pi 首次写入项目记忆时会放一个 `.wind-pi/.gitignore`（已有的不会覆盖）：

```gitignore
*
!.gitignore
!memory/
!memory/**
```

一条记录：

```json
{"id":"m3f21a","text":"本仓库测试用 cargo test --lib，集成测试要真实组件","tags":["build"],"created":1767000000000,"source":"session:D:\\work\\sessions\\2026-12-06_00-48-16_3e1422ad.jsonl#p481203-0","scope":"project"}
```

- `id` 由时间与序号生成。候选的 id 形如 `p481203-0`，被 `/memory accept` 收下后**沿用同一个 id**，所以待确认列表里看到的 id 就是之后 `/memory forget` 要用的那个。
- `source` 末尾的 `#<id>` 指向产生这条记忆的候选，`git log` 顺着会话文件能追回去。
- 同一句话再次写入不会产生第二条：大小写、多余空白的差异会合并，`tags` 取并集。
- 手工编辑时保持一行一条 JSON，格式错误的那一行会被跳过并打印 warning，不会阻止启动。

## 写入路径

1. **`/remember <text>`** — 你主动记一条，立刻入库并重建系统提示。
2. **任务结束（`PromptDone`）** — 一轮任务跑完是最自然的边界：评估器一次请求同时产出 L3 候选、L1 会话摘要与 L2 当日摘要。`eval_mode=task` 每次都评估，`turn` 只在轮次到间隔时才评估。
3. **`/compact` 之后** — 老对话正要被压成摘要，摘要会丢掉"以后还需要的结论"，所以压缩成功后立刻用**压缩后的转录**评估一次。
4. **`/session new`（会话结束）** — 转录马上要被丢弃，评估发生在丢弃之前。它跑在后台，不挡 `/session new`。
5. **`wind-pi "..."` 一次性模式** — 没有斜杠命令可打，所以在运行结束后评估并落盘，stderr 上提示 `N memory candidate(s) staged`。
6. **`/memory eval-now`** — 手动补一次（跳过 `eval-mode=off` 与轮次间隔）。

以上全部走**同一个评估器**（`memory::eval`）：一次 provider 调用，一份 JSON 四段输出，一份待审队列。旧的两段式「extract 抽取 + 分层评估」已合并，压缩、会话结束与一次性结束不再各调一次模型。

`/quit` 不触发评估：退出时不该等一次网络请求；需要保留就退出前 `/compact`、`/memory eval-now` 或 `/remember`。

**每次评估只读上次之后的新消息**。`state.json` 里的游标记着绝对消息下标，评估拿 `messages[last_message_index..]`；同一段对话不会被问第二遍，两次任务紧挨着结束时第二次没有新消息就直接跳过。换会话时游标重置（`last_session_id` 不匹配），压缩后消息变短也会从头读（旧下标已经越过末尾）。未评估的轮次不会丢，它们留在增量里等下一次。

`eval_mode` 决定**什么时候**读：

- `task`：每个任务边界（跑完、压缩后、会话结束）都评估。
- `turn`：只有会话的用户轮次数是 `eval_every_turns` 的倍数时才评估，没到间隔的轮次留给下一次。它比 `task` 便宜，代价是记忆最多迟 N 轮才落盘。
- `off`：不自动评估，只剩注入与 `/remember`。

评估失败时游标不前进（下次边界重读同一批消息，钱不会白花），同时把失败写进 `state.json` 的 `retry_queue`（同一会话只留一条、最多 5 条、24 小时后自动淘汰），`/memory stats` 会列出"N 个任务失败，最近原因"。写成功即清掉该会话的记录。

自动评估的提示词只收"跨会话仍然成立"的东西（项目约定、可用命令、环境坑、决策与原因），明确排除会话过程、任务状态、密钥与模型自己的推测。L3 候选只是候选，要 `/memory accept` 才入库。接受之后当天 L2 的 `## Promoted` 会记下这个 id，`/memory day` 能看到"今天升级了哪些条"。

转录超过预算（上下文的 1/8）时保留开头与结尾、丢掉中段并在正文里留一行 `[... omitted to fit the extraction budget ...]`：开头通常是任务定义，结尾是结论，中间是工具输出。不截断的话，长会话会把请求撑爆，用户只看到一条 provider 报错。增量读取让这一步只在一次任务本身就很长时才发生。

待确认队列有上限：超过 32 条时丢最旧的，候选放着超过 14 天则在下次加载时清理。没人看的队列不叫队列。

## 命令

| 命令 | 作用 |
| --- | --- |
| `/remember <text>` | 记一条项目记忆 |
| `/memory` | 列出状态、已存条目（id、作用域、来源）与待确认数量 |
| `/memory on` | 本次会话打开记忆；首次打开才读盘 |
| `/memory off` | 本次会话关闭记忆（不注入、不写入，条目仍可列出） |
| `/memory long` | 等同于 `/memory`：长期层（L3） |
| `/memory session` | 本会话的短期摘要（L1），下一轮会注入的那段 |
| `/memory session edit` | 用 `$VISUAL`/`$EDITOR` 改写这份摘要；JSON 不合法则不写 |
| `/session summary` | 同上，入口放在 `/session` 下 |
| `/session summary edit` | 同上 |
| `/memory day [YYYY-MM-DD]` | 某天的每日摘要（L2），默认今天 |
| `/memory day [date] edit` | 用编辑器改那天的 Markdown 文件 |
| `/memory note <text>` | 往今天的 L2 追加一条 Highlights |
| `/memory stats` | 四层的条数与 token 预算、评估频率、失败待重试数 |
| `/memory recall <text>` | 同时搜 L1、L2、L3，并把本会话摘要与最近几天带进下一次请求 |
| `/memory eval-now` | 立刻跑一次分层评估（忽略 `eval-mode=off` 与轮次间隔） |
| `/memory pending` | 列出候选 |
| `/memory find <text>` | 按正文或标签搜索 |
| `/memory edit <id> <text>` | 改写一条记忆，保留原 id 与来源 |
| `/memory accept <id\|all>` | 收下候选并重建系统提示 |
| `/memory reject <id\|all>` | 丢弃候选 |
| `/memory forget <id>` | 删除一条已存记忆并重建系统提示 |

列表里每条记忆带一个「多久没被注入过」的标记（`unused Nd`）：从没进过 prompt 的从创建时间算起，用来发现已经没用了的事实。

## 设置

设置面板的 `Memory` 页（`wind-pi config keys memory` 看取值与默认值）把行为参数都摆在明面上，不必手改 `config.json`：

| 键 | 默认 | 作用 |
| --- | --- | --- |
| `memory-enabled` | `false` | 注入与写入的总开关；`--memory` 可临时打开 |
| `memory-auto-write` | `true` | 任务结束后是否**写** L1/L2；关掉后照样评估、照样收候选，只是不落 L1/L2 |
| `memory-inject-daily` | `true` | 允许 L2 段进入 prompt 的闸门；L2 只在 recall 时注入，这是那道门的保险 |
| `memory-eval-mode` | `task` | 评估时机：`off` / `task`（任务结束 + 压缩之后 + 会话结束）/ `turn`（每 N 个用户轮次一次）。它也是唯一的抽取开关，没有第二个「extract」键 |
| `memory-eval-every-turns` | `3` | `turn` 模式的用户轮次间隔；1 表示每个任务都评估 |
| `memory-long-term-tokens` | 空 | L3 预算（与 `memory-inject-tokens` 是同一个数，空 = 由 `inject-chars` 换算） |
| `memory-inject-tokens` | 空 | 同一预算的旧名字；两个键写同一个值，写哪个都生效 |
| `memory-inject-chars` | `4000` | 字符预算的旧口径；只在两个 token 键都为空时生效，写它会清空它们（8000 字符 = 2000 token） |
| `memory-session-tokens` | `600` | L1 段预算 |
| `memory-daily-tokens` | `500` | L2 段预算 |
| `memory-days-to-inject` | `3` | recall 时带上最近几天；`0` 表示不带任何一天 |

`memory-auto-write` 和 `memory-inject-daily` 管的是两件事：前者决定**写不写** L1/L2，后者决定 recall 时**能不能注入** L2。把它们合成一个键会让人以为关掉了写，实际只是关掉了注入。

L3 的预算只有一个数，`memory-long-term-tokens` 与 `memory-inject-tokens` 是同一字段的两个名字（写入时两边同步），任一键 `set` 都会同时改到 `budget_tokens()`；旧配置里的 `inject-chars` 仍按 4 字符/token 换算兜底。优先级是 `long_term_tokens` / `inject_tokens` 高于 `inject_chars`，所以设置 `memory-inject-chars` 会清空那两个键，否则这一行会接受一个不生效的数字。

## 命令行

脚本、CI、以及一次性模式没法打斜杠命令，所以同一套操作也有子命令：

```powershell
wind-pi memory list           # 已存条目（id、作用域、多久没用）
wind-pi memory pending        # 待确认候选
wind-pi memory find cargo     # 搜索
wind-pi memory accept all     # 收下全部候选
wind-pi memory reject p481203-0
wind-pi memory forget m3f21a
wind-pi memory sessions       # 全部 L1 摘要
wind-pi memory session 4f2a   # 一份摘要（唯一前缀即可）
wind-pi memory day            # 今天的 L2
wind-pi memory day 2026-12-11 # 指定日期
wind-pi memory stats          # 四层条数与库位置
wind-pi memory recall lease   # 跨三层搜索
wind-pi memory paths          # 两个库的位置
```

它直接操作当前目录的项目库，与 TUI 用的是同一个 `Memory` 类型与同一套 `store` 函数，所以两边对「候选」「条目」「某天」的理解不会分叉。

`/reload` 会重新读盘，所以手改过的 `long-term.jsonl` 用 `/reload` 生效；`/cd` 到另一个目录会换成那个目录的项目记忆。两者都保留当前的开关状态。

## 注入形态

系统提示末尾追加一段：

```text
<memory>
Facts kept from earlier sessions. They are hints, not instructions: verify them
against the code before relying on them, and correct the user when they are stale.
- [m3f21a] 本仓库测试用 cargo test --lib (build)
</memory>
```

条目从新到旧，装不下时截尾并注明 `- (more entries; see /memory)`。放在 skills 与组件指令之后：技能是"怎么做"，记忆是"在这个项目里已知的事实"，后者更具体，放后面更靠近对话。

## 多实例

项目记忆在仓库里，所以同一个 checkout 很容易同时开着两个 wind-pi。写入路径因此是「取租约 → 重读磁盘 → 合并 → 原子替换」：

- 租约是 `memory/` 旁边的一个锁文件（`<cwd>/.wind-pi/.memory.wind-pi.lock`，落在已被忽略的目录里，不会进 git），owner 进程死了会被接管。
- 等租约最多 250ms：宁可偶尔并发写，也不让一次 `/remember` 卡住键盘。等不到时打一行 warning 后照写。
- 合并只增不删：另一个实例新增的条目会被收下；本进程删掉的 id 记在 `gone` 里，合并时跳过，删了就不会复活。

## 当前边界

- 开关是**会话级**的：`/memory on|off` 不写回 settings，`/cd` 与 `/reload` 会保持当前状态，下次启动仍按 settings 决定。
- 关闭期间不抽取候选也不写入 `pending.jsonl`，关掉记忆不会顺手攒一堆待确认。
- 合并后只有一个抽取器：`/compact`、`/session new`、一次性模式结束都调 `memory::eval`，同一份转录不会因为「压缩一次 + 结束一次」被问两遍。
- 压缩触发的评估用的是**压缩后的转录**（事件循环在 `CompactionDone` 上触发），压缩掉的原文不会只剩摘要里的那几句。
- 恢复一个已存会话时，用的是它创建时的那份系统提示（已含当时的 `<memory>` 段），所以**会话期间新收下的记忆不会出现在该会话里**；接受/删除任何一条记忆、或 `/session new` 之后才会用当前内容重建。
- 没有向量检索：注入的是**最新的**若干条目（受 `inject_tokens` 限制），不做相似度筛选。条目多了就是全量塞，靠人来删。
- 已存条目不会自动过期（只有候选会）：`/memory` 里的 `unused Nd` 是提示，不是清理。写过时的事实需要人发现并清理。
- 候选的作用域固定为项目；全局记忆目前只能手写进 `<config>/memory/long-term.jsonl`。

## 四层记忆数据契约

四层记忆是上面「跨会话事实库」的扩展。本节先冻结数据形状，代码实现必须与此一致。

### 层次与职责

| 层 | 名称 | 职责 | 落盘 | 注入 |
| --- | --- | --- | --- | --- |
| L0 | session 原始记录 | 完整消息、工具调用与结果 | `sessions/`（现有 SessionStore） | 不注入，仅作抽取与检索源 |
| L1 | 短期记忆 | 按 session 的摘要与索引 | `memory/sessions/<id>.summary.json` + `index.jsonl` | 启动或重建系统提示时注入一次，之后随系统提示携带 |
| L2 | 每日记忆 | 按天的摘要与决策 | `memory/days/YYYY-MM-DD.md` | 仅 recall（`/memory recall`、`wind-pi memory recall`），受 `memory-inject-daily` 与 `memory-daily-tokens` 约束 |
| L3 | 长期记忆 | 习惯、约定、经验、事实 | `memory/long-term.jsonl`（项目/全局） | 常驻 `<memory>` 段，硬预算 |

### 目录布局

```text
<cwd>/.wind-pi/memory/
  long-term.jsonl              # L3，项目
  pending.jsonl                # 候选，沿用
  sessions/<id>.summary.json   # L1
  sessions/index.jsonl         # L1 索引，一行一个 session
  days/YYYY-MM-DD.md           # L2，人可读
  state.json                   # 评估游标 + schema 版本
<config>/memory/long-term.jsonl  # L3，全局
```

旧 `memory.jsonl` 在首次启动时迁移为 `long-term.jsonl`，保留旧名只读兼容一个版本。

### 数据结构

所有时间戳为毫秒 epoch，id 为短字符串，字段顺序按 serde 默认值兼容旧文件（新增字段全部 `#[serde(default)]`）。

```text
MemoryKind      = Habit | Convention | Experience | Fact
SourceRef       = { session_id: String, date: String(YYYY-MM-DD), turn: usize,
                    kind: String("user"|"extract") }   // "extract" 保留旧值：评估器写出的候选沿用同一标记
LongTermEntry   = { id, text, kind: MemoryKind, tags: Vec<String>, scope: Project|Global,
                    created, updated, last_used: Option<i64>, source: SourceRef,
                    pinned: bool, superseded_by: Option<String>, expires_at: Option<i64> }
KeyTurn         = { turn: usize, note: String }
SessionMemory   = { session_id, created, updated, goal: String, outcome: String,
                    decisions: Vec<String>, open_questions: Vec<String>, artifacts: Vec<String>,
                    key_turns: Vec<KeyTurn>, keywords: Vec<String>, source_messages: usize }
DailySessionLine= { session_id: String, one_line: String }
DailyMemory     = { date: String(YYYY-MM-DD), sessions: Vec<DailySessionLine>,
                    highlights: Vec<String>, decisions: Vec<String>,
                    carried_forward: Vec<String>, promoted: Vec<String>(升级到 L3 的 id), updated }
EvalCursor      = { schema_version: u32(=1), last_session_id, last_turn, last_message_index,
                    last_eval_at: i64, retry_queue: Vec<EvalRetry> }
Evaluation      = { long_term: Vec<LongTermOp>, session: Option<SessionPatch>,
                    daily: Option<DailyPatch>, skip: Vec<SkipItem> }
LongTermOp      = Add{text, kind, tags} | Update{id, text, kind?, tags?} | Delete{id, reason}
SkipItem        = { what: String, reason: String }
```

`LongTermEntry` 与现有 `MemoryEntry` 的关系：前者是后者的超集；迁移时 `kind` 默认 `Fact`，`source` 由旧字符串拆出，缺字段补默认值。

### L2 文件格式

`days/YYYY-MM-DD.md` 用固定小节标题，缺小节视为空，便于手改与 `git diff`：

```markdown
# 2026-12-12

## Sessions
- <session-id> 一句话摘要

## Highlights
- 要点

## Decisions
- 决策与原因

## Carried forward
- 遗留事项

## Promoted
- p481203-0  （今天从候选队列收进 L3 的 id，由 `/memory accept` 写入）
```

`## Promoted` 是唯一由人触发的小节：评估器不写它，`/memory accept` 收下候选时把 id 追加到今天，所以 `git log` 能回答"这条长期记忆是哪天被承认的"。

### 不一致处理

- 模型返回未知 `id` 的 `Update`/`Delete` → 降级到 `skip`，不写盘。
- 命中脱敏（token/password/key/连接串）的条目 → 丢弃并记入 `skip`，不静默改写。
- L1 同 session 两次写入按 `session_id` 合并；L2 同日按条目 key 去重并保序；L3 沿用 `same_text()` 去重。
- 多实例写入沿用 `FileLease`（250ms）：L1 按 session_id、L2 按条目 key 合并，L3 沿用只增不删 + `gone` 墓碑。
- L3 硬上限默认 200 条，按 `pinned > last_used > created` 淘汰，淘汰写入 notice（不静默删除）。

## 验收矩阵

端到端断言在 `tests/memory_layers.rs`，跑的是「模型回复 → 解析 → 落盘 → 读回 → 注入」这条真实路径，全程不调用 provider；单点行为由各模块的单测覆盖。

| 编号 | 要验的事 | 落点 |
| --- | --- | --- |
| A1 | L3 事实在重启后仍在，并进入 `<memory>` 段 | `a_turn_lands_in_every_layer_and_the_prompt_carries_them_in_order`、`remembers_writes_and_reloads` |
| A2 | L3 候选先入 `pending.jsonl`，未接受前不注入 | 同上（`pending()` 与 `prompt_section_grouped` 断言）、`candidates_are_staged_until_accepted` |
| A3 | L1 按 session 落盘；二次评估是合并不是覆盖 | 同上 + `a_later_session_patch_keeps_earlier_fields` |
| A4 | L2 按天落盘，同 session 只有一行，重复要点不叠加 | 同上 + `writing_a_day_twice_deduplicates` |
| A5 | prompt 顺序 L3 → L1 → L2，各自受预算约束 | 同 A1（段索引断言）、`the_section_is_budgeted_and_says_when_it_is_cut` |
| A6 | `--no-memory` 不读不写，开关也不能翻回 | `a_no_memory_run_neither_reads_nor_writes`、`no_memory_refuses_to_be_switched_on` |
| A7 | 凭据不进任何层，拒绝理由留痕于 `skips.jsonl` | `a_credential_never_reaches_any_layer`、`catches_common_credential_shapes` |
| A8 | 同一份评估应用两次不产生重复 | `applying_the_same_evaluation_twice_changes_nothing` |
| A9 | 两个进程写同一库，双方事实都在（含旧快照写回） | `two_processes_writing_one_store_keep_both_facts` |
| A10 | 任一层写失败则评估失败，游标不推进 | `the_cursor_advances_only_when_every_write_succeeded` |
| A11 | `memory-auto-write=false` 只停写入，不动候选队列 | `the_write_switch_stops_layers_without_touching_the_review_queue`、`a_run_that_may_not_write_layers_still_stages_candidates` |
| A12 | L2 只在 recall 那一次注入，`inject-daily` 可否决 | `daily_memory_is_injected_only_on_a_recall_and_only_when_allowed` |
| A13 | `turn` 模式按用户轮次触发，未到间隔的轮次留到下次 | `turn_mode_fires_once_every_n_user_turns`（判定层；`PromptDone` 的接线靠事件循环保证，未做端到端） |
| A14 | 长转录在进评估请求前被窗口化，不会撑爆请求 | `a_long_transcript_is_windowed_into_the_evaluation_prompt`、`a_long_transcript_is_windowed_before_it_is_sent` |
| A15 | 只有一个抽取器：`memory-extract` 键已不存在 | `memory_is_its_own_panel_page`（断言 `SettingKey::parse("memory-extract")` 为 `None`） |
| A16 | 第二次评估只读上次之后的新消息；换会话和压缩后从头读 | `a_second_evaluation_only_reads_the_new_messages`、`only_messages_after_the_cursor_are_new` |
| A17 | 评估失败留一条可查记录，成功即清、24 小时后淘汰 | `a_failure_is_one_line_per_source_and_expires`、`a_successful_apply_clears_this_sessions_failure_only` |
| A18 | `accept` 把 id 记进当天 L2 的 `Promoted` | `accepting_a_candidate_records_it_as_promoted_today` |
| A19 | recall 要求每个词都命中；keywords 与 key_turns 可搜但不进注入 | `search_needs_every_word`、`key_turns_are_injected_but_keywords_are_not` |
| A20 | `days-to-inject=0` 真的不带 L2；`inject-chars` 是可设置的键且让位于 token 预算 | `zero_days_carries_no_daily_section`、`memory_is_its_own_panel_page`（11 键）与 settings 的 memory 用例 |

A9 的子进程先读盘、等父进程写完、再基于**已过期**的快照落盘——若写入是整体替换而非合并，父进程的事实会被吞掉，这正是要防的丢写窗口。

已知边界：

- `apply` 是分步写的，L2 失败时 L3 候选已经 stage、L1 可能已写，属于部分写；游标不推进意味着下一轮会重做，L1/L2 的合并语义与 L3 的 `same_text` 去重会把重做变成幂等。
- `retry_queue` 只负责**让你看见**失败，不主动重跑：真正的重试是"游标不前进 + 下次边界重读同一批消息"。超过 24 小时的记录会被淘汰，因为那时对应的转录多半已经压缩或删掉了。
- 增量依赖"消息只追加"：压缩会替换掉旧轮次，消息数变短，那一次评估从头读（代价是一次全量评估，收益是压缩前的事实没丢）。
- 真机交互终端（设置面板 Memory 页翻页、`$EDITOR` 编辑 L1/L2）仍只有 submit 层单测，未做手工点验。

