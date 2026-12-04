# wind-pi

pi 核心功能的 Rust 复刻：一个极简编码智能体。模型驱动、流式输出，内置 `read` / `write` / `edit` / `bash` 工具和全屏 TUI。

> 项目已由 `pi-rust` 改名而来：二进制为 `wind-pi`，配置目录为 `~/.wind-pi`，环境变量前缀为 `WIND_PI_`。旧名仍可用：`PI_RUST_*` 环境变量、`~/.pi-rust` 配置目录与 `<cwd>/.pi-rust/settings.json` 作为回退，会自动继续生效。

详细文档见 [docs/index.md](docs/index.md)：架构、CLI、配置、会话格式、工具、provider、TUI、扩展方案、开发指南与路线图。

## 功能

- 流式对话与工具调用循环，转写模型对齐 pi：assistant 消息里的 tool call 与后续 tool result 一一对应。
- 工具：
  - `read`：`offset` / `limit`，行数或字节截断并提示如何续读；拒绝读取超过 10MB 的文件；图片文件（png/jpg/gif/webp/bmp，≤5MB）以 base64 附件返回。
  - `write`：自动创建父目录，临时文件 + rename 原子替换，保留原文件权限。
  - `edit`：精确匹配，唯一性/重叠检查，空白容错回退，保留每一行自己的换行风格和 BOM。
  - `bash`：流式捕获输出（内存有上限）、可选超时、非零退出码作为错误结果；超时或取消会杀掉整个进程树。Windows 另外提供 `powershell`。
  - `grep`：正则或字面量搜索，`path:line: text` 输出，支持 glob 过滤与忽略大小写。
  - `find`：glob 查找文件（`**/`、`*`、`?`），跳过 `.git` / `node_modules` / `target` 等目录。
  - `ls`：目录列表，目录带 `/` 后缀，按字母排序。
  - 同一批 tool call 并发执行，同一文件上的写操作通过文件锁串行化。
  - `--tools` 支持 `+name` / `-name` / `*` 通配；`--no-tools` 关全部工具，`--no-builtin-tools` 只关内置。
  - `ask_question`：模型向用户提一个问题（最多 9 个选项）；TUI 弹出面板，非交互模式立即返回错误结果，不会阻塞。
  - MCP 服务器的工具注册为 `mcp__<server>__<tool>`；单个服务器失败只 warning；TUI 里 `/mcp` 查看状态。
- 系统提示词：工具清单、行为规则、工作目录，并加载最近的 `AGENTS.override.md` / `AGENTS.md` / `CLAUDE.md` 作为项目上下文。
- 会话持久化：pi 兼容的 JSONL 会话树（`version: 3`），自动保存；`--continue` / `--resume` / `--session` / `--fork` / `--name` / `--session-dir` / `--no-session`；TUI 内 `/session`、`/name`、`/new`、`/clone`、`/export`。
- 输入能力：`@path` 引用文件或目录内容（追加到提示词）；`@image.png` 等图片文件以 base64 附加到用户消息；`read` 图片文件时图片随 tool result 返回（OpenAI 追加一条 user 图片消息，Anthropic/Google 在 tool result 内联）；`!command` 执行 shell 命令并把输出注入上下文。
- Thinking levels：`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`，可通过 `--thinking`、`/thinking <level>`、`WIND_PI_THINKING` 或设置面板设置；OpenAI 发送 `reasoning_effort`，Anthropic 发送 thinking budget。
- 分层配置：全局 `~/.wind-pi/config.json` + 项目 `<cwd>/.wind-pi/settings.json`，后者按键覆盖前者；环境变量和命令行再覆盖。
- 输出模式：`--mode text`（默认）、`json`（session header + JSONL 事件，含 `message_update` 的 text/thinking 增量）、`rpc`（stdin 命令、stdout 事件；prompt 在后台运行，支持 `abort` / `steer` / `follow_up`）。

