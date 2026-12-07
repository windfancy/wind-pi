# Provider 参考

## 模型目录

`src/providers.rs` 是手写维护的唯一来源：11 家国内预设（DeepSeek、百炼、智谱、月之暗面、火山方舟、
混元、千帆、星火、硅基流动、MiniMax、阶跃星辰），每家列出模型 ID、上下文窗口、输出上限与 reasoning 标记。
所有预设都走 OpenAI 兼容的 `/chat/completions`，所以只有一份 provider 实现，预设只提供端点、Key 环境变量名与元数据。

单价字段（`cost_input` / `cost_output` / `cost_cache_read`，单位为 USD/百万 token）内置一律为 0：
国内厂商按 CNY 计价，换算成 USD 只会给出误导性估算，因此 UI 不显示费用。
需要在 `<程序目录>\models.json` 里覆盖对应模型并填价格后，`/session` 与 footer 才会估算费用。

## 选择

`--provider` / `WIND_PI_PROVIDER` / settings `provider`：

| 值 | 协议 |
| --- | --- |
| `auto`（默认） | 按 base URL 与模型名推断，国内预设与自建端点都落到 OpenAI 兼容 |
| `deepseek` `dashscope` `zhipu` `moonshot` `volcengine` `hunyuan` `qianfan` `spark` `siliconflow` `minimax` `stepfun` | 国内预设，协议全部是 OpenAI Chat Completions，别名见 `src/providers.rs` |
| `openai` / `openai-completions` | 任意 OpenAI Chat Completions 兼容端点（自建 vLLM / LM Studio 等） |
| `anthropic` / `anthropic-messages` | Anthropic Messages（保留实现） |
| `google` / `google-generative-ai` | Google Generative AI（保留实现） |
| `bedrock` / `bedrock-converse-stream` | Amazon Bedrock Converse（保留实现） |

`auto` 规则（按顺序）：

1. base URL 含 `anthropic` 或模型名以 `claude` 开头 → Anthropic。
2. base URL 含 `generativelanguage`/`googleapis` 或模型名以 `gemini` 开头 → Google。
3. base URL 含 `bedrock-runtime` 或模型名以 `anthropic.claude`、`amazon.`、`meta.llama`、`mistral.` 开头 → Bedrock。
4. 否则 OpenAI 兼容。

Bedrock 需要 AWS 凭据，`auto` 误判会启动失败；不确定时显式 `--provider`。

## 认证

| Provider | 认证 |
| --- | --- |
| OpenAI 兼容 | `Authorization: Bearer <api_key>` |
| Anthropic | `x-api-key` + `anthropic-version: 2023-06-01` |
| Google | `x-goog-api-key` |
| Bedrock | SigV4（`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_SESSION_TOKEN`），区域 `AWS_REGION`/`AWS_DEFAULT_REGION`（默认 us-east-1） |

API key 来源：settings `api_key`、`WIND_PI_API_KEY`/`OPENAI_API_KEY`、`--api-key`、`auth login`，或 `api_key_command`（Key 为空时执行一条命令取首行）。

