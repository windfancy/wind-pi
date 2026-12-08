# 资源：skills、prompt templates、themes、keybindings

所有资源都是普通文件，不需要运行时；`/reload` 重新扫描。

## 目录

```text
<配置目录>/          # 默认是 exe 所在目录
  skills/<name>/SKILL.md          或 skills/<name>.md
  prompt-templates/<name>.md
  themes/<name>.json
  keybindings.json
  mcp.json
<项目>/.wind-pi/
  skills/...
  prompt-templates/...
```

项目目录里的同名资源覆盖用户目录；`--skill` / `--prompt-template` 显式路径优先。
项目资源需要 [trust](mcp.md#项目信任)，未信任时不会读取。

## Skills

`SKILL.md` 可带 frontmatter：

```markdown
---
name: review
description: Review a diff before committing
---
Read the diff, list findings by severity, and propose fixes.
```

- `name` 缺省时用目录名（`skills/review/SKILL.md` → `review`）或文件名。
- `description` 进入 system prompt 的 `<skills>` 段，模型据此决定是否加载。
- 召回：首个任务提交时按关键词把最多 3 个匹配的 skill 全文注入 `<skills>`
  （`<skill name="…">` 块），其余仍只列一行名字与描述；没有匹配或还没有任务时
  退回全量列名。关键词是长度 ≥3 的英文词（去掉停用词）与中文二字窗口。
- 系统提示的附加段（工具、skills、memory）有总字符预算：上下文窗口的 1/8
  （按 4 字符/token 估算），放不下的段整段丢弃，工具段优先保留。
- 用户执行 `/skill:review` 时，正文作为 user 消息注入；没有额外工具。
- `/skills` 列出已加载的 skills 与模板；输入 `/` 时补全列表里也能看到。

## Prompt templates

`prompt-templates/<name>.md` 注册为 `/<name>`，正文成为 user 消息。
变量：`{cwd}`、`{args}`、`{selection}`（当前没有编辑器选区，替换为空串）。

```markdown
Commit the staged changes in {cwd}. Extra instructions: {args}
```

`/review src/main.rs` → `... Extra instructions: src/main.rs`。

## Themes

内置 `dark`、`light`、`none`。自定义主题是 JSON，字段都可省略，省略时取 dark 的值：

```json
{
  "accent": "#2aa198",
  "text": "reset",
  "dim": "darkgray",
  "error": "red",
  "user": "green",
  "tool": "cyan",
  "code": "yellow",
  "diffAdd": "green",
  "diffRemove": "red"
}
```

颜色支持 `#RRGGBB`、`R,G,B` 和 ratatui 颜色名。

- `/theme <name|path>`：内置名、`themes/<name>.json` 或 `.json` 文件路径。
- `/theme <path>.json`：直接加载文件。
- `--theme <name|path>`：启动时覆盖。

## Keybindings

`<配置目录>/keybindings.json` 把动作 id 映射到一个键或键列表：

```json
{
  "app.tools.expand": ["ctrl+o", "alt+o"],
  "app.model.cycleForward": "ctrl+p",
  "app.quit": []
}
```

- 空数组禁用该动作。
- 未知动作、无法解析的键会打印 warning，默认键保留。
- 任何无参命令都可绑为 `cmd.<name>`（`cmd.plan`、`cmd.instances`、`cmd.compact`…），与内置动作同一张表；
  带参数的命令（`/cd`、`/tools on|off`）不在此列。命令绑定在普通字符输入之前生效。
- `/hotkeys` 显示当前生效的键。
- 可用动作：`app.interrupt`、`app.quit`、`app.tools.expand`、`app.model.cycleForward`、
  `app.model.cycleBackward`、`app.thinking.cycle`、
  `app.transcript.clear`、`app.scroll.pageUp`、`app.scroll.pageDown`、
  `app.scroll.lineUp`、`app.scroll.lineDown`、`app.queue.takeBack`。
- 旧配置里的 `app.mouse.toggle` 已移除，保留该键只会得到一条未知动作 warning，不影响启动。

键名：单字符、`esc`、`enter`、`tab`、`backspace`、`delete`、方向键、`home`、`end`、
`pageup`、`pagedown`，前缀 `ctrl+`、`alt+`、`shift+`。