- 运行中交互：TUI 里 Enter 把输入作为 steering 排队，`Alt+Enter` 排 follow-up，`Alt+Up` 取回；状态栏显示队列数。
- 模型目录：由 pi 的 provider 元数据生成（`scripts/gen-models.mjs`），含上下文窗口、输出上限、reasoning 与单价；`/models` 查看，`~/.wind-pi/models.json` 覆盖或新增。未知模型不猜窗口：不裁剪、不压缩，直到设置 `context_tokens`。
- 费用估算：`/session` 与 TUI footer 按模型单价估算 USD；没有价格时显示 unknown。
- 资源：`~/.wind-pi/skills/`、`prompt-templates/`、`themes/<name>.json`、`keybindings.json`；项目 `.wind-pi/` 下的同名资源覆盖用户级。`/reload` 重新扫描，`/skills` 列出已加载项。
- 模型选择器：`/model` / `/models [filter]` 打开可搜索列表，`Ctrl+P` 循环切换。
- 运行时控制：`/tools on|off` 启停工具，`/components` 查看组件与风险档，`/mcp reload` 重连 MCP，`/trust on|off` 管理信任，`/cd <dir>` 切换工作目录，`/tree` 交互式树导航，`/fork <id>` 从指定 entry 分叉。
- 项目信任：未信任的目录不加载项目 settings、MCP、WASM 组件与 skills；`--approve` / `--no-approve` / `/trust` 管理。
- 统一的 agent 事件流（`AgentEvent`）：TUI、一次性输出和后续 JSON/RPC 接口共享同一套事件。
- 上下文压缩：超过 `context_tokens - reserve_tokens` 时用模型生成结构化摘要，写入 `compaction` 会话条目并只保留最近 `keep_recent_tokens` 的消息；TUI 中 `/compact` 手动触发。provider 报上下文超限时，内存中压缩一次并重试该轮。
- TUI：Markdown 渲染（标题、粗体、行内代码、代码块与 diff 着色）；多行编辑器（Shift/Ctrl+Enter 或 Ctrl+J 换行，粘贴保留换行）；`/` 命令与 `@` 文件补全；可滚动转写（PageUp/PageDown、Ctrl+Up/Down、鼠标滚轮，溢出时显示滚动条）；主题（`dark` / `light` / `none`，`/theme` 或 `WIND_PI_THEME`）；默认不捕获鼠标，可直接用终端选择复制；`Ctrl+T` 开关鼠标滚轮（开启后 `Shift`+拖动仍可选中，Windows Terminal / iTerm2 / mintty 有效，conhost 无效）；工具调用参数/结果预览与计时（read 显示行数、bash 显示退出码、edit 显示替换数、grep/find 显示匹配数），`Ctrl+O` 展开完整输出（diff 行着色）；`Esc` / `Ctrl+C` 中止运行；提问面板用数字键选选项。
- 一次性模式：`wind-pi "问题"`，答案写到 stdout，工具进度写到 stderr。
- 多 provider：OpenAI Chat Completions 兼容端点（默认，OpenAI、DeepSeek、Moonshot、vLLM、LM Studio 等）、Anthropic Messages、Google Generative AI 与 Amazon Bedrock Converse（SigV4，`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_SESSION_TOKEN`/`AWS_REGION`）；按 base URL/模型自动选择，或 `--provider` / `WIND_PI_PROVIDER` / settings 显式指定。OpenAI 兼容层在字段不兼容时自动降级重试，429/5xx 重试一次，流空闲超时 120 秒；DeepSeek 系端点会回传 `reasoning_content`。
- UTF-8 跨网络分块逐个字节解码，不会把被切开的中文字符替换成乱码。
- `auth` 子命令管理保存的 API key：`auth login`（`--api-key`、`--provider`、`--base-url`、`--model`）、`auth logout`、`auth check [--json]`、`auth status [--json]`。
- 配置文件以外一切通过参数或环境变量控制。
- keybindings.json 的动作 id 与 pi 对齐（`app.tools.expand`、`app.model.cycleForward` 等），`/hotkeys` 显示实际绑定。

## 快速开始

需要 Rust 1.92+（`wasmtime` 44 的最低版本）。

```bash
cargo build --release
./target/release/wind-pi
```

