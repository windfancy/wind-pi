# TUI 指南

## 底部状态

输入框下方显示：模型、工作目录、token/s、context 占用（`ctx 42%/128k`，百分比 + 上下文窗口长度）、in/out usage。运行中状态行显示耗时和 `Esc abort`。

## 布局

```
┌ 标题：wind-pi 版本 | 模型 | cwd | [会话名] ─────────────┐
│                                                         │
│ 转写区（可滚动，自动跟随底部）                            │
│                                                         │
│ 补全候选（仅在输入 `/` 或 `@` 时出现）                    │
│ ┌ prompt ──────────────────────────────────────────────┐ │
│ │ > 输入（多行，最多显示 8 行）                          │ │
│ └──────────────────────────────────────────────────────┘ │
│ 状态栏：running/耗时 或 Enter send | /help | 用量        │
└─────────────────────────────────────────────────────────┘
```

- 转写区：用户消息、Markdown 渲染的 assistant 文本、工具调用/结果、通知/错误。
- 补全菜单最多显示 8 行，`Up/Down`/`PageUp/PageDown` 滚动，`Enter`/`Tab` 应用选中项。
- 工具调用显示参数摘要和结果前 8 行（diff 行着色）；`Ctrl+O` 展开完整参数和输出。
- 调用行显示工具名 + 关键参数首行（`→ bash npm test`、`→ powershell Get-ChildItem src`、`→ read src/main.rs:1-200`），完整参数用 `Ctrl+O` 展开。
- 结果摘要按工具生成：read 显示 `已读/总行数`，bash / powershell 显示 `exit <code>, N lines`，edit 显示替换数，grep/find 显示匹配数，ls 显示条目数；输出正文默认显示前 8 行。
- 运行中 Enter 把输入作为 steering 排队，Enter/Alt+Enter 的排队数显示在状态栏（`queued 1s/0f`）。
- `ask_question` 打开提问面板：输入答案后 Enter，数字键直接选选项，Esc 取消。
- 设置面板/会话选择器作为居中弹层覆盖。
- 输入框下方 footer 显示模型、cwd、token/s、context 占用（`ctx <百分比>/<上下文长度>`，如 `ctx 42%/128k`）、usage 和按模型目录估算的费用（`$0.0123`，无价格时省略）。占用 ≥80% 时百分比转成警示色，这也是自动压缩的阈值。
- 输入框纵向最多显示 8 行、随光标滚动；单行超过可视宽度时按**显示列**（不是字符数）向左滚动，宽字（中文、emoji）占 2 列，光标始终停在框内。
- 字体大小属于终端；Windows 经典控制台可设置，Windows Terminal 用 `Ctrl+Plus/Minus`。

## 键位

### 输入

| 键 | 行为 |
| --- | --- |
| `Enter` | 补全打开时应用选中项；否则发送（运行中忽略） |
| `Shift+Enter` / `Ctrl+Enter` / `Ctrl+J` | 插入换行 |
| `Left` / `Right` / `Up` / `Down` | 编辑光标（跨行） |
| `Home` / `End` | 行首/行尾 |
| `Backspace` | 删除；行首合并上一行 |
| `Delete` | 删除；行尾合并下一行 |
| `Tab` | 应用补全；无补全时展开/收起最近工具输出 |
| `Ctrl+O` | 展开/收起最近工具输出 |
| `Ctrl+P` / `Ctrl+Shift+P` | 下一个/上一个模型 |
| `Shift+Tab` | 切换到下一个 thinking level |
| `Ctrl+G` | 把当前输入交给 `$VISUAL` / `$EDITOR` 编辑，返回后写回输入框（不发送） |
| `Ctrl+Up` / `Ctrl+Down` | 向上/向下滚动转写 |
| 粘贴 | 保留换行插入 |

### 外部编辑器

