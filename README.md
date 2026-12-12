# wind-pi

用 Rust 写的极简编码智能体。在终端里对话，模型自己读文件、改代码、跑命令；会话可恢复、可分叉、可导出。

**0.3.0** · MIT · Rust 1.92+ · Windows / Linux / macOS

- **一个循环**：流式输出 + 工具调用，助手消息里的 tool call 与 tool result 严格一一对应。
- **八个内置工具**（Windows 上另有 `powershell`）：`read` `write` `edit` `grep` `find` `ls` `bash` `ask_question`，同批调用并发执行；同一文件的写入先过进程内锁，再过跨进程文件租约（`.<name>.wind-pi.lock`），两个实例也不会交错读改写。
- **国内模型开箱可用**：内置 DeepSeek / 阿里云百炼(通义千问) / 智谱 GLM / 月之暗面 Kimi / 火山方舟(豆包) / 腾讯混元 / 百度千帆(文心) / 讯飞星火 / 硅基流动 / MiniMax / 阶跃星辰 共 11 家预设，统一走 OpenAI 兼容接口；协议层仍保留 Anthropic Messages、Google Generative AI、Amazon Bedrock Converse 以便复用。
- **会话可插、多开不串**：默认 SQLite（`--store jsonl` 回到一文件一会话）；多个实例同时写靠版本号比较，撞车自动分叉并提示；打开别人正在用的会话会先请求接管，拒绝或超时同样自动分叉；`/session instances` 看得到谁在写。
- **三种输出模式**：交互 TUI、一次性文本、`json` / `rpc` 供程序调用。
- **可扩展**：WASM 组件工具（带 Scope 与风险审批、编译缓存、运行期热重载）、MCP 服务器、skills / 提示模板 / 主题 / 键位，全部是普通文件。

完整文档见 [docs/index.md](docs/index.md)。

## 快速开始

需要 Rust 1.92 或更高（`wasmtime` 44 的最低要求）。

```bash
git clone https://github.com/windfancy/wind-pi
cd wind-pi
cargo build --release
./target/release/wind-pi
```

首次启动先走一遍配置向导：选服务商（默认 DeepSeek）→ 选模型 → 填 API Key → 填工作目录，写入 **exe 所在目录**的 `config.json`（与程序同级，整个目录拷走就是一份完整安装）；该目录不可写时依次回退到 `~/.wind-pi`、`%APPDATA%\wind-pi` 和当前目录的 `.wind-pi`；`cargo run` / `cargo test` 的构建目录（`target\debug`、`target\release`）不参与，避免配置写进构建产物。之后随时可以改：

```bash
wind-pi config                     # 看当前服务商 / 模型 / 密钥（掩码） / 工作目录
wind-pi config list                # 列出内置服务商与模型
wind-pi config set workdir D:\github\my-project
wind-pi config set provider qwen   # 别名也可以：kimi / glm / doubao / ernie ...
wind-pi config setup               # 重走向导
```

工作目录决定文件工具的相对路径、会话存放位置与项目配置的加载位置；`-C/--cwd` 可临时覆盖。

不想开界面，也可以直接问一句：

```bash
wind-pi "解释一下 src/main.rs 的结构"
wind-pi --verbose "修复 failing test"      # 同时打印完整工具输出
wind-pi --tools read,grep,find,ls "审阅这个仓库"   # 只给只读工具
wind-pi --memory "记住这个仓库用 cargo test --lib"  # 本次开启跨会话记忆
```

记忆也可以不开界面就审阅（详见 [docs/memory.md](docs/memory.md)）：

```bash
wind-pi memory list         # 已存条目、多久没被用到
wind-pi memory pending      # 模型提出但没人确认的候选
wind-pi memory accept all   # 全部收下
```

用环境变量代替配置文件（优先级更高）：

```bash
export WIND_PI_API_KEY=sk-...
export WIND_PI_MODEL=deepseek-chat
wind-pi
```

## 能力

### 内置工具