首次启动会自动打开设置面板：填入 API Key，按 `Enter` 保存即可开始对话。设置保存在 `~/.wind-pi/config.json`（Windows 为 `C:\Users\<你>\.wind-pi\config.json`）；该目录不可写时自动改用 `%APPDATA%\wind-pi\config.json`，也可用 `WIND_PI_HOME` 指定目录。

会话会自动保存到 `~/.wind-pi/sessions/<项目目录>/`：

```bash
wind-pi --continue          # 继续当前目录最近的会话
wind-pi --resume            # 打开会话选择器（只有一个会话时直接打开）
wind-pi --session <id|path> # 打开指定会话
wind-pi --fork <id|path>    # 从已有会话复制出新会话
wind-pi --no-session        # 不持久化本次运行
```

也可以预先用环境变量提供配置（优先级高于配置文件）：

```bash
export WIND_PI_API_KEY=sk-...
export WIND_PI_MODEL=gpt-4o-mini
./target/release/wind-pi
```

一次性回答（需要已配置的 API key）：

```bash
wind-pi "解释一下 src/main.rs 的结构"
wind-pi --verbose "修复 failing test"
```

## 配置

在 TUI 中按 `/config`（首次启动会自动打开）即可编辑智能体配置：

| 字段 | 说明 |
| --- | --- |
| Model | 模型 id |
| Base URL | OpenAI 兼容端点 |
| API Key | 密钥，保存在本地配置文件 |
| Max tokens | 输出 token 上限，留空使用端点默认值 |
| Temperature | 采样温度，留空使用端点默认值 |
| Max turns | 单次提问最多工具调用轮数；0 = 不限制 |
| Provider / Theme / Compaction / Reserve / Keep recent / Scoped models | settings 面板可编辑 |
| Context tokens | 请求的 token 预算，超过 80% 时裁剪最早轮次；留空按模型目录，0 关闭 |

`Tab` / `Up` / `Down` 切换字段，直接输入编辑，`Backspace` 删除，`Enter` 保存，`Esc` 取消。

保存位置：`~/.wind-pi/config.json`。目录不可写时依次尝试 `%APPDATA%\wind-pi`（Windows）和当前目录下的 `.wind-pi`；`WIND_PI_HOME` 可直接指定配置目录。示例：

```json
{
  "model": "gpt-4o-mini",
  "provider": null,
  "base_url": "https://api.openai.com/v1",
  "api_key": "sk-...",
  "max_tokens": null,
  "temperature": null,
  "thinking": null,
  "max_turns": 0,
  "context_tokens": null,
  "compaction": {
    "enabled": true,
    "reserve_tokens": 16384,
    "keep_recent_tokens": 20000
  }
}
```

命令行参数覆盖配置文件；环境变量也覆盖配置文件：

| 参数 | 环境变量 |
| --- | --- |
| `-m, --model <id>` | `WIND_PI_MODEL` |
| `--base-url <url>` | `WIND_PI_BASE_URL` / `OPENAI_BASE_URL` |
| `--api-key <key>` | `WIND_PI_API_KEY` / `OPENAI_API_KEY` |
| `--provider <name>` | `WIND_PI_PROVIDER` |
| `--thinking <level>` | `WIND_PI_THINKING` |
| `--max-tokens <n>` | - |
| `--temperature <t>` | - |
| `--max-turns <n>`（0 = 不限制） | `WIND_PI_MAX_TURNS` |
| `--context-tokens <n>`（0 = 关闭裁剪/压缩） | `WIND_PI_CONTEXT_TOKENS` |
| `-t, --tools` / `-xt, --exclude-tools` / `-nt, --no-tools` / `-nbt, --no-builtin-tools` | - |
| `--skill` / `--prompt-template` / `--no-skills` / `--no-prompt-templates` / `--no-themes` / `--theme` | - |
| `--approve` / `--no-approve` | - |
| `--no-components` / `--no-mcp` | - |
| `-C, --cwd <dir>` | - |
| `--verbose` | - |
| `--no-color` | `NO_COLOR` |
| `--mode text\|json\|rpc` | - |

其他环境变量：