Key 被端点拒绝时（`401`/`403`，或 Google 的 `API_KEY_INVALID`）且这个 Key 来自 `api_key_command`，provider 会重跑一次命令并用新 Key 重发该请求，每个请求最多一次；Bedrock 用 AWS 凭据签名，不参与这条路径。详见 [configuration.md](configuration.md#凭据命令api_key_command)。

## 请求与流

### OpenAI Chat Completions

- URL：`{base_url}/chat/completions`，`stream: true`。
- `stream_options.include_usage` 取 usage；`max_completion_tokens`/`temperature` 可选。
- DeepSeek 系（base URL 或模型名含 `deepseek`/`reasoner`）回传上一轮 `reasoning_content`。
- SSE：`delta.content` → 文本；`delta.reasoning_content` → thinking；`delta.tool_calls` → tool call 增量；`finish_reason` → stop reason；usage chunk。
- 兼容性：400 且错误涉及 `max_completion_tokens`/`stream_options`/`reasoning_content` 时，自动改用 `max_tokens`、去掉可选字段并移除 reasoning 重试一次。

### Anthropic Messages

- URL：`{base_url}/messages`，`stream: true`。
- `system` 顶层字段；`tools[].input_schema`；`max_tokens` 必填（默认 4096）。
- `tool_result` 与 `tool_use` 对应；连续 tool result 合并到同一 user turn。
- thinking：`thinking: {type: enabled, budget_tokens}`，并自动抬高 `max_tokens`、移除 `temperature`。
- SSE 事件映射：`message_start`（usage）、`content_block_start`（tool_use）、`content_block_delta`（text/thinking/input_json）、`content_block_stop`、`message_delta`（stop_reason/usage）、`message_stop`。
- thinking 块因缺少 signature 不回传。

### Google Generative AI

- URL：`{base_url}/models/{model}:streamGenerateContent?alt=sse`。
- `contents`（user/model）、`systemInstruction`、`functionDeclarations`、`generationConfig`（maxOutputTokens/temperature/thinkingBudget）。
- 图片用 `inlineData`；tool result 用 `functionResponse`，连续结果合并。
- 事件：`candidates[0].content.parts`（text/thought/functionCall）与 `usageMetadata`；functionCall 生成 `call_N` id。

### Amazon Bedrock Converse

- URL：`{endpoint}/model/{modelId}/converse-stream`；endpoint 含 `bedrock` 时用 base URL，否则按 region 拼 `https://bedrock-runtime.<region>.amazonaws.com`。
- SigV4 签名（POST、`application/json`、payload hash、session token）。
- 请求：`messages`（user/assistant）、`toolUse`/`toolResult`（`status: success|error`）、`system`、`toolConfig.toolSpec.inputSchema.json`、`inferenceConfig`。
- 响应是 AWS Event Stream（二进制帧）；解析 `:event-type` 与 JSON payload：`messageStart`、`contentBlockStart`、`contentBlockDelta`（text/reasoningContent/toolUse.input）、`contentBlockStop`、`messageStop`、`metadata`（usage）。
- 图片格式：png/jpeg/gif/webp（其他跳过）。

## thinking levels

`--thinking` / `/thinking` / settings `thinking` / `WIND_PI_THINKING`：

| level | OpenAI `reasoning_effort` | Anthropic budget | Google budget |
| --- | --- | --- | --- |
| `off` | 不发送 | 不发送 | 0 |
| `minimal` | `minimal` | 1024 | 512 |
| `low` | `low` | 2048 | 2048 |
| `medium` | `medium` | 4096 | 8192 |
| `high`/`xhigh`/`max` | `high` | 8192 | 24576 |

Bedrock Converse 当前不发送 thinking 字段。

单个模型可以用 `models.json` 覆盖某个档位（其余档位仍用上表）：

```json
[
  {
    "id": "claude-sonnet-4-5",
    "provider": "anthropic",
    "context_window": 200000,
    "thinking_budgets": { "high": 16384, "medium": 8192 }
  }
]
```

覆盖只影响带显式 budget 的协议（Anthropic / Google）；OpenAI 系走 `reasoning_effort` 枚举，不看这个字段。

## 提示缓存

Anthropic：system 以 block 数组发送，末尾带 `cache_control: {"type": "ephemeral"}`。缓存的是一条前缀，而接口的顺序是 tools → system → messages，所以这一个断点同时覆盖工具声明与系统提示；对话转录**不进缓存段**，它每轮都变。

- 缓存段必须逐字节稳定：系统提示里任何动态内容（时间戳、当前时间、随机 id）都会让每轮变成未命中。`the_cacheable_prefix_is_identical_between_turns` 守着这条。
- 网关若只认旧格式，会因未知字段返回 400；只有“400 且错误文本提到 `cache_control`”才会自动去掉断点重试一次，其它 400 照常报错。
- 命中量来自响应的 `cache_read_input_tokens`，在 `Usage::summary()`（`/session`、footer）里显示为 `cache read`。

OpenAI 兼容端点由服务端自动缓存，客户端不做任何事；DeepSeek 等的 `prompt_cache_hit_tokens` 不单独解析。

## 重试、超时与错误

- 响应头 90 秒未到：视为失败并重试（只管头部；慢模型不算错，沉默的端点算）。
- 流空闲 120 秒判定失败（所有 provider）。
- 瞬态失败（429 / 5xx / 408 / 连接失败）：最多三次尝试。服务端给了 delta-seconds 形式的 `Retry-After` 就照办（上限 30 秒），否则指数退避（0.5s 起、8s 封顶）。
- 4xx 不重试；Bedrock 每次尝试重新用 SigV4 签名，不重发过期头。
- HTTP 非 2xx：显示服务端 `error.message`（OpenAI/Anthropic/Google/Bedrock 各自的 envelope）。
- 流在没有结束标记时结束：保留已收到的文本，把该轮标为 `error` 并附上原因；未完成的 tool call 全部丢弃（下一轮请求里不能出现没有结果的 `tool_call`）。
- 用户中止（Esc）与上面同一路径：已收到的文本入库，标为 `aborted`。
- `finish_reason == "length"` 且存在 tool call：整批 tool call 作为错误结果，不执行可能被截断的调用。

## 自定义端点

```bash
# OpenAI 兼容（vLLM / LM Studio / 网关）
wind-pi --provider openai --base-url http://127.0.0.1:8000/v1 -m qwen "hi"

# Anthropic
wind-pi --provider anthropic --base-url https://api.anthropic.com/v1 -m claude-sonnet-4-5 "hi"

# Google
wind-pi --provider google --base-url https://generativelanguage.googleapis.com/v1beta -m gemini-2.5-pro "hi"

# Bedrock
export AWS_REGION=us-east-1 AWS_ACCESS_KEY_ID=... AWS_SECRET_ACCESS_KEY=...
wind-pi --provider bedrock -m anthropic.claude-3-5-sonnet-20241022-v2:0 "hi"
```

## 限制

- 没有 OAuth 登录（Copilot / Codex 等）。
- 费用是按模型目录单价本地估算的，不含折扣、阶梯价、缓存写入等 provider 侧规则。
- Bedrock 没有本地的端到端集成测试（SigV4/event stream/解析有单元测试）。
- Anthropic thinking 的 signature 未保存，长对话中 reasoning 不回传。