`Ctrl+G` 把输入框里的内容写到一个临时文件，交给 `$VISUAL`（其次 `$EDITOR`，都没设时用 `vi`，Windows 上是 `notepad`）打开；编辑器退出后把文件内容写回输入框，**不自动发送**，所以 Enter 仍是唯一下发入口。命令可以带参数（如 `code --wait`），引号内的空格不会被拆开。

三条边界：

- 临时文件在系统临时目录，名字含进程 id，Unix 上权限 0600，用完即删；
- 编辑器非零退出（如 vim 的 `:cq`）视为放弃，输入框保持原样；
- 输入超过 1 MiB 直接拒绝，避免把转写倒进文本编辑器。

运行期间输入线程会暂停读取键位，子进程结束后再恢复，并丢弃这段时间里残留的事件；终端在子进程运行期间交回给 shell（raw 模式与备用屏都退出），回来后重绘。

### 运行与退出

| 键 | 行为 |
| --- | --- |
| `Esc` | 运行中中止；补全/提问面板打开时关闭；否则清空输入 |
| `Alt+Enter` | 运行中把输入作为 follow-up 排队 |
| `Alt+Up` | 取回最近排队的消息到输入框 |
| `Ctrl+C` | 运行中中止；空闲时清空输入，再按退出 |
| `Ctrl+D` | 退出（输入为空时） |
| `Ctrl+L` | 清空转写 |

### 选择与复制

程序不捕获鼠标，终端原生的拖选、`Shift`+拖动和复制快捷键照常可用，对转写、输入框和设置字段都一样。程序不会收到任何鼠标事件，鼠标移动、点击、滚轮都不进入事件循环，也不存在「鼠标一动快捷键就失灵」。

这套状态在启动和退出时各清一次：终端的上报模式与 Windows 控制台的输入模式都会跨进程存活，旧版本（或异常退出）留下的 `?1000`/`?1002`/`?1003` 上报会让新进程被指针事件淹没，所以进入时先写 `?1000l`/`?1002l`/`?1003l`/`?1006l`/`?1015l`/`?1004l` 关掉，退出时再关一次，并额外关掉括号粘贴 `?2004l`。崩溃时由 panic hook 写同一串复位序列，异常退出不会把上报模式留给下一个程序。

Windows 上运行时还会清掉控制台的 `ENABLE_MOUSE_INPUT`（指针事件交给进程）、`ENABLE_QUICK_EDIT_MODE`（点一下进入选择、吞掉所有按键直到 `Esc`）、`ENABLE_VIRTUAL_TERMINAL_INPUT`（conhost 把 `PageUp` 拆成 `ESC [ 5 ~` 三次按键，`Esc` 触发中止/清空输入框，`[5~` 三个字符直接插进输入框）以及 raw 模式的回显/行输入位。前几项退出时恢复原值；VT 输入位例外——即使外部编辑器期间的子进程把它打开过，退出时也不交还，否则下一个客户端会继续收到转义字符而不是按键码。这里有两个坑，都已经处理：

- **句柄来源**：控制台模式必须用 `CONIN$` 改，不能用 `GetStdHandle(STD_INPUT_HANDLE)`。stdin 被重定向时它指向管道，`GetConsoleMode` 直接失败，清理会被静默跳过，而 crossterm 照样通过 `CONIN$` 读键盘——于是鼠标一拖就进选择模式、键盘全被吞。现在按名字打开 `CONIN$`，标准句柄只作为兜底。
- **共享状态**：控制台模式是窗口级共享状态，任何挂在同一窗口的进程都能改回去（模型回合里的 `powershell` 工具就会打开 VT 输入位）。所以事件循环每 100ms 复查一次，发现回显、行输入、鼠标上报、快速编辑或 VT 输入被重新打开就立刻清掉；清不掉时启动阶段会在转写里给一行提示，而不是让用户对着"键盘没反应"猜。

鼠标、焦点、按键抬起事件都不触发重绘。

转写滚动全部走键盘：`PageUp` / `PageDown`（10 行）、`Ctrl+Up` / `Ctrl+Down`（3 行）、`Ctrl+Home` / `Ctrl+End`（顶部 / 恢复跟随）。

