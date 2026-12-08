# 参数、设置项与目录清单

本文件是 `wind-pi` 的可配置面与文件落点的完整清单，来源是源码而非文档记忆：

- 命令行：`src/config.rs` 的匹配分支与 `HELP`
- 设置项：`src/settings/spec.rs`（49 键 / 5 组的唯一登记表）；已配置模型见 `src/profiles.rs`
- 默认值与目录：`src/settings.rs`
- 资源、会话、组件、MCP：`src/resources.rs`、`src/session/`、`src/cli.rs`、`src/mcp.rs`

## 0. 优先级与总入口

```
命令行 > 环境变量 > 项目设置(<cwd>/.wind-pi/settings.json，仅信任目录)
       > 全局设置(<配置目录>/config.json) > 内置默认
```

改配置的四种入口，写的是同一份 `config.json`：

| 入口 | 用法 |
|---|---|
| 交互面板 | TUI 里 `/config`，5 组分页，`Tab` 切组 |
| 单项命令 | `wind-pi config set <键> <值>` |
| 全量列出 | `wind-pi config keys [组]` |
| 首次向导 | `wind-pi config setup`（厂商 → 模型 → Key → 工作目录） |

---

## 1. 命令行参数（全集）

### 1.1 运行控制

| 参数 | 取值 | 说明 | 可持久化 |
|---|---|---|---|
| `[prompt]` | 位置参数 | 有提示词则单次问答后退出，无则进 TUI | 否 |
| `-p, --print` | — | 单次模式打印完整工具结果（配合提示词） | 否 |
| `--mode` | `text` / `json` / `rpc` | 输出模式 | `mode` |
| `-h, --help` | — | 帮助 | — |
| `-V, --version` | — | 版本 | — |
| `--list-models [search]` | 可选关键字 | 列出模型目录后退出；匹配 id 或 provider | 否 |

### 1.2 模型

| 参数 | 取值 | 说明 | 可持久化 |
|---|---|---|---|
| `-m, --model` | 模型 id | 覆盖模型 | `model` |
| `--base-url` | URL | OpenAI 兼容端点 | `base-url` |
| `--api-key` | 字符串 | API Key | `api-key` |
| `--provider` | `auto` / 11 家国内预设 / `openai` `anthropic` `google` `bedrock` | 厂商 | `provider` |
| `--max-tokens` | 整数 | 输出上限 | `max-tokens` |
| `--temperature` | 浮点 | 采样温度 | `temperature` |
| `--thinking` | `off` `minimal` `low` `medium` `high` `xhigh` `max` | 思考预算 | `thinking` |
| `--context-tokens` | 整数 | 请求窗口；`0` 关闭裁剪与压缩 | `context-tokens` |
| `--max-turns` | 整数 | 单轮工具调用次数；`0` 不限；到上限后软着陆（收尾提示 + 一次无工具收尾） | `max-turns` |
| `--models` | 逗号分隔 | `Ctrl+P` 轮换的模型模式 | `models` |

### 1.3 工具与扩展

| 参数 | 取值 | 说明 | 可持久化 |
|---|---|---|---|
| `-t, --tools` | 模式串 | `read,grep` 替换默认集；`+name` 加、`-name` 减、`*`/`?` 通配 | `tools` |
| `-xt, --exclude-tools` | 模式串 | 禁用工具（不带前导 `-`） | `exclude-tools` |
| `-nt, --no-tools` | — | 禁用全部工具（含组件） | `no-tools` |
| `-nbt, --no-builtin-tools` | — | 只禁用内置工具，保留组件 | `no-builtin-tools` |
| `--components` | 目录 | 组件目录 | `components` |
| `--no-components` | — | 不加载 `.wasm` | `no-components` |
| `--no-mcp` | — | 不启动 MCP | `no-mcp` |
| `--skill` | 文件/目录，可重复 | 额外技能 | `skills` |
| `--prompt-template` | 文件/目录，可重复 | 额外模板 | `prompt-templates` |
| `--no-skills` | — | 不发现技能 | `no-skills` |
| `--no-prompt-templates` | — | 不发现模板 | `no-prompt-templates` |
| `--no-themes` | — | 不加载主题文件 | `no-themes` |
| `-nc, --no-context-files` | — | 不读 `AGENTS.md` / `CLAUDE.md` | `no-context-files` |
| `--system-prompt` | 文本 | 覆盖系统提示词 | `system-prompt` |
| `--append-system-prompt` | 文本，可重复 | 追加到系统提示词 | `append-system-prompt` |
| `--approve` / `--no-approve` | — | 本轮信任 / 不信任当前项目 | `approve`（`--no-approve` 只作用于本轮） |