| 工具 | 风险档 | 能力 |
| --- | --- | --- |
| `read` | low | 按 `offset` / `limit` 读取，超过 2000 行或 50 KB 截断并提示如何续读；拒绝 >10 MB 的文件；图片（png/jpg/gif/webp/bmp，≤5 MB）以 base64 附件返回给模型 |
| `write` | medium | 自动创建父目录，临时文件 + rename 原子替换，保留原文件权限 |
| `edit` | medium | 精确匹配替换，做唯一性与重叠检查，空白容错回退，保留每行自己的换行风格与 BOM |
| `grep` | low | 正则或字面量搜索，输出 `path:line: text`，支持 glob 过滤与忽略大小写 |
| `find` | low | glob 查找文件（`**/`、`*`、`?`），跳过 `.git` / `node_modules` / `target` 等目录 |
| `ls` | low | 目录列表，目录带 `/` 后缀，按名称排序 |
| `bash` | medium | 流式捕获输出（内存有上限），可选超时；非零退出码作为错误结果；超时或取消会杀掉整个进程树 |
| `powershell` | medium | 仅 Windows，语义同 `bash` |
| `ask_question` | none | 模型向用户提一个问题（最多 9 个选项）；TUI 弹面板，非交互模式立即返回错误，不阻塞 |

风险档由 `--allow-risk`（默认 `medium`）守门，内置、WASM 组件与 MCP 工具走同一个判定点，所以默认配置下行为与之前一致，`--allow-risk low` 才会拦住写操作与命令执行。

工具集可用 `-t/--tools`（`+name` 添加、`-name` 移除、`*` / `?` 通配）、`-xt/--exclude-tools`、`-nt/--no-tools`、`-nbt/--no-builtin-tools` 调整。

### 模型 provider

| 值 | 协议 |
| --- | --- |
| `auto`（默认） | 按 base URL 与模型名推断，落到 OpenAI 兼容 |
| `deepseek` | DeepSeek 深度求索（默认预设，`https://api.deepseek.com/v1`） |
| `dashscope`（别名 `qwen`） | 阿里云百炼 compatible-mode |
| `zhipu`（别名 `glm`） | 智谱 open.bigmodel.cn v4 |
| `moonshot`（别名 `kimi`） | 月之暗面 |
| `volcengine`（别名 `doubao`） | 火山方舟 |
| `hunyuan` | 腾讯混元 |
| `qianfan`（别名 `ernie`） | 百度千帆 v2 |
| `spark` | 讯飞星火 |
| `siliconflow`（别名 `sf`） | 硅基流动聚合 |
| `minimax` | MiniMax |
| `stepfun` | 阶跃星辰 |
| `openai` | 任意 OpenAI Chat Completions 兼容端点（自建 vLLM / LM Studio 等） |
| `anthropic` / `google` / `bedrock` | 保留的原生协议实现，按需显式指定 |

统一行为：流式解析用 UTF-8 逐字节解码，跨网络分块时不会切坏中文；响应头 90 秒超时，流空闲 120 秒超时；429 / 5xx / 连接失败最多尝试三次，遵循 `Retry-After`，否则指数退避（0.5s 起、8s 封顶），4xx 不重试；流中断时保留已收到的文本并标记 `error`，未完成的 tool call 丢弃；OpenAI 兼容层在字段不兼容（`max_completion_tokens`、`stream_options`、`reasoning_content`）时自动降级重试；DeepSeek 系端点回传 `reasoning_content` 作为思考内容。

思考等级 `off` / `minimal` / `low` / `medium` / `high` / `xhigh` / `max`，OpenAI 侧映射为 `reasoning_effort`，Anthropic 侧映射为 thinking budget。

模型目录在 `src/providers.rs` 里手写维护：每家预设列出模型 ID、上下文窗口、输出上限与是否推理模型（`wind-pi --list-models` 可查）。国内厂商按 CNY 计价，`ModelInfo` 的单价字段是 USD，所以内置条目不填价格、不估算费用；需要计价的模型可在 `<程序目录>\models.json` 里补 `cost_input` / `cost_output`。

### 输出模式

| 模式 | 用法 | 说明 |
| --- | --- | --- |
| `text`（默认） | `wind-pi "..."` | 答案写 stdout，工具进度写 stderr |
| `json` | `wind-pi --mode json "..."` | 先输出 session header，再逐行 JSON 事件，含 `message_update` 的 text / thinking 增量 |
| `rpc` | `wind-pi --mode rpc` | 长驻进程，stdin 读 JSONL 命令，stdout 写事件；prompt 在后台运行，期间仍可发 `abort` / `steer` / `follow_up` |

