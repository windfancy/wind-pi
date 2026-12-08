# 命令行参考

## 用法

```
wind-pi [options] [prompt]
```

- 有 `prompt`：一次性回答，答案写 stdout，工具进度写 stderr，然后退出。
- 无 `prompt`：启动 TUI（需要交互式终端；非 TTY 会报错）。
- `-p/--print` 保留为兼容别名；当前提供 prompt 即进入一次性模式。

下面列出的每个行为参数都可以先存进 `config.json`（`wind-pi config set <参数名> <值>`），
之后不带该参数启动也生效。命令行仍然最优先，所以临时改一项加个 flag 即可。
`wind-pi config keys` 列出全部键、类型、当前值与默认值。

注意列表型参数的合并方式：`--allow-host`、`--allow-dir`、`--proxy`、`--skill`、
`--prompt-template`、`--append-system-prompt` 追加到配置的列表；`-t/--tools` 与
`-xt/--exclude-tools` 替换配置的选择器，而配置里的排除项始终生效。

## 输出模式

| 模式 | 命令 | 说明 |
| --- | --- | --- |
| text | `wind-pi "..."` | 人类可读的流式输出。 |
| json | `wind-pi --mode json "..."` | 先输出 session header，再输出 JSONL 事件；stdout 只含 JSON。 |
| rpc | `wind-pi --mode rpc` | stdin 读 JSONL 命令，stdout 写事件与响应；长驻进程。 |

JSON/RPC 的事件字段见 [sessions.md](sessions.md) 与 [sessions.md](sessions.md)。

## 参数

### 模型与生成

| 参数 | 说明 |
| --- | --- |
| `-m, --model <id>` | 覆盖模型 ID |
| `--base-url <url>` | 覆盖端点（OpenAI 兼容 base URL；Anthropic/Google/Bedrock 使用其各自约定） |
| `--api-key <key>` | 覆盖 API key |
| `--provider <name>` | `auto`（默认）或国内预设：`deepseek` `dashscope` `zhipu` `moonshot` `volcengine` `hunyuan` `qianfan` `spark` `siliconflow` `minimax` `stepfun`；也接受 `openai` / `anthropic` / `google` / `bedrock` |
| `--max-tokens <n>` | 输出 token 上限 |
| `--temperature <t>` | 采样温度 |
| `--thinking <level>` | `off` / `minimal` / `low` / `medium` / `high` / `xhigh` / `max` |
| `--list-models [search]` | 列出内置模型目录并退出 |
| `--models <patterns>` | Ctrl+P 循环的模型范围（逗号分隔） |
| `--system-prompt <text>` | 覆盖系统提示词 |
| `--append-system-prompt <text>` | 追加系统提示词内容（可重复） |
| `-nc, --no-context-files` | 不加载 AGENTS.md / CLAUDE.md |
| `--font-size <px>` | 经典 Windows 控制台字体高度；Windows Terminal 由终端管理 |
| `--max-turns <n>` | 单个 prompt 的最大工具轮数；0 = 不限制（默认）。到上限后注入收尾提示，再给一次不带工具的收尾轮 |
| `--context-tokens <n>` | 请求 token 窗口；覆盖模型目录，0 关闭裁剪与压缩 |

### 会话

| 参数 | 说明 |
| --- | --- |
| `-c, --continue` | 继续当前目录最近的会话 |
| `--resume` | 打开最近会话；TUI 中多会话时显示选择器 |
| `--session <id\|path>` | 打开指定会话（ID 前缀或文件路径） |
| `--no-session` | 不持久化 |
| `--session-dir <dir>` | 会话目录（默认 `<cwd>/sessions`） |
| `--store <backend>` | 会话后端：`sqlite`（默认，`<session_dir>/sessions.db`，WAL，多实例可同时写）或 `jsonl` |
| `--reflector <mode>` | 一轮失败或提前结束后的重试策略：`rule`（默认）或 `none` |
| `--watch-components` | 组件目录变动时热重载（仅 TUI，默认关闭） |
| `--planner <mode>` | 先规划再执行：`static`（默认）或 `recursive`（一次请求生成计划并注入） |
| `--fork <id\|path>` | 从已有会话复制出新会话 |
| `--name <name>` | 设置会话名 |

### 工具