### 1.4 作用域与权限

| 参数 | 取值 | 说明 | 可持久化 |
|---|---|---|---|
| `--allow-host` | 主机 / `*.后缀` / CIDR，可重复 | 默认仅回环 | `allow-hosts` |
| `--allow-private` | — | 允许私网 IPv4/IPv6 目标 | `allow-private` |
| `--allow-any` | — | 允许任意目标（仅测试用） | `allow-any` |
| `--allow-risk` | `none` `low` `medium` `high` `critical` | 组件最高风险，默认 `medium` | `allow-risk` |
| `--allow-dir` | 目录，可重复 | 通用 `fs_list`/`fs_read`/`wordlist` 读根 | `allow-dirs` |
| `--listen-any` | — | 允许监听非回环地址 | `listen-any` |
| `--net-probe` | `host:port` | 仅用于探测主网卡 | `net-probe` |
| `--proxy` | URL，可重复 | `http`/`https`/`socks4`/`socks5` | `proxies` |
| `--proxy-file` | 文件 | 一行一个代理，`#` 开头为注释 | `proxy-file` |
| `--component-limit` | `id:实例数:内存MB` | 单组件资源上限 | `component-limits` |

### 1.5 会话

| 参数 | 取值 | 说明 | 可持久化 |
|---|---|---|---|
| `-c, --continue` | — | 续接本目录最近会话 | 否 |
| `--resume` | — | 打开最近会话（TUI 里可选） | 否 |
| `--session` | `id` 或路径 | 打开指定会话 | 否 |
| `--no-session` | — | 本次不落盘 | `no-session` |
| `--session-dir` | 目录 | 会话目录 | `session-dir` |
| `--fork` | `id` 或路径 | 复制为新会话 | 否 |
| `--name` | 名称 | 会话命名 | 否 |

### 1.6 工作目录与输出

| 参数 | 取值 | 说明 | 可持久化 |
|---|---|---|---|
| `-C, --cwd` | 目录 | 工作目录，优先级最高 | 否（用 `workdir` 键存默认值） |
| `--verbose` | — | 单次模式打印完整工具结果 | `verbose` |
| `--no-color` | — | 关闭 ANSI 颜色 | `color`（存 `false`） |

### 1.7 子命令

| 子命令 | 参数 | 说明 |
|---|---|---|
| `auth login` | `--api-key` `--provider` `--base-url` `--model` | 保存凭据到 `config.json` |
| `auth logout` | — | 清除已存 Key |
| `auth check` / `auth status` | `--json` | 检查 / 显示配置状态 |
| `config` | 无 | 显示当前配置 |
| `config path` | — | 打印配置文件绝对路径 |
| `config keys [组]` | `model` `tools` `scope` `session` `interface` | 列出键与当前值 |
| `config list`（别名 `providers`） | — | 列出 11 家厂商与模型 |
| `config profiles`（别名 `profile`） | — | 列出已配置模型与当前生效项 |
| `config get <键>` | — | 读单个键（Key 打码） |
| `config set <键> <值>` | — | 写单个键并立即保存 |
| `config setup`（别名 `init`） | — | 重新走向导 |
| `config help` | — | 子命令帮助 |

### 1.8 不持久化的参数（有意如此）

`prompt`、`-C/--cwd`、`-c/--continue`、`--resume`、`--session`、`--name`、`--fork`、`-p/--print`、`--no-approve`、`--list-models`、`-h`、`-V`。理由：它们是"这一次运行"的选择，存进文件会让下次启动行为不可预测；工作目录的默认值由 `workdir` 键承担。

---

## 2. 设置项（`config.json`，49 项 / 5 组）

类型说明：`text` 文本、`secret` 密钥、`number` 整数、`bool` 布尔、`enum` 枚举、`list` 逗号或分号分隔、`path` 路径。

### 2.1 Model（14 项）

