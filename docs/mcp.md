# MCP 服务器与项目信任

## MCP

wind-pi 通过 stdio 连接 MCP 服务器，把它们的工具注册为 `mcp__<server>__<tool>`。

配置写在 `<配置目录>/mcp.json`，项目可放 `.wind-pi/mcp.json`（需要 trust；同名服务器以项目为准）：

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

- `command`：可执行文件；`args`、`env` 可选；`enabled: false` 跳过。
- `risk`：该服务器全部工具的风险档（`none`/`low`/`medium`/`high`/`critical`），
  默认 `medium`。MCP 服务器是任意本地代码，需要用 `--allow-risk` 收紧时
  把它写成 `high`（或更高），否则它们与内置工具同属默认档。
- 启动时每个服务器先 `initialize`，再 `tools/list`；`tools/call` 的结果取 text 块。
- 单个服务器启动失败或超时（15s 启动、30s 请求）只打印 warning，不影响启动。
- `--no-mcp` 不启动任何服务器。
- 工具名会做 provider 安全化并截断到 64 字符。
- 工具同样参与 `--tools` / `--no-builtin-tools` 过滤；`--no-tools` 关闭全部。
- 服务器进程随 wind-pi 退出而结束（`kill_on_drop`）。
- TUI 里 `/mcp` 列出每个服务器的工具数量、错误或 disabled 状态；`/mcp reload` 重连并用新工具替换旧的 `mcp__*` 工具（运行中也安全，下一轮生效）。
  临时禁用某个服务器用 `"enabled": false`，`/mcp reload` 或重启后生效。

## 项目信任

工作目录可以自带 settings、MCP 服务器、WASM 组件、skills 和 prompt templates，
它们能读写文件、访问网络。未信任的目录不会加载这些资源：

```bash
wind-pi --approve     # 信任并保存
wind-pi --no-approve  # 本次不信任
```

TUI 里 `/trust` 保存信任并立即重新加载 settings、resources 和 keybindings。
组件（WASM）在启动时构建工具注册表，信任后需要重启才会加载。

需要信任的资源：

- `.wind-pi/settings.json`、`.wind-pi/mcp.json`、`.wind-pi/keybindings.json`
- `.wind-pi/skills/`、`.wind-pi/prompt-templates/`
- `Component/`、`components/`（WASM 组件）

决定保存在 `<配置目录>/trust.json`，按规范化后的绝对路径记录。

信任只控制**加载**，不是执行沙箱：被信任的工具仍以当前用户权限运行。
WASM 组件的能力边界（Scope、风险审批、审计）见 [extensions.md](extensions.md)。