### 工具审批（WASM 高风险工具）

风险高于 `--allow-risk` 时，运行中的工具调用会暂停并显示确认面板：

| 键 | 行为 |
| --- | --- |
| `y` / `Enter` | 只允许本次调用 |
| `o` | 本会话都允许这个工具（记住工具名，不再问） |
| `a` | 把本会话的风险上限提到这一档；会**再问一次**确认，`y` 确认、`n` / `Esc` 退回普通面板 |
| `n` / `Esc` | 拒绝；工具返回错误结果 |

`o` 和 `a` 的授权只存在于本会话：`/session new`、恢复另一个会话、以及退出程序都会清掉，下一次启动仍然从 `--allow-risk` 开始。`/clear` 只清屏幕、`/session clone` 与 `/fork` 只分叉会话文件，它们不动授权。当前授权可以用 `/tools` 查看（末尾一行 `approved this session: …`）。

一次模型回复里可以同时发出多个高风险调用，它们各自排队、按先后逐个确认，标题显示还剩几个（`approve tool (2 waiting)`）。回答一个不会影响其余请求。回合结束或中止时，所有仍在等待的请求一律按拒绝回答，所以不会有一个工具在转写已经继续之后还挂着；中止运行（`Esc`）也会同时取消等待中的审批，不必等前端响应。

审批请求通过 `UiEvent::ApprovalRequest` 进入 TUI；一次性/JSON/RPC 模式没有交互 UI，直接返回错误（错误里带 `needs_approval` 与 `needed_risk`，模型可以据此说明需要什么授权，而不是换个参数重试）。

### 滚动

转写溢出时右侧出现一列滚动条（`█` 滑块 + `│` 轨道），滑块位置即当前视口位置。

| 键 | 行为 |
| --- | --- |
| `PageUp` / `PageDown` | 滚动 10 行 |
| `Ctrl+Up` / `Ctrl+Down` | 滚动 3 行 |
| `Ctrl+Home` | 跳到转写顶部 |
| `Ctrl+End` | 回到最新一行并恢复跟随 |
| `Esc`/发送后 | 自动跟随底部 |

## 命令

| 命令 | 说明 |
| --- | --- |
| `/help` | 显示帮助 |
| `/hotkeys` | 显示当前键位 |
| `/copy` | 复制最后一条 assistant 消息到系统剪贴板 |
| `/config` / `/settings` | 设置面板 |
| `/model [id]` | 无参数打开选择器；带参数直接切换并保存（先按已配置模型名或模型 id 匹配） |
| `/fork [id]` | 从最后一条 user 消息或指定 entry 分叉 |
| `/scoped-models [patterns]` | 查看/设置 Ctrl+P 循环的模型范围 |
| `/reload` | 重新加载 settings、资源、主题和键位 |
| `/models [filter]` | 同一选择器（已配置模型 + 从预设新建），可预填过滤词 |
| `/thinking [level]` | 查看/设置 thinking level |
| `/theme [name|path]` | 内置名、`themes/<name>.json` 或 JSON 文件路径 |
| `/compact` | 手动压缩上下文（异步，完成后通知） |
| `/session` | 显示会话路径、名称、用户消息数 |
| `/session list` | 列出当前目录最近的 10 个会话（带短 id，`*` 标当前） |
| `/session continue` | 切到最近使用的另一个会话 |
| `/session <id>` | 切到指定 id 的会话（给 id 前缀即可，`/session list` 里那 8 位就够） |
| `/session resume` | 打开会话选择器 |
| `/session new` | 新建会话并清空转写/上下文 |
| `/session rename <name>` | 查看/设置会话名（无参数为查看） |
| `/session clone` | 复制当前会话 |
| `/session export [path]` | 导出 JSONL 或 HTML |
| `/session import <path>` | 导入会话并打开 |
| `/session share` | 上传为 secret GitHub gist |
| `/session instances` | 列出最近 5 分钟内写过这个库的进程 |
| `/session summary [edit]` | 本会话的短期记忆摘要（下一轮注入的那段）；`edit` 用 `$EDITOR` 改写 |
| `/tree` | 打开交互式会话树（输入过滤，Enter checkout，Esc 关闭） |
| `/tree <id>` | checkout 到 entry |
| `/tree-summary <id>` | 生成分支摘要后 checkout |
| `/tools` | 列出工具及启用状态 |
| `/tools on|off <names>` | 启用/禁用工具，下一轮生效 |
| `/plan` | 列出当前计划的目标、节点、状态；没有计划时说明需要 `--planner recursive` |
| `/goal` | 切换 goal 模式（开↔关），开启时自动设为 `recursive` + 分析并保存 |
| `/goal on\|off\|status` | 显式开关或查看状态；goal 模式以「完成定义」为终点，未达成则重规划 |
| `/components` | 列出 WASM 组件、工具和风险档 |
| `/mcp` | 列出 MCP 服务器、工具数、错误 |
| `/mcp reload` | 重连 MCP 服务器并替换其工具 |
| `/trust` | 显示当前项目的信任状态 |
| `/trust on|off` | 授予或撤销项目信任 |
| `/cd <dir>` | 切换工作目录（会话仍绑定原目录） |
| `/clear` | 清空转写 |
| `/exit` / `/quit` | 退出 |