| 键 | 类型 | 默认 | 说明 | 对应参数 |
|---|---|---|---|---|
| `model-profile` | text | 空 = 自定义 | 选中的已配置模型名；写一个新名字即新建一条 | — |
| `model` | text | `deepseek-chat` | 模型 id，不可为空 | `-m/--model` |
| `provider` | text | 未设置 = `auto` | 厂商预设或 `openai`/`anthropic`/`google`/`bedrock` | `--provider` |
| `base-url` | text | `https://api.deepseek.com/v1` | OpenAI 兼容端点 | `--base-url` |
| `api-key` | secret | 空 | 明文存 `config.json`（Unix 权限 0600） | `--api-key` |
| `api-key-command` | text | 空 | Key 为空时执行该命令，取首个非空输出行为 Key | — |
| `max-tokens` | number | 空 = 厂商默认 | 输出上限 | `--max-tokens` |
| `temperature` | number | 空 = 厂商默认 | 采样温度 | `--temperature` |
| `thinking` | enum | 空 | 7 档：`off`…`max` | `--thinking` |
| `context-tokens` | number | 空 = 查模型目录 | `0` 关闭裁剪与压缩 | `--context-tokens` |
| `max-turns` | number | `0`（不限） | 单轮工具调用上限；到上限后软着陆 | `--max-turns` |
| `models` | list | 空 = 全部 | `Ctrl+P` 轮换范围（内部名 `scoped_models`） | `--models` |
| `compaction-enabled` | bool | `true` | 自动压缩 | — |
| `reserve-tokens` | number | `16384` | 压缩预留窗口 | — |
| `keep-recent` | number | `20000` | 压缩保留的近期 token | — |

### 2.2 Tools & extensions（16 项）

| 键 | 类型 | 默认 | 说明 | 对应参数 |
|---|---|---|---|---|
| `tools` | list | 空 = 默认集 | 工具模式 | `-t/--tools` |
| `exclude-tools` | list | 空 | 禁用模式，始终生效 | `-xt/--exclude-tools` |
| `no-tools` | bool | 未设置 = 否 | 禁用全部工具 | `-nt` |
| `no-builtin-tools` | bool | 未设置 = 否 | 只禁内置 | `-nbt` |
| `components` | path | 空 | 组件目录 | `--components` |
| `no-components` | bool | 未设置 = 否 | 不加载组件 | `--no-components` |
| `no-mcp` | bool | 未设置 = 否 | 不启动 MCP | `--no-mcp` |
| `skills` | list | 空 | 额外技能路径 | `--skill` |
| `prompt-templates` | list | 空 | 额外模板路径 | `--prompt-template` |
| `no-skills` | bool | 未设置 = 否 | 不发现技能 | `--no-skills` |
| `no-prompt-templates` | bool | 未设置 = 否 | 不发现模板 | `--no-prompt-templates` |
| `no-themes` | bool | 未设置 = 否 | 不加载主题 | `--no-themes` |
| `system-prompt` | text | 空 | 覆盖系统提示词 | `--system-prompt` |
| `append-system-prompt` | list | 空 | 追加段 | `--append-system-prompt` |
| `no-context-files` | bool | 未设置 = 否 | 不读项目指令文件 | `-nc` |
| `shell` | text | 空 = 平台默认 | `bash` 工具使用的 shell | — |

### 2.3 Scope & permission（11 项）

| 键 | 类型 | 默认 | 说明 | 对应参数 |
|---|---|---|---|---|
| `allow-hosts` | list | 空 = 仅回环 | 主机 / `*.后缀` / CIDR | `--allow-host` |
| `allow-private` | bool | 未设置 = 否 | 允许私网目标 | `--allow-private` |
| `allow-any` | bool | 未设置 = 否 | 允许任意目标 | `--allow-any` |
| `allow-risk` | enum | 未设置 = `medium` | 组件风险上限 5 档 | `--allow-risk` |
| `allow-dirs` | list | 空 | 通用文件读取根 | `--allow-dir` |
| `listen-any` | bool | 未设置 = 否 | 允许非回环监听 | `--listen-any` |
| `net-probe` | text | 空 | 主网卡探测地址 | `--net-probe` |
| `proxies` | list | 空 | 代理列表 | `--proxy` |
| `proxy-file` | path | 空 | 代理文件 | `--proxy-file` |
| `component-limits` | list | 空 | `id:实例:内存MB`；未写的项按 1 / 512MB | `--component-limit` |
| `approve` | bool | 未设置 = 询问 | 信任当前项目 | `--approve` |

### 2.4 Session & output（4 项）

