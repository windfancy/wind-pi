# 配置参考

## 配置目录

解析顺序（`Settings::default_path`）：

1. `WIND_PI_HOME`（直接作为目录，配置为 `<dir>/config.json`）
2. **exe 所在目录**：发布布局，`config.json`、`skills/`、`prompt-templates/`、`components/`、`sessions/` 全部与程序同级，整个目录拷走就是一份完整安装。`cargo run` / `cargo test` 的构建目录（`target\debug`、`target\release`、`target\debug\deps`）不参与，否则配置会被写进构建产物、`cargo clean` 后静默丢配置
3. `~/.wind-pi`
4. `%APPDATA%\wind-pi`（Windows）
5. 当前目录的 `.wind-pi`

启动时探测第一个可创建的候选目录。模型目录、会话、配置都从这里派生：

```
<config_dir>/      # 默认是 exe 所在目录
  config.json      # 全局 settings
  models.json      # 可选：模型元数据覆盖
  components/      # 全局 wasm 组件（启动目录 Component/ 优先）
```

会话与组件产物不落在配置目录：它们在**工作目录**下——`<cwd>/sessions/` 与 `<cwd>/reports/<日期>/<组件 id>/`。

## settings.json

命令行上的**每一个**行为参数都能存到 `config.json`，不必每次重复敲。保存后优先级仍然是
命令行 > 环境变量 > 项目 settings > 全局 settings > 内置默认，所以临时改一项加个 flag 即可。

精简示例（只写要改的，其余留空）：

```json
{
  "provider": "deepseek",
  "model": "deepseek-chat",
  "base_url": "https://api.deepseek.com/v1",
  "api_key": "sk-...",
  "workdir": "D:////github////my-project",
  "allow_hosts": ["example.com", "*.internal"],
  "allow_dirs": ["D:////wind_app////wind-pi////db"],
  "allow_risk": "high",
  "tools": ["read", "grep", "find", "ls"],
  "no_mcp": true,
  "compaction": { "reserve_tokens": 32000 }
}
```

`settings.json` 用 `#[serde(default)]`，缺省字段使用默认值；`null` 与省略等价。

### 模型与上下文

| 字段 | 类型 | 默认 | 对应参数 |
| --- | --- | --- | --- |
| `provider` | string | null（auto） | `--provider` |
| `model_profile` | string | null（自定义） | — |
| `model_profiles` | object[] | `[]` | — |
| `profiles_initialized` | bool | — | — |
| `model` | string | `deepseek-chat` | `-m/--model` |
| `base_url` | string | `https://api.deepseek.com/v1` | `--base-url` |
| `api_key` | string | 空 | `--api-key` |
| `api_key_command` | string | null | — |
| `max_tokens` | number | null（端点默认） | `--max-tokens` |
| `temperature` | number | null（端点默认） | `--temperature` |
| `thinking` | `off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max` | null（不发送） | `--thinking` |
| `context_tokens` | number | null（用模型窗口） | `--context-tokens` |
| `max_turns` | number | 0（不限） | `--max-turns` |
| `scoped_models` | string[] | null（全部） | `--models` |
| `compaction.enabled` | bool | true | — |
| `compaction.reserve_tokens` | number | 16384 | — |
| `compaction.keep_recent_tokens` | number | 20000 | — |

上下文超过 `min(窗口 × 80%, 窗口 - reserve_tokens)` 时，下一次 prompt 前会先摘要旧轮次（阈值与 footer 的 `ctx` 变色点一致）；token 估算对 CJK 按 1 字符 ≈ 1 token 计。`reserve_tokens` 只在它比 20% 窗口更大时才会提前触发，小窗口不会因此掉到 0。

### 凭据命令（`api_key_command`）

`api_key` 为空时执行一条命令，取首个非空输出行作为 Key：订阅 token、vault 读取（`op read …`）、`gh auth token` 这类都不必把明文写进配置。5 秒超时，输出不进日志、不写回配置，失败只打一条 warning。显式 `api_key`（设置项 / `--api-key` / 环境变量）始终优先，命令不执行。

**Key 过期会自动换一次。** provider 拒绝这个 Key（`401`/`403`，以及 Google 的 `API_KEY_INVALID`）且 Key 来自命令时，重新执行一次命令并用新 Key 重试该请求；每个请求最多重试一次，重试仍失败就按原样报错。同一时刻并发失败的请求共用一次命令执行（2 秒窗口），不会打出 N 个 vault 查询。用户自己填的 Key 永远不会被命令替换：只有当请求里的 Key 仍是命令当初给出的那个时才会刷新。