- `WIND_PI_CONTEXT_TOKENS`：请求 token 预算，0 关闭裁剪。
- `WIND_PI_SHELL`：bash 工具使用的 shell 程序。
- `GITHUB_TOKEN` / `GH_TOKEN`：`/share` 使用的 GitHub token（需要 gist 权限）；`GITHUB_API_URL` 可覆盖 API 地址。
- `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN` / `AWS_REGION`：Bedrock 凭据与区域。
- `WIND_PI_HOME`：配置目录，默认是 `~/.wind-pi`（不可写时自动回退）。
- 旧名 `PI_RUST_*`（如 `PI_RUST_API_KEY`、`PI_RUST_HOME`、`PI_RUST_SHELL`、`PI_RUST_COMPONENTS`）仍被接受，仅在对应的 `WIND_PI_*` 未设置时生效。
- Windows 上自动查找 PATH 里的 Git Bash（跳过 System32 的 WSL 启动器），并先探测能否启动；不能启动时回退到 `cmd /C`。

## 会话

会话是 JSONL 文件，首行是 `session` 头，后续每条 entry 带 `id` / `parentId` 组成树（与 pi 的 v3 格式对齐）。默认位置：

```
~/.wind-pi/sessions/--<项目路径>--/<timestamp>_<session-id>.jsonl
```

- 每次 user / assistant / tool result 消息自动追加。
- `--continue` 打开当前目录最近会话；`--session <id|path>` 打开指定会话；`--fork` 复制为新会话；`--no-session` 不保存。
- 恢复时优先使用会话里记录的 system message；新会话会写入当前构建的 system prompt。
- TUI 中 `/session` 查看路径与名称，`/name <name>` 命名，`/new` 开始新会话。

## TUI 键位

| 按键 | 作用 |
| --- | --- |
| `Enter` | 发送 |
| `Shift+Enter` / `Ctrl+Enter` / `Ctrl+J` | 输入中插入换行 |
| `Esc` | 中止当前运行；关闭补全；空闲时清空输入 |
| `Ctrl+C` | 运行中中止；空闲时清空输入，再按退出 |
| `Ctrl+D` | 退出 |
| `Ctrl+L` | 清空转写 |
| `PageUp` / `PageDown`、`Ctrl+Up` / `Ctrl+Down`、鼠标滚轮 | 滚动转写（溢出时右侧显示滚动条） |
| `Ctrl+Home` / `Ctrl+End` | 跳到转写顶部 / 回到最新并恢复跟随 |
| `Ctrl+T` | 开关鼠标滚轮（默认关闭，保证终端原生复制；开启后 `Shift`+拖动仍可选中，Windows Terminal / iTerm2 / mintty 有效，conhost 无效） |
| `Up` / `Down` / `Left` / `Right` / `Home` / `End` | 移动输入光标 |
| `Tab` | 应用补全；空闲时展开/收起最近一次工具输出 |
| 粘贴 | 保留换行插入 |
| 会话选择器 | 输入过滤，`Ctrl+D` 删除，`Ctrl+R` 重命名 |

斜杠命令：`/help`、`/config`、`/model [id]`、`/compact`、`/session`、`/name [name]`、`/new`、`/clone`、`/export [path]`、`/clear`、`/exit`。`/model <id>` 直接切换并保存模型，例如 `/model deepseek-flash`。

输入中以 `@path` 引用文件或目录；以 `!command` 执行命令并把输出加入上下文（不请求模型）。一次性模式下 `wind-pi '!ls'` 直接执行并打印输出。

## 架构

| pi | wind-pi |
| --- | --- |
| `packages/ai`（消息、模型、流式协议） | `src/ai/`（`types.rs`、`event.rs`、`openai.rs`） |
| `packages/agent`（agent loop） | `src/agent/`（`run.rs`、`events.rs`、`listener.rs`、`summary.rs`） |
| `packages/agent`（事件流） | `src/agent/events.rs`（`AgentEvent`） |
| `packages/coding-agent` 工具 | `src/tools/`（`read.rs`、`write.rs`、`edit.rs`、`bash.rs`、`truncate.rs`） |
| `packages/coding-agent` 会话 | `src/session.rs`（JSONL 树、恢复、fork） |
| `packages/coding-agent` 设置 | `src/settings.rs` + `src/config.rs` |
| `packages/coding-agent` 系统提示词 | `src/prompt.rs` |
| pi TUI | `src/tui/`（`app.rs`、`ui.rs`） |