| 键 | 类型 | 默认 | 说明 | 对应参数 |
|---|---|---|---|---|
| `workdir` | path | 空 = 启动目录 | 默认工作目录（`-C` 缺席时生效） | `-C` |
| `session-dir` | path | 空 = `<cwd>/sessions` | 会话目录 | `--session-dir` |
| `no-session` | bool | 未设置 = 否 | 不落盘 | `--no-session` |
| `mode` | enum | 空 = `text` | `text` / `json` / `rpc` | `--mode` |

### 2.5 Interface（4 项）

| 键 | 类型 | 默认 | 说明 | 对应参数 |
|---|---|---|---|---|
| `theme` | text | 空 = `dark` | `dark` / `light` / `none` / 主题名 / JSON 路径 | `--theme` |
| `font-size` | number | 空 | 传统 Windows 控制台字号（Windows Terminal 无效） | `--font-size` |
| `color` | bool | 空 = 是 | `false` 等同 `--no-color` | `--no-color` |
| `verbose` | bool | 未设置 = 否 | 打印完整工具结果 | `--verbose` |

### 2.6 键名别名（`config set` 也接受）

`baseurl`→`base-url`、`apikey`/`key`→`api-key`、`scoped-models`→`models`、`compact`→`compaction-enabled`、`allow-host`→`allow-hosts`、`allow-dir`→`allow-dirs`、`proxy`→`proxies`、`skill`→`skills`、`prompt-template`→`prompt-templates`、`exclude-tool`→`exclude-tools`。

### 2.7 合并规则（项目设置覆盖全局时）

- **追加**：`allow-hosts`、`allow-dirs`、`proxies`、`skills`、`prompt-templates`、`append-system-prompt` —— 命令行与文件里的值累加。
- **替换**：`tools`、`exclude-tools` —— 两套模式混在一起没有确定语义；配置里的 `exclude-tools` 始终生效，`-t` 不能绕过。
- **标量**：命令行/环境变量直接覆盖。
- 项目 `settings.json` 是 JSON 深合并，数组整体替换。

---

## 3. 环境变量

| 变量 | 覆盖的键 | 备注 |
|---|---|---|
| `WIND_PI_API_KEY` / `OPENAI_API_KEY` | `api-key` | 前者优先 |
| `WIND_PI_BASE_URL` / `OPENAI_BASE_URL` | `base-url` | 前者优先 |
| `WIND_PI_MODEL` | `model` | |
| `WIND_PI_PROVIDER` | `provider` | |
| `WIND_PI_WORKDIR` | `workdir` | `-C` 缺席时生效 |
| `WIND_PI_MAX_TURNS` | `max-turns` | 非数字忽略 |
| `WIND_PI_CONTEXT_TOKENS` | `context-tokens` | 同上 |
| `WIND_PI_THINKING` | `thinking` | **`--help` 未列出**，但代码读取 |
| `WIND_PI_FONT_SIZE` | `font-size` | 同上，未列入帮助 |
| `WIND_PI_THEME` | `theme` | 同上，未列入帮助 |
| `WIND_PI_ALLOW_RISK` | `allow-risk` | |
| `WIND_PI_ALLOW_HOST` | `allow-hosts` | 逗号/分号分隔 |
| `WIND_PI_ALLOW_DIR` | `allow-dirs` | 同上 |
| `WIND_PI_MODE` | `mode` | |
| `WIND_PI_SHELL` | `shell` | |
| `WIND_PI_COMPONENTS` | `components` | |
| `WIND_PI_HOME` | 配置目录本身 | 优先级最高，直接决定所有派生路径 |
| `NO_COLOR` | `color=false` | 跨工具约定，任意值即生效 |

厂商专用 Key 变量（仅向导提示与读取用，不直接写入配置）：`DEEPSEEK_API_KEY`、`DASHSCOPE_API_KEY`、`ZHIPUAI_API_KEY`、`MOONSHOT_API_KEY`、`ARK_API_KEY`、`HUNYUAN_API_KEY`、`QIANFAN_API_KEY`、`SPARK_API_KEY`、`SILICONFLOW_API_KEY`、`MINIMAX_API_KEY`、`STEPFUN_API_KEY`。

---

## 4. 目录

### 4.1 配置目录（配置与组件安装的根；会话与报告在工作目录）

解析顺序，第一个**可写**的胜出：