## 终端界面

```bash
wind-pi                 # 打开 TUI（每次运行都新建会话）
```

继续、选择或切换会话在 TUI 里做：`/session continue`（最近一个）、`/session resume`（选择器）、
`/session <id>`（指定会话）。命令行上的 `-c`、`--resume`、`--session`、`--fork`、`--name` 已删除。

### 键位

| 按键 | 作用 |
| --- | --- |
| `Enter` | 发送；运行中则作为 steering 插话 |
| `Alt+Enter` | 排一条 follow-up，等当前轮结束后执行 |
| `Alt+Up` | 取回最近一条排队中的输入 |
| `Shift+Enter` / `Ctrl+Enter` / `Ctrl+J` | 输入中换行 |
| `Esc` | 中止运行；关闭补全菜单 |
| `Ctrl+C` | 运行中中止；空闲时先清空输入，再按退出 |
| `Ctrl+D` | 退出 |
| `Ctrl+L` | 清空转写 |
| `Ctrl+G` | 用 `$VISUAL` / `$EDITOR` 编辑当前输入，返回后写回输入框 |
| `PageUp` / `PageDown`、`Ctrl+Up` / `Ctrl+Down` | 滚动转写，溢出时右侧显示滚动条 |
| `Ctrl+Home` / `Ctrl+End` | 跳到顶部 / 回到最新并恢复跟随 |
| `Ctrl+O` | 展开或收起最近一次工具调用的完整输出（diff 带行着色） |
| `Tab` | 应用补全；空闲时展开/收起转写里的工具块 |
| `Ctrl+P` / `Ctrl+Shift+P` | 在模型间前/后循环（可用 `/scoped-models` 限定范围） |
| `Shift+Tab` | 循环切换思考等级 |
| `Up` / `Down` / `Left` / `Right` / `Home` / `End` | 移动输入光标 |

**关于鼠标**：程序不捕获鼠标，终端原生的拖选与复制照常可用，鼠标事件不会被程序拦截。转写滚动用 `PageUp` / `PageDown`（10 行）或 `Ctrl+Up` / `Ctrl+Down`（3 行）。

键位可改：`<程序目录>\keybindings.json` 里按动作 id 绑定，`/hotkeys` 显示当前生效的键。

### 斜杠命令

| 分组 | 命令 |
| --- | --- |
| 会话 | `/session [list\|resume\|continue\|new\|rename <name>\|clone\|export [path]\|import <path>\|share\|instances\|<id>]` `/fork [id]` `/tree` `/tree-summary <id>` `/compact` |
| 模型与界面 | `/model [id]` `/models [text]` `/thinking [level]` `/theme [name]` `/scoped-models [patterns]` `/config`（`/settings`） `/hotkeys` `/copy` `/clear` |
| 工具与扩展 | `/tools [on|off|names]` `/components` `/mcp` `/mcp reload` `/skills` `/trust [on|off]` `/reload` |
| 计划与实例 | `/plan` `/goal [on\|off\|status]` `/session instances` |
| 其他 | `/help` `/cd <dir>` `/exit`（`/quit`） |

`/session export <path.html>` 导出带样式的 HTML，`.jsonl` 导出原始会话；`/session share` 把当前会话传成私有 GitHub gist（需要 `GITHUB_TOKEN` 或 `GH_TOKEN` 带 gist 权限）。

### goal 模式

`/goal on`（或启动时加 `--goal`）让智能体以目标为终点、而不是以计划跑完为终点：先分析目标得出「完成定义」，再拆成步骤；每个步骤按依赖推进，检查点用可执行的验收命令或产物核验；全部跑完后逐条核对完成定义，未达成则带着反馈重新规划，最多 `max_revisions` 轮。判定只认客观证据（命令退出码、产物存在），模型自称完成不算数；判据若只有文字、无法客观验收，会直接报告「不可达」而不是空转。`/goal status` 查看当前状态，`/goal off` 退回普通模式。

