# 配置参考

## 配置目录

解析顺序（`Settings::default_path`）：

1. `WIND_PI_HOME`（直接作为目录，配置为 `<dir>/config.json`）
2. `~/.wind-pi`
3. `%APPDATA%\wind-pi`（Windows）
4. 当前目录的 `.wind-pi`
5. 旧版目录 `~/.pi-rust`、`%APPDATA%\pi-rust`、`.pi-rust`（改名前的兼容回退，仅在新目录不可写时使用）

启动时探测第一个可创建的候选目录。模型目录、会话、配置都从这里派生：

```
<config_dir>/
  config.json      # 全局 settings
  models.json      # 可选：模型元数据覆盖
  sessions/        # 会话 JSONL（--session-dir 可覆盖）
  components/      # 全局 wasm 组件（启动目录 Component/ 优先）
  components-data/ # wasm 组件数据目录
```

## settings.json

```json
{
  "provider": null,
  "theme": null,
  "model": "gpt-4o-mini",
  "base_url": "https://api.openai.com/v1",
  "api_key": "sk-...",
  "max_tokens": null,
  "temperature": null,
  "thinking": null,
  "font_size": null,
  "scoped_models": null,
  "max_turns": 0,
  "context_tokens": null,
  "compaction": {
    "enabled": true,
    "reserve_tokens": 16384,
    "keep_recent_tokens": 20000
  }
}
```

| 字段 | 类型 | 默认 | 说明 |
| --- | --- | --- | --- |
| `provider` | string/null | null（auto） | `auto`/`openai`/`anthropic`/`google`/`bedrock` |
| `theme` | string/null | null（dark） | TUI 主题：`dark`/`light`/`none` |
| `model` | string | `gpt-4o-mini` | 模型 ID |
| `base_url` | string | `https://api.openai.com/v1` | 端点；Bedrock 可给 `https://bedrock-runtime.<region>.amazonaws.com` |
| `api_key` | string | 空 | API key；保存到文件，Unix 下权限 0600 |
| `max_tokens` | number/null | null | 输出上限；Anthropic 默认 4096 |
| `temperature` | number/null | null | 采样温度 |
| `thinking` | string/null | null | thinking level；`null` 表示不发送 |
| `font_size` | number/null | null | 经典 Windows 控制台字体高度（px）；Windows Terminal 由终端管理 |
| `scoped_models` | array/null | null | Ctrl+P 模型循环范围；null 表示全部 |
| `max_turns` | number | 0 | 单个 prompt 的最大工具轮数；0 = 不限制 |
| `context_tokens` | number/null | null | 请求 token 窗口；`0` 关闭裁剪与压缩；`null` 用模型目录窗口，目录里没有该模型时同样关闭裁剪与压缩 |
| `compaction.enabled` | bool | true | 自动压缩开关 |
| `compaction.reserve_tokens` | number | 16384 | 触发压缩时预留的 token |
| `compaction.keep_recent_tokens` | number | 20000 | 压缩后保留的最近消息 token |

`settings.json` 用 `#[serde(default)]`，缺省字段使用默认值。

WASM 组件目录不放在 `settings.json` 里：用 CLI `--components`、`--no-components` 或环境变量 `WIND_PI_COMPONENTS`。目标授权与风险 gate 也在 CLI：`--allow-host`、`--allow-private`、`--allow-any`、`--allow-risk`。

## 项目 settings

`<cwd>/.wind-pi/settings.json` 按键递归覆盖全局设置（对象递归合并，标量与数组整体替换）。适合按项目固定模型、压缩参数或端点。

```json
{
  "model": "deepseek-chat",
  "base_url": "https://api.deepseek.com/v1",
  "compaction": { "reserve_tokens": 32000 }
}
```

## 优先级

```
内置默认 < 全局 config.json < 项目 .wind-pi/settings.json < 环境变量 < 命令行参数
```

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

- `settings.context_tokens` 为 `null` 时，压缩预算取模型目录的 `context_window`。
- TUI `/models` 列出已知模型与窗口。
- `provider` 字段仅供展示（provider 选择仍由 `provider`/base URL/模型名决定）。

内置模型：gpt-4o-mini、gpt-4o、gpt-4.1、gpt-4.1-mini、o3、o4-mini、deepseek-chat、deepseek-reasoner、claude-sonnet-4-5、claude-opus-4-1、gemini-2.5-pro、gemini-2.5-flash。

## TUI 设置面板

`/config` 或首次启动自动打开，可编辑：

| 字段 | 说明 |
| --- | --- |
| Model | 模型 ID |
| Base URL | 端点 |
| API Key | 密钥（非当前字段时掩码显示） |
| Max tokens / Temperature | 留空用端点默认 |
| Max turns | 0 表示不限制 |
| Context tokens | 留空用模型目录窗口（未收录的模型不裁剪）；0 关闭 |

资源与信任相关的文件和目录见 [resources.md](resources.md) 与 [mcp.md](mcp.md)。
| Thinking | 空或 `off` 不发送 |
| Font size (px) | 经典 Windows 控制台字体高度；Windows Terminal 会提示由终端管理 |

`Tab`/`↑`/`↓` 切换，`Enter` 保存并写入配置，`Esc` 取消。`/model <id>` 与 `/thinking <level>` 可直接修改并保存。

## 密钥存储

- 配置文件明文保存（与 pi 的 auth 文件类似）。
- Unix 保存时使用 0600 权限。
- TUI 设置面板对非编辑字段显示掩码（前 4 + 后 4）。
- `auth status` 输出掩码 key；`Model` 的 `Debug` 输出 `<redacted>`。

## 配置目录不可写时

`WIND_PI_HOME` 指向的目录若不可写，程序会在启动探测阶段回退到 `%APPDATA%\wind-pi` 或当前目录 `.wind-pi`；`auth`/保存设置时错误会提示可写目录。Git Bash 中设置 `WIND_PI_HOME=/tmp/...` 会被 Rust 当作当前盘的 `\tmp`，请使用 Windows 绝对路径。
