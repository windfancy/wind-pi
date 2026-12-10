# 12 面插件样例

`wit/plugin/` 的 12 面契约各对应一个 world（`wit/plugin/worlds.wit`）。这里的样例用
`wit-bindgen` 生成绑定、编译成 `wasm32-wasip2` 组件，由宿主
`crates/host/src/wasm/faces.rs` 实例化，并包装成与内置实现同类型的 typed port。

## 已实现

| 样例 | 面 | 它做什么 |
| --- | --- | --- |
| `budget-plugin/` | budget | 用到半数额度就收尾（内置是全数额度才收尾） |
| `reflector-plugin/` | reflector | 只在 `error` 且已有文本时重试一次 |
| `context-plugin/` | context | 注入一段低优先级的工作区说明 |
| `command-plugin/` | command | 新增 `/hello <name>` 命令 |
| `hook-plugin/` | hook | 拒绝 payload 含 `DENY-ME` 的请求 |
| `compactor-plugin/` | compactor | 汇报压缩行数并保留最后三行；`retain` 与内置同义 |
| `planner-plugin/` | planner | 返回 `parse_plan` 可解析的 JSON 两步计划 |
| `store-plugin/` | store | 内存后端，带版本 CAS（过期写返回 `version-conflict`） |
| `renderer-plugin/` | renderer | 认领 `diff`，加/删行标 `diff-add`/`diff-del`，按**字符**宽度裁剪 |
| `tool-plugin/` | tool | 两个工具：`plugin.echo`（Low、可并发）、`plugin.sweep`（`force:true` 时升到 High、不可并发） |

每个都与内置实现行为不同，用来证明"替换内置面"是真的生效，而不是同义重复。

尚未有样例：`provider`（需要 resource 流）、`channel`（契约限定 builtin/proc 载体，wasm 不适用）。
适配模式相同，按下面步骤增加。

## 构建

```bash
rustup target add wasm32-wasip2
./samples/build-face-plugins.sh
```

脚本把产物复制为 `testdata/wt.<name>.wasm`，测试直接读该路径。

## 配置

`faces` 设置项用 `wasm:` 前缀指向组件文件：

```json
{
  "faces": {
    "budget": "wasm:testdata/wt.budget-plugin.wasm",
    "reflector": "wasm:testdata/wt.reflector-plugin.wasm",
    "context": "wasm:testdata/wt.context-plugin.wasm",
    "command": "wasm:testdata/wt.command-plugin.wasm",
    "hook": "wasm:testdata/wt.hook-plugin.wasm"
  }
}
```

未加前缀或写 `builtin.*` 时用内置实现。装配失败只记 warning 并回退，不会让启动失败。

`store` 与 `renderer` 两个字面前缀 `wasm:` 会真正改变运行行为：

- `store`：经 `src/store_bridge.rs` 适配成 `SessionStore`，成为会话的真实后端。组件只加载一次，
  会话管理器与 registry 共享同一实例——两个实例的内存不互通，会读到自己写之外的空存储。
- `renderer`：在首帧前注入渲染集，按 `priority` 排在 markdown（10）与 plain（0）之前。
- `tool`：组件工具经 `PortTool` 进入 `ToolRegistry`，和内置/MCP 工具同等对待。组件只声明风险档位，
  审批与门禁仍在内核——组件说"这次是 High"，内核决定要不要问人。

## 写一个新面

1. 复制 `budget-plugin/`，改 `wit_bindgen::generate!` 的 `world`（如 `reflector-plugin`）；
2. 实现对应的 `exports::wind_pi::plugin::<face>::Guest`，`init` 里把 `kind` 改成该面；
3. 在 `faces.rs` 参照 `load_budget_slot` 增加该面的 typed 适配；
4. 把面名加进 `plugin_assembly::build_registry` 的 `wasm:` 分支。

`host` import 只实现了 `call`（拒绝一切能力）、`emit`（空）、`log`（stderr）。
面适配不授予额外能力时，插件无法通过该面触达文件系统。