### 输入语法

- `@path`：把文件或目录内容追加到本次提示词；`@image.png` 这类图片以 base64 作为附件随消息发送。
- `!command`：执行 shell 命令并把输出加入上下文，不请求模型。一次性模式下 `wind-pi '!ls'` 直接执行并打印。
- `/` 开头是命令，`@` 与 `/` 都有补全菜单。

## 配置

### 目录与优先级

```
<程序目录>/           exe 所在目录，默认配置目录（WIND_PI_HOME 可改）
  config.json          全局设置
  skills/              技能
  prompt-templates/    提示模板
  themes/              主题
  keybindings.json     键位
  mcp.json             MCP 服务器
  models.json          模型目录覆盖
  trust.json           项目信任记录
<工作目录>/           输出物落点（-C/--cwd 或 workdir 决定）
  sessions.db          会话库（默认）；--store jsonl 时为 sessions/
  wasmtime-cache/     组件编译缓存
  reports/<日期>/      组件产物，日期目录下按组件 id 分文件夹
<项目>/.wind-pi/        项目级覆盖（需要信任）
  settings.json
  mcp.json
  keybindings.json
  skills/
  prompt-templates/
```

优先级：内置默认 < 全局 `config.json` < 项目 `.wind-pi/settings.json` < 环境变量 < 命令行参数。

### settings 字段

命令行上的每个行为参数都能存进 `config.json`，之后不带该参数启动也生效；优先级是
命令行 > 环境变量 > 项目 settings > 全局 settings > 内置默认。

| 分组 | 字段 | 说明 |
| --- | --- | --- |
| 模型 | `model` `provider` `base_url` `api_key` `api_key_command` `max_tokens` `temperature` `thinking` `context_tokens` `max_turns` `scoped_models` `compaction` | 与对应命令行参数同名同义 |
| 工具 | `tools` `exclude_tools` `no_tools` `no_builtin_tools` `components` `no_components` `no_mcp` `skills` `prompt_templates` `no_skills` `no_prompt_templates` `system_prompt` `append_system_prompt` `no_context_files` `shell` `faces` | `tools`/`exclude_tools` 被 `-t`/`-xt` 替换，其余列表追加；`faces` 形如 `store=builtin.sqlite,budget=builtin.budget` |
| 权限 | `allow_hosts` `allow_private` `allow_any` `allow_risk` `allow_dirs` `listen_any` `net_probe` `proxies` `proxy_file` `component_limits` `approve` | `--allow-host` / `--allow-dir` / `--proxy` 追加到配置列表 |
| 会话 | `workdir` `session_dir` `store` `no_session` `mode` | `workdir` 是 `-C/--cwd` 的默认值；`store` 选 `sqlite`（默认）或 `jsonl` |
| 策略 | `reflector` `planner` `planner_analyze` `goal_enabled` `max_revisions` | 轮末反思（`rule`/`none`）、规划（`static`/`recursive`）；`goal_enabled` 开启 goal 模式（自动要求 `recursive` 与 `planner_analyze`），`max_revisions` 限制重规划轮数（默认 2） |
| 界面 | `theme` `font_size` `verbose` | 颜色由主题决定（`theme: none` 关闭） |