`!command` 前缀：执行 shell 命令，把输出作为 user 消息加入上下文（不请求模型）。`@path` 引用：提交时展开文件/目录内容，图片作为附件。

## 补全

- `/` 开头：命令候选（前缀过滤）。
- `/thinking `、`/theme `、`/model `：参数候选。
- `@` 开头：当前目录（或 `@dir/`）下的文件/目录候选；目录带 `/`。
- `Up`/`Down`/`PageUp`/`PageDown` 选择、`Enter`/`Tab` 应用、`Esc` 关闭；候选列表最多显示 8 行并跟随选中项滚动。

## 主题

`dark`（默认）、`light`、`none`（无颜色）。通过 `/theme`、settings `theme` 或 `WIND_PI_THEME` 设置。颜色用于：标题/边框（accent）、正文、dim、错误、用户、工具、代码、diff 增删。

## 设置面板

`/config` 或 `/settings` 打开，`Tab`/`Shift-Tab` 换页，共 6 页：Model、Tools & extensions、Scope & permission、Session & output、Memory、Interface。字段：Profile、Model、Provider、Base URL、API Key、Max tokens、Temperature、Context tokens、Thinking、Max turns、Compaction、Reserve tokens、Keep recent、Scoped models、Work dir、Session dir、Mode、Memory（开关）、Auto L1/L2、Inject daily、Eval mode、Eval turns、Inject tokens、Long-term tok、Inject chars、Session tokens、Daily tokens、Days inject、Theme、Font size (px)、Verbose。