```
src/
  main.rs          入口
  cli.rs           设置/会话加载，一次性模式 / TUI 分派
  config.rs        参数与环境变量
  settings.rs      全局 + 项目配置
  session.rs       JSONL 会话树与恢复
  prompt.rs        系统提示词与项目上下文
  ai/              消息类型、流事件、OpenAI 兼容 provider
  agent/           转写状态、agent 事件与工具调用循环
  tools/           工具实现与输出截断
  tui/             终端界面
```

## WASM 组件工具（Phase 2）

wind-pi 已能加载 `windtoolkit` 的 **WASM 组件**，把组件里的工具注册到 `ToolRegistry`：

- 组件格式：`wasm32-wasip2` 组件，契约在 `wit/wt/`（`windtoolkit:wt@1.0.0`）；
- 运行时：`wasmtime` 44，只启用 runtime/cranelift/component-model，**不启用 async / wasmtime-wasi**；
- 最小 WASI shim 只实现 clock / poll / random，Windows 上不需要 C/C++ 工具链；
- 组件目录：启动目录的 `Component/` 和 `components/`、再回退到 `<配置目录>/components`；可用 `--components <dir>` 或 `WIND_PI_COMPONENTS` 覆盖；
- 加载 10 个组件 / 41 个工具，`host.call` 提供 HTTP/TCP/会话/存储；
- 工具名会映射成 provider 安全名：`hash.identify` → `hash_identify`；
- Scope 默认只允许回环，显式 `--allow-host` / `--allow-private` / `--allow-any`；
- 风险 gate 默认 `medium`，high/critical 需要 `--allow-risk high`。

风险高于 `--allow-risk` 时，TUI 会弹出确认面板（`y`/`Enter` 允许，`n`/`Esc` 拒绝）。详细说明见 [docs/extensions.md](docs/extensions.md)。

## 与 pi 的差异

- provider：只实现 OpenAI 兼容、Anthropic Messages、Google Generative AI 与 Bedrock Converse；没有 OAuth/订阅登录、Azure/Vertex/Copilot 与本地 llama.cpp 管理。
- 扩展：WASM 组件替代 pi 的 TypeScript 进程内扩展，带 Scope、风险审批与审计；没有 npm 资源包管理。
- 资源：skills、prompt templates、主题文件与 keybindings.json 的文件格式与 pi 兼容，但没有 npm/git 分发与 `/packages`。
- MCP：stdio 传输；没有 HTTP 传输、`/mcp` 管理命令与资源/提示模板代理。
- 会话：JSONL 树、恢复、fork/import/export、交互式 `/tree` checkout、分支摘要与 `--resume` 选择器。
- RPC：支持运行中 abort、steer、follow_up；同一时间只允许一个 prompt；没有 TypeScript SDK。
- TUI：无应用内鼠标选择/高亮、语法高亮、图片渲染、外置编辑器与转录搜索；复制由终端完成。
- 图片：`@image` 与 read 图片可用，没有剪贴板粘贴与终端内渲染。
- 没有 plan mode / sub-agent（与 pi 一致）。

## 开发

```bash
cargo test                 # 220+ 单元测试 + wasm/provider/MCP 集成测试
cargo clippy --all-targets
cargo build --release
```

测试使用本地 mock provider（`ScriptedProvider`）、本地 HTTP 服务器（SSE 分块、HTTP 400、流中断）和 `ratatui::backend::TestBackend`（渲染与滚动），不需要网络或 API key。CI 在 `.github/workflows/ci.yml`。

## 说明

- TLS 使用系统实现（Windows 为 schannel，Linux 需要 OpenSSL）；这是为了避开 `ring` 在部分 MSVC 环境下的编译失败。
- 本项目只复刻 pi 的核心机制，不是 pi 的替代品。
