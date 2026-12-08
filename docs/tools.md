# 工具参考

## 注册与过滤

默认工具集：`read`、`write`、`edit`、`bash`、`grep`、`find`、`ls`、`ask_question`，Windows 额外有 `powershell`。
MCP 服务器注册的工具名为 `mcp__<server>__<tool>`，同样参与 `--tools` 过滤。

- `--tools read,grep`：只启用列出的工具（纯名称未匹配到工具时报错）。
- `--tools -bash,+grep`：在默认集上移除/追加；`--tools '+*scan*'` 支持 `*` 与 `?` 通配。
- `--exclude-tools bash`：等价于 `--tools -bash`。
- `--no-tools`：空工具集（含 wasm）；`--no-builtin-tools`：只关内置，保留 wasm 组件。
- `+`/`-` 与 `--exclude-tools` 未匹配到工具时打印 warning。
- 未注册的工具仍可能被模型调用；调用会得到 `Unknown tool: <name>` 的 error result。

## ask_question

```json
{"question":"Which file?","options":["a.rs","b.rs"]}
```

- 最多 9 个选项；用户可直接输入自己的答案。
- TUI 弹出面板：输入后 Enter 提交，`1`-`9` 直接选择，Esc 取消。
- 一次性/JSON/RPC 模式没有交互前端，工具立即返回 error result，不会阻塞运行。
- 结果文本为 `User answer: ...`；取消或空答案是 error result。

工具通过 `Tool` trait 注册：

```rust
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn spec(&self) -> ToolSpec;
    fn execute<'a>(&'a self, arguments: &'a Value, context: &'a ToolContext)
        -> Pin<Box<dyn Future<Output = Result<ToolOutput>> + Send + 'a>>;
}
```

`ToolOutput { text, is_error, details, images }`。错误（`Err`）会被注册表转成 `is_error` 的文本结果；图片随结果返回。

## 并发与文件安全

- 同一批 tool call 并发执行（`join_all`），结果按源顺序写回 transcript。
- `write`/`edit` 先取按绝对路径的进程内异步锁（`ToolContext::file_lock`），再取跨进程租约
  （`src/lock.rs`：目标同目录的 `.<name>.wind-pi.lock`，写 pid；持有者已死或锁文件不可解析且过期
  才可抢占，等待上限 5 秒）。这样两个 wind-pi 实例的「读-改-写」也不会交错。
- 只读工具（`read`/`grep`/`find`/`ls`）不加锁。
- 写文件使用同目录临时文件 + rename（`write_atomically`），保留原文件权限；磁盘满或中断不会留下半文件。
- bash 超时/取消/任务被 drop 时杀整个进程树（Windows Job Object，Unix 进程组）。

## 输出限制

| 场景 | 限制 |
| --- | --- |
| read 文本 | 2000 行或 50KB（先到者），提示用 offset 继续 |
| read 文件大小 | 10MB（文本）、5MB（图片） |
| bash 捕获 | 每流最多保留尾部 1MB；结果 2000 行或 50KB |
| grep | 默认 500 条匹配；单文件 >2MB 跳过；二进制跳过；行截断 500 字符 |
| find | 默认 1000 条结果 |
| ls | 默认 500 条 |

## read

```json
{"path":"src/main.rs","offset":1,"limit":200}
```

- `path`：相对 `cwd` 或绝对路径。
- `offset`：1-based；超出文件行数报错。
- `limit`：最多读取行数。
- 文本按原始行输出（不带行号），截断时附 `[Showing lines X-Y of Z. Use offset=N to continue.]`。
- 图片扩展名（png/jpg/jpeg/gif/webp/bmp）检测为图片：返回 `Read image file [mime] (image attached)` 与 base64 图片；provider 会把它作为图片内容发送。
- 文件不存在/不是 UTF-8/过大时返回错误。

## write

```json
{"path":"src/new.rs","content":"..."}
```

创建父目录并原子覆盖，返回 `Successfully wrote to <path>`。

## edit

```json
{
  "path":"src/lib.rs",
  "edits":[
    {"oldText":"let x = 1;","newText":"let x = 2;"}
  ]
}
```

- 每个 `oldText` 必须在**原始文件**中唯一匹配；多处匹配、找不到、区间重叠都会失败。
- 内部按行容错匹配：精确匹配失败时，按行 `trim` 比较（缩进/行尾空白差异可匹配），仍要求唯一。
- 保留 BOM 与每一行自己的换行风格（CRLF 不会被全文件改写）。
- `oldText` 与 `newText` 的 `\r\n` 会归一化；`newText` 使用被替换行的换行风格写回。
- 成功返回 `Successfully replaced N block(s) in <path>.`；`details` 含 `replacements` 与 unified `diff`（TUI 展开时着色）。

## bash

```json
{"command":"cargo test","timeout":120}
```

- `timeout`：秒，`0 < timeout <= 86400`；省略则无超时。
- Shell 选择：`WIND_PI_SHELL` > Windows 上的 Git Bash（跳过 System32 的 WSL 启动器，并探测能否启动）> Windows `cmd /C` > 其他平台的 `$SHELL`/`sh -c`。
- stdout 与 stderr 都捕获；stdout 在前、stderr 在后拼接（不保证交错顺序），整体尾部截断。
- 非零退出码：返回错误结果，附 `Command exited with code N`。
- 超时：杀掉进程树，返回已有输出 + `Command timed out after N seconds`。
- `details` 含 `exit_code` / `truncated` / `timed_out`。

## powershell（Windows）

```json
{"command":"Get-ChildItem","timeout":60}
```

与 bash 相同的执行器（流式捕获、超时、进程树），解释器为 `powershell -NoProfile -NonInteractive -Command`。

## grep

```json
{"pattern":"fn main","path":"src","glob":"*.rs","ignoreCase":false,"literal":true,"limit":100}
```

- `pattern`：默认正则（`regex` crate）；`literal:true` 按字面量。
- `path`：目录或单个文件；默认当前目录。
- `glob`：相对路径过滤；不含 `/` 时按文件名匹配（任意深度）。
- 输出 `path:line: text`；跳过二进制、>2MB 文件、`.git` 等目录。
- 无效正则返回参数错误。

## find

```json
{"pattern":"src/**/*.ts","path":".","limit":1000}
```

- glob：`**/` 匹配零或多级目录，`*` 不跨目录，`?` 单字符。
- 不含 `/` 的 pattern 按文件名匹配任意深度。
- 跳过 `.git`、`node_modules`、`target`、`dist`、`build`、`.venv`、`__pycache__`、`.next`、`out`，不跟随符号链接。
- 输出相对路径，按字母排序。

## ls

```json
{"path":"src","limit":500}
```

- 按字母排序，目录带 `/` 后缀，包含 dotfiles。
- 非目录/不存在返回错误。

## 扩展工具

WASM 组件工具由 `--components` / `WIND_PI_COMPONENTS` 装载，provider 名会把组件 id 中的点号替换为下划线（`hash.identify` → `hash_identify`）。网络/存储能力受 Scope 与 `--allow-risk` 约束，详见 [extensions.md](extensions.md)。

原生工具实现 `Tool` 并在 `ToolRegistry::new(vec![...])` 中注册即可；`ToolContext` 提供 `cwd`、路径解析与文件锁。工具输出中的图片会由 provider 按各自协议发送（OpenAI 追加一条 user 图片消息，Anthropic/Google 内联到 tool result）。