- `Profile` 一行选的是**已配置模型**：输入已有名字并 `Enter`，模型、端点、Key、上下文一起换掉；输入一个**新名字**则以当前这套值新建一条（这就是把本地模型存下来的地方，见 [configuration.md](configuration.md#已配置模型-model-profiles)）。
- `Model`/`Base URL`/`API Key`/`Context tokens` 四行是选中那条的镜像：改完保存会写回该条目。清空 `Profile` 就退回自定义（这四行只影响当前配置，不进条目列表）。

## 模型选择器

`/model` 和 `/models` 打开选择器，分两级：

- 第一级是已配置模型（`*` 标记当前生效的那个）：直接输入过滤名字/模型名/端点，`Enter` 整套生效并保存，`Esc` 关闭。列表末尾两行动作：`+ 从预设新建…`（进第二级，挑一个内置模型后自动建条目并把面板停在 API Key 一行）和 `+ 自定义新建…`（直接开面板，在 `Profile` 一行起个名字）。
- 第二级是内置预设列表，显示 id、provider、上下文窗口和 reasoning 标记；`Esc` 退回第一级。
- 在已配置列表上按 `Delete` 删掉高亮的那条（删的正好是当前生效的，就退回自定义，扁平字段不动）。
- 还没配过任何模型时（全新安装）直接打开第二级，免得面对空列表。
- `/models <text>` 打开时带上过滤词；`/model <name|id>` 直接切换：名字匹配已配置模型就用它，模型 id 命中已配置条目就用那条，命中内置目录则新建一条。
- `Ctrl+P` / `Ctrl+Shift+P` 循环已配置模型；一条都没配时退回内置目录循环。

## 资源、MCP 与记忆命令

| 命令 | 作用 |
| --- | --- |
| `/skills` | 列出已加载的 skills（`/skill:<name>`）与 prompt templates |
| `/mcp` | 列出 MCP 服务器、工具数量、启动错误或 disabled 状态 |
| `/remember <text>` | 记一条项目记忆（未开启 memory 时报错） |
| `/memory` | 列出已存记忆（id、作用域、来源）与待确认候选数量 |
| `/memory pending` | 列出候选；`accept <id\|all>`、`reject <id\|all>`、`forget <id>` 修改它 |
| `/memory long\|session\|day [date]\|stats\|recall <text>` | 分别看 L3、L1、L2、四层统计、跨层搜索 |
| `/memory recall <text>` | 搜索之外还把本会话摘要与最近几天带进**下一次**请求（一次性，之后自动关闭；`memory-inject-daily` 可否决） |
| `/memory session edit`、`/memory day [date] edit` | 用 `$VISUAL`/`$EDITOR` 改那份摘要（L1 写回前校验 JSON） |
| `/memory note <text>` | 往今天的 L2 追加一条 Highlights |
| `/memory eval-now` | 空闲时立刻跑一次分层评估（看 `eval-mode` 与轮次会推迟的场景） |
| `/session summary [edit]` | 同一份 L1 摘要的入口，放在 `/session` 下 |

- `Tab`/`Up`/`Down` 切换字段，直接输入，`Backspace` 删除。
- `Enter` 保存到配置（校验失败时显示错误并保持面板）。
- `Esc` 取消。
- API key 非当前字段时掩码显示。
- Font size 只对经典 Windows 控制台生效；Windows Terminal 会提示使用终端自身快捷键/设置。

记忆的使用方式、文件格式与写入时机见 [memory.md](memory.md)。收下、删除或新增一条记忆后会**重建**系统提示（而不是追加），所以同一个会话里 `<memory>` 段不会叠两份。

## 会话选择器

`/session resume` 且存在多个会话时打开：

- 输入字符过滤（名称/ID/路径），`Backspace` 删除过滤字符，`Esc` 先清空过滤再关闭。
- `Up`/`Down` 移动，`Enter` 打开。
- `Ctrl+D` 删除选中会话（文件删除）。
- `Ctrl+R` 重命名（输入新名，`Enter` 保存，`Esc` 取消）。

## 中止语义

- `Esc`/`Ctrl+C` 设置取消令牌：流式读取立即停止；工具执行被取消时进程树被杀死。
- 取消时为未完成的 tool call 补 `error` 结果（`Tool execution aborted`），保持 transcript 合法（每个 tool call 都有 result）。
- 已显示的部分文本保留；未完成的 assistant 消息不写入会话。

## 恢复与显示

- 恢复会话时把历史消息重建到转写区：用户文本、assistant 文本（Markdown）、工具调用/结果摘要。
- 恢复后 system prompt 使用会话中记录的那条（若存在）。
- 历史中的工具结果详情（`detail`）保留，可由 `Tab` 展开。

## 已知限制

- 没有应用内鼠标点击/高亮选择，也没有鼠标捕获；选择复制与滚动全走终端原生能力与键盘，见「选择与复制」。
- 没有语法高亮、图片在终端内渲染。
- 输入历史（上下键切换历史命令）未实现；`Up`/`Down` 用于光标移动。
- `Tab` 的“展开工具输出”与补全共用；补全打开时优先补全。