1. `WIND_PI_HOME`——直接作为目录
2. **exe 所在目录**（发布布局；`target/debug`、`target/release`、`target/*/deps` 被跳过）
3. `~/.wind-pi`
4. `%APPDATA%\wind-pi`（非 Windows 为 `$XDG_CONFIG_HOME/wind-pi`）
5. `<cwd>/.wind-pi`

### 4.2 输入目录（只读）

| 路径 | 用途 | 开关 |
|---|---|---|
| `<cwd>` | 工作目录，`read`/`grep`/`glob`/`ls`/`bash` 的根 | `-C`、`workdir` |
| `<cwd>` 向上的最近一份 | `AGENTS.override.md` > `AGENTS.md` > `CLAUDE.md` | `no-context-files` |
| `--allow-dir` 指定目录 | 通用 `fs_list`/`fs_read`/`wordlist` 读根 | `allow-dirs` |
| `<配置目录>/skills/<名>/SKILL.md` 或 `<名>.md` | 全局技能 | `no-skills` |
| `<cwd>/.wind-pi/skills/` | 项目技能，同名覆盖全局 | 项目信任 + `no-skills` |
| `--skill` 给出的文件或目录 | 额外技能，优先级最高 | `skills` |
| `<配置目录>/prompt-templates/*.md` | 全局提示模板 | `no-prompt-templates` |
| `<cwd>/.wind-pi/prompt-templates/` | 项目模板 | 项目信任 + 同上 |
| `--prompt-template` 给出的路径 | 额外模板 | `prompt-templates` |
| `--components` | 组件目录（唯一来源） | — |
| `<cwd>/Component`、`<cwd>/components` | 项目组件，仅信任时 | 项目信任 |
| `<配置目录>/components` | 全局组件 | `no-components` |
| `<cwd>/themes/<名>.json` 或 `--theme <path>` | 主题文件 | `no-themes` |
| `<配置目录>/mcp.json` | 全局 MCP 服务 | `no-mcp` |
| `<cwd>/.wind-pi/mcp.json` | 项目 MCP，仅信任时 | 同上 |
| `<配置目录>/models.json` | 自定义模型与价格 | — |
| `<配置目录>/keybindings.json` | 键位覆盖 | — |
| `<配置目录>/trust.json` | 项目信任记录 | — |
| `<cwd>/.wind-pi/settings.json` | 项目设置覆盖 | 项目信任 |
| `--proxy-file` 指定文件 | 代理列表 | — |

### 4.3 输出目录（可写）

| 路径 | 内容 | 何时写 |
|---|---|---|
| `<配置目录>/config.json` | 全部 50 个设置项，含明文 `api-key` | `config set`、面板保存、`auth login`、向导 |
| `<配置目录>/trust.json` | 已信任的项目路径 | `--approve` 或面板确认 |
| `<cwd>/sessions/<YYYY-MM-DD>_<HH-MM-SS>_<id8>.jsonl` | 会话记录（平铺，不再按 cwd 分子目录） | 每次非 `--no-session` 运行 |
| `<cwd>/reports/<YYYY-MM-DD>/<组件 id>/`（`raw/`、`jobs/`、`audit.jsonl`、`kv/`、`kb.json`） | 组件产物与任务检查点 | 组件跑批时 |
| `<cwd>/.wind-pi/sessions/` | 会话兜底目录（`<cwd>/sessions` 不可写时） | 见 `writable_sessions_dir` |
| `/export <路径>` 指定的位置 | 会话导出为 JSONL 或 HTML | 手动执行 `/export` |
| 标准输出 | 单次模式的回答（`--print` 含完整工具结果） | 每次带提示词的运行 |
| `.write-probe-<pid>` | 可写性探测临时文件，立即删除 | 探测目录时 |

`<cwd 转义>`：去掉开头斜杠后把 `\ / :` 全部换成 `-`，前后各加 `--`，例如 `D:\github\wind-pi` → `--D--github-wind-pi--`。

---

## 5. 键位（`keybindings.json`，12 个动作）