### 已配置模型（model profiles）

`model`/`base_url`/`api_key`/`context_tokens` 只是"此刻生效的一套值"：换模型要同时改四五个字段，从 A 家换到 B 家再换回来，A 家的 Key 已经被冲掉了；本地模型每次都得重填端点和窗口。`model_profiles` 把这套值打包成具名条目，`model_profile` 记住选中的是哪一条：

```json
{
  "model_profile": "local-vllm",
  "model_profiles": [
    {
      "name": "deepseek",
      "model": "deepseek-chat",
      "preset": "deepseek",
      "provider": "deepseek",
      "base_url": "https://api.deepseek.com/v1",
      "api_key": "sk-...",
      "context_tokens": null
    },
    {
      "name": "local-vllm",
      "model": "qwen2.5-coder-7b",
      "provider": "openai",
      "base_url": "http://127.0.0.1:8000/v1",
      "api_key": "local",
      "context_tokens": 32768
    }
  ]
}
```

规则：

- 选中一条（`model_profile`）就把它的 `model`/`provider`/`base_url`/`api_key`/`context_tokens` **镜像**到上面的扁平字段，运行期仍然只读扁平字段，所以剪枝、压缩、计费的行为不变。
- 条目没有 `base_url`（例如只写 `model` 的聚合端点）时沿用当前端点；条目没有 `api_key` 会**清空**扁平字段里的 Key —— 宁可下一次请求报"缺 Key"，也不要把上一家厂商的 Key 发到另一个端点（尤其是 localhost）。
- 条目没有 `context_tokens` 时上下文窗口取自模型目录（`models.json` / 内置）；本地模型建议写死窗口，否则预算为 0、压缩与剪枝都不生效。
- `model_profile` 为空 = 自定义：四个扁平字段就是全部真相，不写回任何条目。
- 老配置（只有扁平字段、没有条目）在**加载时**迁移成一条 `default` 并选中（只在 `api_key` 非空时迁移；全新安装保持自定义）。迁移不改写扁平字段，下次保存时条目才落盘。迁移只做一次（记为 `profiles_initialized`，单个内部标牌），显式把条目删空后不会再凭空造一条。
- 切换与新增入口：TUI `/models`（见 [tui.md](tui.md#模型选择器)）、设置面板的 `Profile` 一行、`wind-pi config set model-profile <name>`；`config profiles` 列出全部条目与当前生效项，`-m <name|模型 id>` 也能直接选中一条。

### 工具与扩展

| 字段 | 类型 | 默认 | 对应参数 |
| --- | --- | --- | --- |
| `tools` | string[] | null（默认集） | `-t/--tools`（**替换**） |
| `exclude_tools` | string[] | null | `-xt/--exclude-tools`（**替换**） |
| `no_tools` | bool | false | `-nt/--no-tools` |
| `no_builtin_tools` | bool | false | `-nbt/--no-builtin-tools` |
| `components` | path | null（自动探测） | `--components` |
| `no_components` | bool | false | `--no-components` |
| `no_mcp` | bool | false | `--no-mcp` |
| `skills` | path[] | null | `--skill`（**追加**） |
| `prompt_templates` | path[] | null | `--prompt-template`（**追加**） |
| `no_skills` | bool | false | `--no-skills` |
| `no_prompt_templates` | bool | false | `--no-prompt-templates` |
| `system_prompt` | string | null | `--system-prompt` |
| `append_system_prompt` | string[] | null | `--append-system-prompt`（**追加**） |
| `no_context_files` | bool | false | `-nc/--no-context-files` |
| `shell` | string | null（`WIND_PI_SHELL`） | — |
| `faces` | string[] | null | `face=<builtin-id>` 或 `face=wasm:<组件路径>`；未列的面用内置默认。`store` 与 `renderer` 的 `wasm:` 会接到生产路径（会话后端 / 首帧前注入渲染集） |

### 跨会话记忆

| 字段 | 类型 | 默认 | 对应参数 |
| --- | --- | --- | --- |
| `memory.enabled` | bool | false | `--memory` / `--no-memory` |
| `memory.inject_chars` | number | 4000 | — |
| `memory.inject_tokens` | number | 空 | — |
| `memory.eval_mode` | `off`/`task`/`turn` | task | — |
| `memory.eval_every_turns` | number | 3 | — |
| `memory.long_term_tokens` | number | 空（用注入预算） | — |
| `memory.session_tokens` | number | 600 | — |
| `memory.daily_tokens` | number | 500 | — |
| `memory.days_to_inject` | number | 3 | — |
| `memory.auto_write_session_daily` | bool | true | — |
| `memory.inject_daily` | bool | true | — |

默认关闭：开启后每条记忆都占用每次请求的 prompt token。`eval_mode` 是唯一的抽取开关，同时控制分层记忆评估的时机（任务结束与压缩之后、run 内每 N 轮、或关闭）——`/compact`、`/session new` 与一次性模式结束都走同一个评估器，一次调用产出 L3 候选 + L1/L2，旧的 `memory.extract` 已移除（老配置里残留该键会被忽略）。`auto_write_session_daily` 决定任务结束后**写不写** L1/L2，`inject_daily` 决定 recall 时**能不能注入** L2——L2 不常驻，只在 `/memory recall` 之后那一次请求里出现；一次性模式没有 recall，因此只写不注入。`long_term_tokens` 与 `inject_tokens` 是同一个预算的两个名字，`set` 任一键都会同步两者。`inject_chars` 是字符口径的旧字段，只在两个 token 键都为空时按 4 字符 = 1 token 参与换算；`memory-inject-chars` 这一行可以设置，设置时会清空那两个 token 键，否则这一行会接受一个不生效的数字。`eval_every_turns` 在 `turn` 模式下按**用户轮次**计数（一次任务算一轮），未到间隔的轮次留到下一次一并评估。这些字段在设置面板的 `Memory` 页都有对应行，也可以用 `wind-pi config set memory-*` 直接改，不需要手写 `config.json`。文件位置与命令见 [memory.md](memory.md)。

### 权限与范围

| 字段 | 类型 | 默认 | 对应参数 |
| --- | --- | --- | --- |
| `allow_hosts` | string[] | 仅 loopback | `--allow-host`（**追加**） |
| `allow_private` | bool | false | `--allow-private` |
| `allow_any` | bool | false | `--allow-any` |
| `allow_risk` | `none`/`low`/`medium`/`high`/`critical` | `medium` | `--allow-risk` |
| `allow_dirs` | path[] | 无 | `--allow-dir`（**追加**） |
| `listen_any` | bool | false | `--listen-any` |
| `net_probe` | `host:port` | null | `--net-probe` |
| `proxies` | string[] | null | `--proxy`（**追加**） |
| `proxy_file` | path | null | `--proxy-file` |
| `component_limits` | object | null | `--component-limit` |
| `approve` | bool | null（询问） | `--approve` / `--no-approve` |

`component_limits` 在文件里是对象，在命令行与面板里用 `id:instances:memory_mb` 的逗号列表：

```json
{ "component_limits": { "wt.sqlmap": { "instances": 2, "memory_mb": 256 } } }
```

```bash
wind-pi config set component-limits wt.sqlmap:2:256,wt.cve::512
```

省略的数字表示沿用宿主默认（`instances` 1、`memory_mb` 512）。

### 会话与输出

| 字段 | 类型 | 默认 | 对应参数 |
| --- | --- | --- | --- |
| `workdir` | path | null（启动目录） | `-C/--cwd` 的默认值 |
| `session_dir` | path | null（`<cwd>/sessions`） | `--session-dir` |
| `store` | `jsonl`/`sqlite` | `sqlite` | `--store` |
| `reflector` | `rule`/`none` | `rule` | `--reflector` |
| `planner` | `static`/`recursive` | `static` | `--planner` |
| `planner_analyze` | bool | false | `--planner-analyze`；`goal_enabled` 时自动为 true |
| `goal_enabled` | bool | false | `--goal`（需 `planner=recursive`，否则自动关闭） |
| `max_revisions` | int | 2 | `--max-revisions` |
| `no_session` | bool | false | `--no-session` |
| `mode` | `text`/`json`/`rpc` | `text` | `--mode` |

### 界面

| 字段 | 类型 | 默认 | 对应参数 |
| --- | --- | --- | --- |
| `theme` | `dark`/`light`/`none`/主题名 | null（dark） | `--theme` |
| `font_size` | number | null | `--font-size` |
| `verbose` | bool | false | `--verbose` |

### 不进 settings 的参数

`--help`、`--version`、prompt 正文、`--list-models`
描述的是"这一次运行做什么"，不是持久配置，因此只存在于命令行。会话的选择不在这里：
它是 TUI 的 `/session`，命令行不再有 `-c/--continue`、`--resume`、`--session`、`--fork`、`--name`。

### 列表合并规则

可叠加的列表（`allow_hosts`、`allow_dirs`、`proxies`、`skills`、`prompt_templates`、`append_system_prompt`）
命令行值**追加**在配置之后；工具选择器（`tools`、`exclude_tools`）命令行**替换**配置，因为两套模式混在一起没有可预测的语义。
配置里的 `exclude_tools` 始终生效，`-t` 不能意外把被排除的工具加回来。

## 项目 settings

`<cwd>/.wind-pi/settings.json` 按键递归覆盖全局设置（对象递归合并，标量与数组整体替换）。适合按项目固定模型、压缩参数或端点。

```json
{
  "model": "deepseek-chat",
  "base_url": "https://api.deepseek.com/v1",
  "compaction": { "reserve_tokens": 32000 }
}
```

项目 settings 只在该目录**已被信任**时加载（`--approve` 或 `/trust` 记录），与项目里的其他资源一致；环境变量标签 `WIND_PI_*` 同样优先于文件。

## 优先级

```
内置默认 < 全局 config.json < 项目 .wind-pi/settings.json < 环境变量 < 命令行参数
```

工作目录单独一条链：`-C/--cwd` > `WIND_PI_WORKDIR` > `config.json.workdir` > 启动目录。生效时会切换进程目录，让工具相对路径与项目配置发现一致。

环境变量见 [cli.md](cli.md#环境变量)。

## 模型目录

`models.json` 是 `ModelInfo` 数组，按 `id`（忽略大小写）覆盖内置条目或新增：

```json
[
  {
    "id": "my-model",
    "provider": "openai",
    "context_window": 64000,
    "max_output": 8192,
    "reasoning": false
  }
]
```

用途：

- `settings.context_tokens` 为 `null` 时，压缩预算与已配置模型的窗口都取自模型目录的 `context_window`。
- 模型选择器的预设列表、`Ctrl+P` 未配置时的回退循环、`--list-models` 都来自这里。
- `provider` 字段仅供展示（provider 选择仍由 `provider`/base URL/模型名决定）。
- 这里是**元数据**：端点与凭据不在这里，而是写在已配置模型里（`config.json.model_profiles`）。想存本地模型就新建一条条目，不要往 `models.json` 塞端点。

内置模型：来自 `src/providers.rs` 的 11 家国内预设，共 30 余个模型——DeepSeek（`deepseek-chat`/`deepseek-reasoner`）、百炼（`qwen-max`/`plus`/`turbo`/`long`）、智谱（`glm-4.6`/`glm-4.5`/`glm-4-plus`/`glm-4-flash`）、月之暗面（`kimi-k2-0905-preview`/`moonshot-v1-*`）、火山方舟（`doubao-*`）、混元、千帆（`ernie-*`）、星火、硅基流动、MiniMax、阶跃星辰。`wind-pi --list-models` 可查完整列表。

单价字段是 USD，国内厂商按 CNY 计价，内置条目不填价格（`cost_*` 为 0，UI 不估算费用）；需要计价时在 `models.json` 里覆盖对应模型的 `cost_input` / `cost_output`。

`thinking_budgets` 逐模型覆盖思考预算（键是小写档位名），用来给某个模型单独调大或调小：

```json
[
  { "id": "claude-sonnet-4-5", "provider": "anthropic", "context_window": 200000,
    "thinking_budgets": { "high": 16384 } }
]
```

只影响带显式 budget 的协议（Anthropic / Google）；OpenAI 系走 `reasoning_effort` 枚举。

## 首次配置与 `wind-pi config`

首次启动（缺少 API Key 或工作目录）时，交互终端会先走一遍向导：选服务商 → 选模型 → 填 Key（回车可读该厂商的环境变量）→ 填工作目录 → 保存。向导的结果存成一条**已配置模型**（名字就是厂商 id），之后再换模型直接 `/models` 选条目即可。非交互场景（`--mode json|rpc`、管道、脚本）不会弹向导，只打印提示。

```bash
wind-pi config                     # 按组显示已设置的值 + 配置/会话路径
wind-pi config path                # 配置文件路径
wind-pi config keys [group]        # 列出全部键：类型 / 当前值 / 默认值
wind-pi config list                # 11 家预设及其模型、端点、Key 环境变量
wind-pi config profiles            # 已配置模型（* = 当前生效）
wind-pi config get <key>           # 取单个设置
wind-pi config set <key> <value>   # 改单个设置并保存
wind-pi config setup               # 重走向导
```

- 键名与命令行参数一致（`allow-risk`、`no-mcp`、`session-dir`…）；列表型用逗号分隔，`allow_hosts` 这类复数键也接受单数写法（`allow-host`、`proxy`、`skill`、`prompt-template`）。
- 空值表示清除并回到默认：`wind-pi config set allow-any ""`；数字型键也接受 `none`。
- `provider` 接受预设 id 或别名（`qwen`/`kimi`/`glm`/`doubao`/`ernie`/`sf`…），切换后端点跟着换；当前模型不在新厂商名下时自动换成该厂商的第一个模型。
- `workdir` 必须是已存在的目录，否则拒绝写入；`model`、`base-url` 不接受空值。
- `config set model-profile <name>` 选一条已配置模型；名字不存在就以当前值新建一条（接着用 `config set model|base-url|api-key|context-tokens` 改的就是这一条）。写 `""` 退回自定义。
- `model`/`provider`/`base-url`/`api-key`/`context-tokens` 改的是**当前生效**的值，并同步回选中的条目；不选条目（`model_profile` 为空）时就只改扁平字段。
- `-m/--model` 也接受已配置模型名：命中条目就地把端点/Key/上下文一起换掉。
- `config set` 只写全局 `config.json`；项目级配置请编辑 `<cwd>/.wind-pi/settings.json`。

分组名：`model`、`tools`、`scope`、`session`、`interface`，例如 `wind-pi config keys scope`。

## TUI 设置面板

`/config` 打开，共 5 页，与 `settings.json` 的分组一一对应：

| 页 | 内容 |
| --- | --- |
| Model | 已配置模型（Profile）、模型、厂商、端点、Key、上下文、token/温度、思考等级、轮数、压缩参数、场景模型 |
| Tools & extensions | 工具选择、组件目录、MCP、技能/模板开关、系统提示、shell |
| Scope & permission | 允许主机/目录、私有网段、allow-any、风险上限、代理、监听、组件限额、项目信任 |
| Session & output | 工作目录、会话目录、不落盘、输出模式 |
| Interface | 主题、字号、颜色、verbose |

键位：`Tab` / `Shift-Tab` 切页，`↑` / `↓` 选字段，`Enter` 保存，`Esc` 取消。空字段以灰色显示期望取值（`true / false`、`comma-separated` 等）。

保存只重写面板可见的字段：`proxies`、`component_limits` 这类只能在 `config set` 里改的项保持原值。
面板与 `config set` 共用同一张字段表（`src/settings/spec.rs`），不存在两处口径不一致。

`Profile` 一行的三种情况：

1. 输入**已存在的名字** → 套用那条的模型/端点/Key/上下文（面板里这四行随之更新），其它行不参与本次保存。
2. 输入**新名字** → 以面板里当前这套值新建一条并选中。
3. 留空 → 自定义模式，四行只影响扁平字段，不进条目列表。

## 密钥存储

- 配置文件明文保存；需要更强保护时把配置目录指向加密卷，或改用环境变量 / 外部凭据管理。
- Unix 保存时使用 0600 权限。
- TUI 设置面板对非编辑字段显示掩码（前 4 + 后 4）。
- `auth status` 输出掩码 key；`Model` 的 `Debug` 输出 `<redacted>`。

## 配置目录不可写时

目录按上面的顺序探测，第一个可创建、可写入的胜出：exe 目录在 `C://Program Files` 之类位置不可写时，会回退到 `~/.wind-pi`、`%APPDATA%\wind-pi` 或当前目录 `.wind-pi`；`auth`/保存设置时错误会提示可写目录。Git Bash 中设置 `WIND_PI_HOME=/tmp/...` 会被 Rust 当作当前盘的 `\tmp`，请使用 Windows 绝对路径。