完整字段、类型与默认值见 [docs/configuration.md](docs/configuration.md#settingsjson)，或运行 `wind-pi config keys`。

```json
{
  "model": "deepseek-chat",
  "provider": "deepseek",
  "base_url": "https://api.deepseek.com/v1",
  "api_key": "sk-...",
  "workdir": "D:////github////my-project",
  "allow_hosts": ["example.com", "*.internal"],
  "allow_risk": "high",
  "no_mcp": true,
  "compaction": { "enabled": true, "reserve_tokens": 16384, "keep_recent_tokens": 20000 }
}
```

`wind-pi config set <参数名> <值>` 改单项并保存，`wind-pi config keys` 看全部键。

设置面板（`/config`）分 5 页（模型 / 工具 / 权限 / 会话 / 界面）：`Tab` / `Shift-Tab` 切页，`↑` / `↓` 选字段，`Enter` 保存，`Esc` 取消。

### 环境变量

| 变量 | 作用 |
| --- | --- |
| `WIND_PI_API_KEY` / `OPENAI_API_KEY` | API Key |
| `WIND_PI_BASE_URL` / `OPENAI_BASE_URL` | 接口地址 |
| `WIND_PI_MODEL` | 模型 id |
| `WIND_PI_PROVIDER` | provider |
| `WIND_PI_WORKDIR` | 默认工作目录（未给 `-C/--cwd` 时） |
| `WIND_PI_THINKING` | 思考等级 |
| `WIND_PI_MAX_TURNS` | 工具轮数上限 |
| `WIND_PI_CONTEXT_TOKENS` | token 预算，0 关闭 |
| `WIND_PI_SHELL` | `bash` 工具使用的 shell |
| `WIND_PI_COMPONENTS` | WASM 组件目录 |
| `WIND_PI_ALLOW_RISK` | 组件风险上限 |
| `WIND_PI_ALLOW_HOST` | 允许的目标主机，逗号分隔 |
| `WIND_PI_ALLOW_DIR` | 文件读取授权根，逗号分隔 |
| `WIND_PI_MODE` | 输出模式 |
| `WIND_PI_THEME` / `WIND_PI_FONT_SIZE` | 主题 / Windows 控制台字号 |
| `WIND_PI_HOME` | 配置目录（默认 exe 所在目录） |
| `GITHUB_TOKEN` / `GH_TOKEN` | `/session share` 的 gist 凭据 |
| `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` / `AWS_SESSION_TOKEN` / `AWS_REGION` | Bedrock 凭据与区域 |

Windows 上 `bash` 工具会自动在 PATH 里找 Git Bash（跳过 System32 里的 WSL 启动器），并先探测能否启动；不能启动则回退 `cmd /C`。

### 密钥管理

```bash
wind-pi auth login --api-key sk-...   # 省略 --api-key 时从环境变量或 stdin 读
wind-pi auth status                   # provider / model / base URL / 掩码后的 key
wind-pi auth check --json             # 是否已配置；未配置时退出码 1
wind-pi auth logout                   # 清除保存的 key（不影响环境变量）
```

订阅或外部凭据管理（Token 会过期、密钥在 vault 里）不必把明文写进配置：`api_key_command` 在 Key 为空时执行一条命令，取首个非空输出行作为 Key，且**不会写回配置**。显式设置 `api_key`（设置项 / `--api-key` / 环境变量）时命令不执行。

```bash
wind-pi config set api-key-command 'op read op://vault/deepseek/key'
wind-pi config set api-key-command 'gh auth token'
```

命令 5 秒超时，跑一次；失败只打警告，不阻止启动。Key 被端点拒绝（401/403、Google 的 `API_KEY_INVALID`）时会重新执行一次并重试该请求，所以长时间运行的会话不需要因为 token 过期而重启；用户自己填的 Key 不会被命令替换。

## 会话

会话默认存进一个 SQLite 库（`<工作目录>/sessions.db`），`--store jsonl` 则是一个会话一个文件（首行 `session` 头，之后每条 entry 带 `id` / `parentId` 组成树）：

```
<工作目录>/sessions.db                      # 默认
<工作目录>/sessions/2026-01-01_09-30-15_a1b2c3d4.jsonl   # --store jsonl
```

旧 JSONL 目录不需要迁移：加 `--store jsonl` 直接读（库为空而目录里还有 JSONL 时，首次启动会提醒）。多个实例同时写同一个会话不会互相覆盖：后写的一方拿到 `Diverged`，自动分叉到对方的分支并提示新会话 id。打开别的实例已登记的会话时，交互界面每 5 秒自动应答接管请求。`/session instances` 列出最近 5 分钟内写过库的进程。

```bash
wind-pi --session-dir <dir> # 换存储目录
wind-pi --store sqlite|jsonl # 选后端（默认 sqlite）
wind-pi --no-session        # 不写盘
```

会话是一棵树，所以可以回到任意节点重新分支：`/tree` 打开交互式树（`Enter` checkout），`/tree <id>` 直接跳，`/tree-summary <id>` 在 checkout 前先生成该分支的摘要。恢复时优先使用会话里记录的 system prompt；新会话按当前工作目录重新构建。

### 上下文压缩

请求 token 超过 `context_tokens - reserve_tokens` 时，用模型生成结构化摘要，写入 `compaction` 条目，只保留最近 `keep_recent_tokens` 的消息；`/compact` 手动触发。provider 报上下文超限时，会在内存里压缩一次并重试当前轮。未在模型目录里登记的模型不猜窗口——不裁剪、不压缩，直到显式设置 `context_tokens`。

## 扩展

### WASM 组件工具

组件是 `wasm32-wasip2` 格式，契约在 [`wit/wt/`](wit/wt)（`windtoolkit:wt@1.0.0`）。运行时是 `wasmtime` 44，只启用 runtime / cranelift / component-model，不启用 async 与 wasmtime-wasi；自带一个最小 WASI shim（clock / poll / random），Windows 上不需要 C/C++ 工具链。

- 组件目录：启动目录的 `Component/`、`components/`，再回退到 `<配置目录>/components`；`--components <dir>` 或 `WIND_PI_COMPONENTS` 可覆盖。
- 工具名映射成 provider 安全名（`hash.identify` → `hash_identify`），列在 `/components` 与 `/tools` 里。
- 网络 Scope 默认只允许回环；`--allow-host <host>`（可重复）、`--allow-private`、`--allow-any` 放宽。
- 风险档 `none` / `low` / `medium` / `high` / `critical`，默认上限 `medium`；高于上限的调用在 TUI 里弹确认面板（`y`/`Enter` 允许，`n`/`Esc` 拒绝）。
- 编译产物按组件内容的 SHA-256 缓存在 `<配置目录>/wasmtime-cache/`：7 个组件首次约 6 秒（含写缓存），之后约 0.3 秒；升级组件自然失效。

### MCP

在 `<配置目录>/mcp.json`（或项目 `.wind-pi/mcp.json`）里声明 stdio 服务器：

```json
{
  "mcpServers": {
    "filesystem": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
      "env": { "TMPDIR": "/tmp" }
    }
  }
}
```

启动时对每个服务器先 `initialize` 再 `tools/list`，工具注册为 `mcp__<server>__<tool>`。单个服务器失败或超时（15 秒启动、30 秒请求）只打 warning，不影响启动。`/mcp` 看状态与工具数，`/mcp reload` 重连，`--no-mcp` 全部关闭。

MCP 服务器是任意本地代码，可以给它的工具声明风险档：`"risk": "high"`；默认 `medium`，与内置工具同档。

### 项目信任

未信任的目录不加载项目自己的 settings、MCP、WASM 组件、skills 与提示模板，避免 clone 下来一跑就被项目配置接管。`--approve` / `--no-approve` 按次决定，`/trust on|off` 查看或修改，记录存在 `<配置目录>/trust.json`。

信任只管**加载**，不是执行沙箱：被信任的工具仍以当前用户权限运行。能力边界由 WASM 组件的 Scope 与风险审批负责。

### 资源

| 资源 | 位置 | 用法 |
| --- | --- | --- |
| Skills | `skills/<name>/SKILL.md` | `/skill:<name>` 把正文注入为一条 user 消息；`description` 进 system prompt |
| 提示模板 | `prompt-templates/<name>.md` | `/<name> [args]`，支持 `{cwd}`、`{args}`、`{selection}` |
| 主题 | `themes/<name>.json` | `/theme <name>` 或 `WIND_PI_THEME` |
| 键位 | `keybindings.json` | 按动作 id 绑定，`/hotkeys` 查看 |

项目目录下的同名资源覆盖用户级；`--skill` / `--prompt-template` 显式路径最优先。`/reload` 重新扫描，`/skills` 列出已加载项。

## 系统提示词

提示词包含工具清单、行为规则、工作目录，并自动加载最近的 `AGENTS.override.md` / `AGENTS.md` / `CLAUDE.md` 作为项目约定（`-nc` / `--no-context-files` 关闭）。`--system-prompt` 整体替换，`--append-system-prompt` 追加（可重复）。

## 架构

```
src/
  main.rs        入口
  cli.rs         参数解析、配置与会话装载、模式分派
  config.rs      命令行与环境变量
  settings.rs    全局 + 项目设置
  session/       会话树、恢复、fork、导入导出；存储经 SessionStore 端口（JSONL / SQLite）
  assembly.rs    唯一的装配点：内置工具、组件、MCP、provider
  prompt.rs      system prompt 与项目上下文
  compaction.rs  上下文压缩
  ai/            消息类型、流事件、各 provider 实现
  agent/         转写状态、AgentEvent、工具调用循环、排队、反思、计划与规划
  tools/         内置工具、输出截断、注册表、风险门
  wasm/          组件运行时、bindings、Scope、风险
  mcp.rs         MCP 客户端
  resources.rs   skills / 模板 / 主题扫描
  tui/           终端界面（app / ui / markdown / theme）
```

几处刻意的设计：

- **单一事件流**：`AgentEvent` 是 TUI、一次性输出、`json` 与 `rpc` 的公共输入，界面不各自解释协议。
- **同批并发、同文件串行**：一批 tool call 并发跑，写同一文件时用进程内锁排队，外面再套一层跨进程租约（pid 存活探测 + TTL 抢占），避免两个实例交错读改写。
- **截断有据**：读文件和命令输出都走同一套 `truncate`，明确告诉模型是行数还是字节截断、怎么续读。
- **配置分层**：内置默认 → 全局 → 项目 → 环境变量 → 命令行，越靠后越优先，项目层需要信任才生效。
- **存储与界面解耦**：会话读写走 `SessionStore`，换后端（SQLite / JSONL）不动会话树语义、导出格式与 TUI。
- **门禁只有一个判定点**：内置、WASM 组件、MCP 工具全部在 `ToolRegistry::execute` 过 `Gate`，来源不影响规则。
- **分层有测试**：`tests/architecture.rs` 断言存储与工具层不引用界面层、agent 只依赖工具契约、装配只发生在 `assembly.rs`。

## 开发

```bash
cargo test                          # 468 个单元测试 + 集成测试（26 个套件）
cargo clippy --all-targets -- -D warnings
cargo build --release
scripts/dist.sh                     # 打包 dist/ 并写 SHA256SUMS.txt
```

测试不依赖网络和 API key：模型用本地 `ScriptedProvider`，HTTP 用本地服务器（SSE 分块、400、流中断），界面用 `ratatui` 的 `TestBackend` 断言渲染与滚动。CI 在三个平台上跑 clippy 与测试，见 `.github/workflows/ci.yml`。

## 文档

| 文档 | 内容 |
| --- | --- |
| [architecture.md](docs/architecture.md) | 分层、请求数据流、任务模型、设计决策 |
| [cli.md](docs/cli.md) | 参数、三种输出模式、`auth`、退出码 |
| [configuration.md](docs/configuration.md) | 配置目录、字段、优先级、模型目录 |
| [sessions.md](docs/sessions.md) | 会话格式、树、恢复、压缩、导入导出 |
| [tools.md](docs/tools.md) | 每个工具的参数与行为 |
| [providers.md](docs/providers.md) | 各 provider、thinking、重试与超时 |
| [tui.md](docs/tui.md) | 布局、键位、命令、主题、补全 |
| [resources.md](docs/resources.md) | skills、模板、主题、键位文件格式 |
| [mcp.md](docs/mcp.md) | MCP 配置与项目信任 |
| [memory.md](docs/memory.md) | 跨会话记忆：开关、文件、写入时机、命令 |
| [extensions.md](docs/extensions.md) | WASM 组件：契约、Scope、风险、审计 |
| [development.md](docs/development.md) | 构建、测试、CI、代码地图、调试 |
| [redesign.md](docs/redesign.md) | 架构重构记录：设计取舍、决策理由、遗留 |
| [roadmap.md](docs/roadmap.md) | 已知限制与后续计划 |

## 说明

- TLS 用系统实现（Windows 为 schannel，Linux 需 OpenSSL），避开 `ring` 在部分 MSVC 环境的编译问题。
- 依赖版本全部精确固定，升级需显式改动 `Cargo.toml`。

## 许可

MIT，见 [LICENSE](LICENSE)。