| 参数 | 说明 |
| --- | --- |
| `-t, --tools <list>` | 工具选择（内置或 wasm，可重复）。纯名称替换默认集；`+name` 追加、`-name` 移除；支持 `*` / `?` 通配；wasm 可用原始 id 或安全名 |
| `-xt, --exclude-tools <list>` | 追加到 `-name` 的排除列表（同一套通配语法） |
| `-nt, --no-tools` | 禁用所有工具（含 wasm） |
| `-nbt, --no-builtin-tools` | 只禁用内置工具，保留 wasm 组件 |
| `--components <dir>` | wasm 组件目录（默认先找启动目录 `Component/`、`components/`，再回退配置目录） |
| `--no-components` | 不加载 wasm 组件 |
| `--no-mcp` | 不启动 MCP 服务器 |
| `--memory` | 注入跨会话记忆（详见 [memory.md](memory.md)） |
| `--no-memory` | 本次忽略记忆文件，也不写入 |
| `--allow-host <host|*.suffix>` | 放行 wasm 目标（可重复；默认只放行回环） |
| `--allow-private` | 放行私网 IPv4 目标 |
| `--allow-any` | 放行任意目标，仅测试用 |
| `--allow-risk <level>` | 组件最高风险：`none`/`low`/`medium`/`high`/`critical`（默认 `medium`） |

`--tools` 的纯名称未匹配到任何工具时报错；`+`/`-` 或 `--exclude-tools` 未匹配到工具时向 stderr 打印 warning，不会静默忽略。工具列表见 [tools.md](tools.md)。

### 资源与信任

| 参数 | 说明 |
| --- | --- |
| `--skill <path>` | 额外加载 skill 文件或目录（可重复） |
| `--prompt-template <path>` | 额外加载模板文件或目录 |
| `--no-skills` | 不扫描 skills |
| `--no-prompt-templates` | 不扫描 prompt templates |
| `--no-themes` | 不加载主题文件 |
| `--theme <name|path>` | 主题名或 JSON 路径 |
| `--approve` | 信任当前项目并保存决定 |
| `--no-approve` | 本次不信任当前项目 |

详见 [resources.md](resources.md) 与 [mcp.md](mcp.md)。

### 其他

| 参数 | 说明 |
| --- | --- |
| `-C, --cwd <dir>` | 工作目录（必须存在）；不给时用配置里的 `workdir`，再退到启动目录 |
| `--verbose` | 一次性模式打印完整工具输出 |
| `--no-color` | 禁用 ANSI 颜色（也受 `NO_COLOR` 影响） |
| `-h, --help` | 帮助 |
| `-V, --version` | 版本 |

## RPC 命令

`--mode rpc` 从 stdin 读取 JSONL，每个对象一个命令；stdout 输出 `response` 与 agent 事件。
prompt 在后台任务中运行，因此运行期间仍可发命令：

| 命令 | 字段 | 说明 |
| --- | --- | --- |
| `prompt` | `message`（或 `text`） | 启动一轮；已有 prompt 运行时返回错误 |
| `abort` | - | 取消运行中的 prompt；没有运行时 `success: false` |
| `steer` | `message` | 在当前 assistant 轮之后注入，引导下一轮 |
| `follow_up` | `message` | 在 agent 本该结束时继续运行 |
| `shutdown` | - | 取消运行并退出 |

`response` 形如 `{"type":"response","command":"prompt","success":true}`，失败时带 `error`。

## JSON 事件

`--mode json` 先输出 session header，然后每条事件一行，包含 `message_update` 增量事件：

```json
{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hello"}}
{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"..."}}
```

## auth 子命令

```
wind-pi auth login [--api-key <key>] [--provider <name>] [--base-url <url>] [--model <id>]
wind-pi auth logout
wind-pi auth check [--json]
wind-pi auth status [--json]
```

- `login`：保存 key 到配置文件。`--api-key` 省略时先读 `WIND_PI_API_KEY`/`OPENAI_API_KEY`，再提示从 stdin 读取。
- `logout`：清除保存的 key（不影响环境变量）。
- `check`：是否已配置；未配置时退出码 1。`--json` 输出结构化结果。
- `status`：provider/model/base URL/掩码 key/配置路径。

## sessions 子命令

```
wind-pi sessions import [--from <dir>] [--into <db>] [--dry-run]
```

把 JSONL 会话目录迁入 SQLite 库（默认后端）。`--from` 默认 `<cwd>/sessions`，
`--into` 默认 `<from>/sessions.db`；目标库里已有的 id 跳过，所以重复执行安全，
部分失败后直接重跑即可。`--dry-run` 只报告不写。有失败文件时退出码 1。

在还有 JSONL 文件、而库为空的目录里首次启动，会在 stderr（TUI 里是 notice）
提醒运行这条命令，而不是静默地看起来没有会话。