| 动作 id | 默认键 | 作用 |
|---|---|---|
| `app.interrupt` | `Esc` | 中断当前回合 |
| `app.quit` | `Ctrl+D` | 退出 |
| `app.tools.expand` | `Ctrl+O` | 展开/收起工具输出 |
| `app.model.cycleForward` | `Ctrl+P` | 下一个模型（已配置模型优先） |
| `app.model.cycleBackward` | `Ctrl+Shift+P` | 上一个模型 |
| `app.thinking.cycle` | `Shift+Tab` | 切换思考档位 |
| `app.transcript.clear` | `Ctrl+L` | 清屏 |
| `app.editor.external` | `Ctrl+G` | 用 `$VISUAL` / `$EDITOR` 编辑当前输入 |
| `app.scroll.pageUp` | `PageUp` | 上翻 10 行 |
| `app.scroll.pageDown` | `PageDown` | 下翻 10 行 |
| `app.scroll.lineUp` | `Ctrl+Up` | 上移 3 行 |
| `app.scroll.lineDown` | `Ctrl+Down` | 下移 3 行 |
| `app.queue.takeBack` | `Alt+Up` | 取回排队中的输入 |

文件格式：`{"动作 id": "键"}` 或 `{"动作 id": ["键1","键2"]}`；值为空数组表示解绑；未知 id 只产生一条 warning，不影响启动。

---

## 6. 厂商预设（11 家 / 35 个模型）

| id | 名称 | 端点 | Key 变量 | 模型数 |
|---|---|---|---|---|
| `deepseek`（默认） | DeepSeek 深度求索 | `api.deepseek.com/v1` | `DEEPSEEK_API_KEY` | 2 |
| `dashscope` | 阿里云百炼（通义千问） | `dashscope.aliyuncs.com/compatible-mode/v1` | `DASHSCOPE_API_KEY` | 4 |
| `zhipu` | 智谱 AI（GLM） | `open.bigmodel.cn/api/paas/v4` | `ZHIPUAI_API_KEY` | 4 |
| `moonshot` | 月之暗面 Kimi | `api.moonshot.cn/v1` | `MOONSHOT_API_KEY` | 4 |
| `volcengine` | 火山方舟（豆包） | `ark.cn-beijing.volces.com/api/v3` | `ARK_API_KEY` | 3 |
| `hunyuan` | 腾讯混元 | `api.hunyuan.cloud.tencent.com/v1` | `HUNYUAN_API_KEY` | 3 |
| `qianfan` | 百度千帆（文心） | `qianfan.baidubce.com/v2` | `QIANFAN_API_KEY` | 3 |
| `spark` | 讯飞星火 | `spark-api-open.xf-yun.com/v1` | `SPARK_API_KEY` | 4 |
| `siliconflow` | 硅基流动 | `api.siliconflow.cn/v1` | `SILICONFLOW_API_KEY` | 4 |
| `minimax` | MiniMax | `api.minimax.chat/v1` | `MINIMAX_API_KEY` | 2 |
| `stepfun` | 阶跃星辰 | `api.stepfun.com/v1` | `STEPFUN_API_KEY` | 2 |

别名（`--provider` 与 `config set provider` 都接受）：

| 别名 | 指向 |
|---|---|
| `深度求索` | `deepseek` |
| `qwen` `tongyi` `bailian` `通义千问` | `dashscope` |
| `glm` `bigmodel` `智谱` | `zhipu` |
| `kimi` `月之暗面` | `moonshot` |
| `ark` `doubao` `豆包` `火山` | `volcengine` |
| `tencent` `混元` | `hunyuan` |
| `ernie` `baidu` `文心` `千帆` | `qianfan` |
| `xfyun` `iflytek` `星火` | `spark` |
| `sf` `硅基` | `siliconflow` |
| `abab` | `minimax` |
| `step` `阶跃` | `stepfun` |

---

## 7. 常见坑（写清单时一并核对过）

1. `config set` 的数字键传 `none`：只有 `Kind::Number` 把它当作"清空"，布尔键的 `none` 会报错。
2. `api-key` 在 `config get` 与 `config` 显示里都会打码（长度 >8 保留首 4 尾 4，否则 `********`），但文件里是明文。
3. `component-limits` 允许省略字段：`wt.sqlmap:2`（只限实例）、`wt.cve::512`（只限内存）。
4. 帮助文本没列 `WIND_PI_THEME`、`WIND_PI_FONT_SIZE`、`WIND_PI_THINKING`，但 `apply_env` 会读——以代码为准。
5. `-C` 不能被持久化，`workdir` 才是默认工作目录；两者同时存在时 `-C` 赢。
6. 配置目录在 `C:\Program Files` 下不可写时会自动回退，不会启动失败；`WIND_PI_HOME` 是唯一能强制指定且不参与可写性回退的入口（不可写则报错）。
