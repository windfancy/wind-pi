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
- 结果摘要按工具生成：read 显示 `已读/总行数`，bash 显示 `exit <code>, N lines`，edit 显示替换数，grep/find 显示匹配数，ls 显示条目数。
- 运行中 Enter 把输入作为 steering 排队，Enter/Alt+Enter 的排队数显示在状态栏（`queued 1s/0f`）。
- `ask_question` 打开提问面板：输入答案后 Enter，数字键直接选选项，Esc 取消。
- 设置面板/会话选择器作为居中弹层覆盖。
- 输入框下方 footer 显示模型、cwd、token/s、context 占用（`ctx <百分比>/<上下文长度>`，如 `ctx 42%/128k`）、usage 和按模型目录估算的费用（`$0.0123`，无价格时省略）。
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
| `Ctrl+Up` / `Ctrl+Down` | 向上/向下滚动转写 |
| 粘贴 | 保留换行插入 |

### 运行与退出

| 键 | 行为 |
| --- | --- |
| `Esc` | 运行中中止；补全/提问面板打开时关闭；否则清空输入 |
| `Alt+Enter` | 运行中把输入作为 follow-up 排队 |
| `Alt+Up` | 取回最近排队的消息到输入框 |
| `Ctrl+C` | 运行中中止；空闲时清空输入，再按退出 |
| `Ctrl+D` | 退出（输入为空时） |
| `Ctrl+L` | 清空转写 |

### 选择复制

默认不启用鼠标捕获；直接用终端拖选和终端复制快捷键复制屏幕、输入框和设置字段。需要鼠标滚轮时按 `F4` 开启捕获——终端从此把鼠标事件交给应用，原生拖选让位给滚轮滚动。

捕获只上报「按住按键时的拖拽」（`?1002`），不订阅悬停移动（`?1003`）。全移动上报会让终端每秒吐出几百个事件，事件循环来不及处理时按键就排在后面，表现成快捷键失灵。

开启捕获后要临时选择文本，按住 `Shift` 拖动：Windows Terminal、iTerm2、mintty 会把这组事件留给终端自己处理；旧的控制台窗口（conhost，直接从 `cmd.exe` 启动的那种）不支持，因为捕获期间它关闭了 QuickEdit，只能先按 `F4` 关掉再选。

开关状态常显在底部状态行最左侧（`mouse on  F4` / `mouse off  F4`），不需要靠记忆判断当前模式。

关闭捕获时滚轮不会滚动转写，改用 `PageUp` / `PageDown` 或 `Ctrl+Up` / `Ctrl+Down`。

### 工具审批（WASM 高风险工具）

风险高于 `--allow-risk` 时，运行中的工具调用会暂停并显示确认面板：

| 键 | 行为 |
| --- | --- |
| `y` / `Enter` | 允许本次调用 |
| `n` / `Esc` | 拒绝；工具返回错误结果 |

审批请求通过 `UiEvent::ApprovalRequest` 进入 TUI；一次性/JSON/RPC 模式没有交互 UI，直接返回错误。

### 滚动

转写溢出时右侧出现一列滚动条（`█` 滑块 + `│` 轨道），滑块位置即当前视口位置。

| 键 | 行为 |
| --- | --- |
| `PageUp` / `PageDown` | 滚动 10 行 |
| `Ctrl+Up` / `Ctrl+Down` | 滚动 3 行 |
| `F4` | 切换鼠标滚轮滚动 |
| 鼠标滚轮 | 滚动 3 行（需 `F4` 开启鼠标捕获） |
| `Ctrl+Home` | 跳到转写顶部 |
| `Ctrl+End` | 回到最新一行并恢复跟随 |
| `Esc`/发送后 | 自动跟随底部 |

默认不捕获鼠标，终端原生拖选复制可直接使用；按 `F4` 开启鼠标滚轮滚动，此时如需选择文本可按住 `Shift`（Windows Terminal、iTerm2、mintty 有效，conhost 无效）。关闭捕获后滚轮不再滚动，改用 `PageUp` / `PageDown`。

