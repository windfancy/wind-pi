# wind-pi 文档

wind-pi 是用 Rust 写的极简编码智能体：单二进制、无运行时依赖、启动不联网。本文档描述当前实现的行为，不描述计划中的功能（计划见 [roadmap.md](roadmap.md)）。

## 阅读顺序

| 文档 | 内容 |
| --- | --- |
| [architecture.md](architecture.md) | 分层、模块、请求数据流、任务模型、设计决策 |
| [cli.md](cli.md) | 命令行参数、三种输出模式、`auth` 子命令、退出码 |
| [configuration.md](configuration.md) | 配置目录、settings 字段、优先级、模型目录、密钥存储 |
| [sessions.md](sessions.md) | 会话格式（entry 树）、SQLite 与 JSONL 两个后端、恢复、压缩、导入导出、分享 |
| [tools.md](tools.md) | read / write / edit / bash / grep / find / ls / powershell |
| [providers.md](providers.md) | OpenAI 兼容、Anthropic、Google、Bedrock、thinking、重试 |
| [tui.md](tui.md) | 布局、键位、命令、主题、补全、复制、中止 |
| [resources.md](resources.md) | skills、prompt templates、主题文件、keybindings.json |
| [mcp.md](mcp.md) | MCP 服务器与项目信任 |
| [memory.md](memory.md) | 跨会话记忆：开关、文件格式、写入时机与命令 |
| [extensions.md](extensions.md) | WASM 组件工具（Phase 2：网络/存储能力） |
| [boundaries.md](boundaries.md) | 三层边界：信任（加载什么）、Scope（目标在哪）、隔离（执行时被限制了什么） |
| [development.md](development.md) | 构建、测试、CI、代码地图、调试 |
| [feature-inventory.md](feature-inventory.md) | **功能清单与台账**：每项功能的状态（现有/新增/改动/去掉）与进度（完成/未完成/回退/不做）；每次改动必须更新 |
| [plugin-architecture.md](plugin-architecture.md) | 插件化方案：12 个插接面、四层 crate、生命周期与分片计划（未实现） |
| [redesign.md](redesign.md) | 架构重构记录：设计稿逐条处置、决策理由、现状结构、遗留 |
| [roadmap.md](roadmap.md) | 能力边界（做什么、不做什么、为什么）、后续计划、已知限制 |

## 快速约定

- 二进制名：`wind-pi`。
- 配置目录：默认 **exe 所在目录**（`config.json`、`skills/`、`components/` 与程序同级），可被 `WIND_PI_HOME` 覆盖；不可写时回退到 `~/.wind-pi`、`%APPDATA%\wind-pi` 或当前目录的 `.wind-pi`。
- 交互界面：TUI（默认）；`--mode json|rpc` 用于自动化。
- 消息与会话格式：camelCase 字段、content blocks、`toolResult` 角色、entry 树
  （`SESSION_VERSION` 4）；默认存在 `<session_dir>/sessions.db`（SQLite），
  `--store jsonl` 时是一行一个 entry。格式一改就是会话不兼容，因此按协议对待。
- 项目资源（settings、MCP、组件、skills）需要信任后才加载。
- 依赖全部精确固定版本；CI 在 `.github/workflows/ci.yml`。