## config 子命令

```
wind-pi config                      # 同 show
wind-pi config show
wind-pi config path
wind-pi config keys [group]         # 全部键 + 类型 + 当前值 + 默认值
wind-pi config list
wind-pi config get <key>
wind-pi config set <key> <value>    # 值写 "" 表示清除
wind-pi config setup
```

- `show`：按 5 组显示已设置的值，另附配置文件与会话目录。
- `keys`：列出 48 个可设置键；`group` 取 `model`、`tools`、`scope`、`session`、`interface`。
- `list`：11 家国内预设、端点、Key 环境变量与各自模型。
- `get|set` 的键名就是上面的参数名（`allow-risk`、`no-mcp`、`session-dir`…），列表用逗号分隔；复数键接受单数写法（`allow-host`、`proxy`、`skill`）。数值类写 `none` 表示未设置。
- `set provider` 会同步切换 `base_url`，并在当前模型不属于该厂商时换成其默认模型。
- `set workdir` 校验目录存在；`-C/--cwd` 优先于它。
- `setup`：交互向导（选服务商/模型/Key/工作目录）。首次启动在交互终端里会自动进入。

## 环境变量

| 变量 | 作用 |
| --- | --- |
| `WIND_PI_API_KEY` / `OPENAI_API_KEY` | API key |
| `WIND_PI_BASE_URL` / `OPENAI_BASE_URL` | 端点 |
| `WIND_PI_MODEL` | 模型 |
| `WIND_PI_PROVIDER` | provider |
| `WIND_PI_WORKDIR` | 默认工作目录（未给 `-C/--cwd` 时） |
| `WIND_PI_THINKING` | thinking level |
| `WIND_PI_FONT_SIZE` | 经典 Windows 控制台字体高度 |
| `WIND_PI_THEME` | TUI 主题 |
| `WIND_PI_MAX_TURNS` | 最大工具轮数 |
| `WIND_PI_CONTEXT_TOKENS` | 请求 token 窗口；`0` 关闭裁剪 |
| `WIND_PI_HOME` | 配置目录（默认 exe 所在目录） |
| `WIND_PI_ALLOW_RISK` | 组件风险上限（`none`/`low`/`medium`/`high`/`critical`） |
| `WIND_PI_ALLOW_HOST` | 允许的目标主机，逗号分隔 |
| `WIND_PI_ALLOW_DIR` | 通用文件读取授权根，逗号分隔 |
| `WIND_PI_MODE` | 输出模式（`text`/`json`/`rpc`） |
| `WIND_PI_SHELL` | bash 工具使用的 shell |
| `WIND_PI_COMPONENTS` | wasm 组件目录 |
| `NO_COLOR` | 禁用颜色 |
| `GITHUB_TOKEN` / `GH_TOKEN` | `/share` 的 GitHub token |
| `GITHUB_API_URL` | `/share` 的 API 地址覆盖 |
| `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN` / `AWS_REGION` | Bedrock |

优先级：命令行 > 环境变量 > 项目 settings > 全局 settings > 内置默认。

## 退出码

| 码 | 含义 |
| --- | --- |
| 0 | 成功 |
| 1 | 错误（缺 key、provider 失败、`auth check` 未配置等） |

## 管道

- stdout 只放结果：`text` 模式是回答与 `!command` 输出，`json`/`rpc` 模式是每行一个 JSON 对象；诊断、进度、warning 全写 stderr。
- **下游关掉管道不算错误**：`wind-pi --mode json … | head -1` 中途关闭读取端时，进程不 panic、退出码仍是 0，不会输出栈回溯。
- 非 TTY 的 stdin 不会让程序卡住：一次性模式不读 stdin（`!command` 的输入来自参数），`rpc` 模式读到 EOF 即结束。

```bash
wind-pi --mode json "列出 tools 目录" | head -3
wind-pi --mode json "..." | jq -r 'select(.type=="message_end")'
```

## 示例

```bash
# 一次性
wind-pi "解释 src/main.rs"

# 继续最近的会话
wind-pi --continue

# JSON 事件（自动化）
wind-pi --mode json "列出 tools 目录" > events.jsonl

# RPC
printf '%s\n' '{"type":"prompt","message":"say ok"}' '{"type":"shutdown"}' \
  | wind-pi --mode rpc --no-session

# 只启用只读工具
wind-pi --tools read,grep,find,ls "审阅这个仓库"

# 本地 OpenAI 兼容端点
wind-pi --provider openai --base-url http://localhost:8000/v1 -m local-model "hi"
```