## 命令

| 命令 | 说明 |
| --- | --- |
| `/help` | 显示帮助 |
| `/hotkeys` | 显示当前键位 |
| `/copy` | 复制最后一条 assistant 消息到系统剪贴板 |
| `/config` / `/settings` | 设置面板 |
| `/model [id]` | 无参数打开可搜索选择器；带参数直接切换并保存 |
| `/resume` | 打开会话选择器 |
| `/fork [id]` | 从最后一条 user 消息或指定 entry 分叉 |
| `/scoped-models [patterns]` | 查看/设置 Ctrl+P 循环的模型范围 |
| `/reload` | 重新加载 settings、资源、主题和键位 |
| `/models [filter]` | 同一选择器，可预填过滤词 |
| `/thinking [level]` | 查看/设置 thinking level |
| `/theme [name|path]` | 内置名、`themes/<name>.json` 或 JSON 文件路径 |
| `/compact` | 手动压缩上下文（异步，完成后通知） |
| `/session` | 显示会话路径、名称、用户消息数 |
| `/name [name]` | 查看/设置会话名 |
| `/new` | 新建会话并清空转写/上下文 |
| `/clone` | 复制当前会话 |
| `/export [path]` | 导出 JSONL 或 HTML |
| `/import <path>` | 导入会话并打开 |
| `/tree` | 打开交互式会话树（输入过滤，Enter checkout，Esc 关闭） |
| `/tree <id>` | checkout 到 entry |
| `/tree-summary <id>` | 生成分支摘要后 checkout |
| `/tools` | 列出工具及启用状态 |
| `/tools on|off <names>` | 启用/禁用工具，下一轮生效 |
| `/components` | 列出 WASM 组件、工具和风险档 |
| `/mcp` | 列出 MCP 服务器、工具数、错误 |
| `/mcp reload` | 重连 MCP 服务器并替换其工具 |
| `/trust` | 显示当前项目的信任状态 |
| `/trust on|off` | 授予或撤销项目信任 |
| `/cd <dir>` | 切换工作目录（会话仍绑定原目录） |
| `/share` | 上传为 secret GitHub gist |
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

`/config` 或 `/settings` 打开，字段：Model、Base URL、API Key、Max tokens、Temperature、Max turns、Context tokens、Thinking、Font size (px)、Provider、Theme、Compaction、Reserve tokens、Keep recent、Scoped models。

## 模型选择器

`/model` 和 `/models` 打开可搜索的模型列表（当前目录 291 条）：

- 直接输入过滤 id 或 provider，`Up`/`Down`/`PageUp`/`PageDown` 移动，`Enter` 切换并保存，`Esc` 关闭。
- `/models <text>` 打开时带上过滤词；`/model <id>` 仍然直接切换。
- 列表显示 id、provider、上下文窗口和 reasoning 标记。

## 资源与 MCP 命令

| 命令 | 作用 |
| --- | --- |
| `/skills` | 列出已加载的 skills（`/skill:<name>`）与 prompt templates |
| `/mcp` | 列出 MCP 服务器、工具数量、启动错误或 disabled 状态 |

- `Tab`/`Up`/`Down` 切换字段，直接输入，`Backspace` 删除。
- `Enter` 保存到配置（校验失败时显示错误并保持面板）。
- `Esc` 取消。
- API key 非当前字段时掩码显示。
- Font size 只对经典 Windows 控制台生效；Windows Terminal 会提示使用终端自身快捷键/设置。

## 会话选择器

`--resume` 且存在多个会话时打开：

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

- 没有应用内鼠标点击/高亮选择；选择复制使用终端原生模式。开启鼠标捕获后 conhost 无法选文本，见「选择复制」。
- 没有语法高亮、图片在终端内渲染。
- 输入历史（上下键切换历史命令）未实现；`Up`/`Down` 用于光标移动。
- `Tab` 的“展开工具输出”与补全共用；补全打开时优先补全。
