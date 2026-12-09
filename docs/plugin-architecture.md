# 插件化架构：极简内核，一切皆插件

> 状态：设计定稿。S0（契约快照）、S1（kern 机制）、S2（内置实现走端口）与 S3（kern
> 侧 12 面端口与示例）已完成；`provider-start` 的 resource 流不在宿主拉取，批量走
> `provider-respond`。
>
> **wt@2 变更**：实际承载 41 个工具的 WASM 载体已统一到 `crates/host/src/wasm/`
> 的 typed 能力域运行时，旧的 `plugin_wasm.rs` 12 面 WASM 适配器已删除；12 面端口
> 契约与 kern Registry 保留。`tool` 面由 `bootstrap + tool` 导出承载，插件通过
> `/plusin load` 显式装载，详见 [extensions.md](extensions.md)。
> 进度见 [feature-inventory.md](feature-inventory.md)。本文档是这份工作的唯一依据。
> 实现期间若契约不够用，停下改本文档再继续——这是唯一允许的返工点。

## 0. 结论

- **内核只做机制**：环、端口、注册表、总线、门禁、装配。不含任何工具、provider、
  存储后端、渲染器、压缩算法。
- **12 个面全部可在运行时替换**，每个面有强类型 WIT 契约与对应 Rust 端口。
- **内置与外部同构**：内置实现与 WASM/进程插件实现同一批 trait，没有第二种装配方式。
- **四层落到 crate**：`kern` / `base` / `feat` / `ui`，依赖单向，编译期强制。

```
crates/kern/   核心层：12 个端口 trait · Slot/Registry · Gate · Bus · Assembly · Loop
crates/host/   插件载体：wasm / proc（只依赖 kern，只做 trait ↔ WIT 翻译）
crates/base/   基础能力层：工具 · provider · store · compactor 的内置实现
crates/feat/   生态层：planner · reflector · budget · hook · command · renderer 的内置实现
crates/ui/     UI 层：channel（tui / text / json / rpc）
src/main.rs    读配置 → Assembly → 启动
```

## 0.1 不能丢的东西（硬约束）

> 逐项状态与进度见 [feature-inventory.md](feature-inventory.md)。实现时每完成一项，
> 在台账里把对应行改成 `完成`。


这次改造是「换装配方式」，不是「重写功能」。下面每一条都必须原样可用，且是每片的
回归门。任何一片丢掉其中一项都算失败。

| 类别 | 必须保住 |
| --- | --- |
| 工具 | 8 个内置 + `powershell`（Windows）+ `ask_question`；同批并发、同文件串行、原子写、截断提示 |
| Provider | 11 家国内预设 + OpenAI 兼容 + Anthropic / Google / Bedrock；手写目录、启动不联网；流式重试、出站超时、思考等级 |
| 会话 | JSONL 与 SQLite 双后端；entry 树、fork / clone / checkout、压缩与分支摘要、导入导出、`/share` |
| 多实例 | 版本号 CAS、`Diverged` 自动分叉 + 提示、`sessions import`、`/instances` |
| 门禁 | 内置 / WASM / MCP 统一 `Gate`；`--allow-risk` 默认 `medium` 行为不变；Scope 白名单；审计 |
| 组件 | WASM 宿主（fuel / epoch / 内存上限 / 实例池 / 能力白名单）、MCP stdio、编译缓存、`--watch-components` |
| 环 | 流式 + 工具调度 + 取消 + steering / follow-up + 压缩检查点 + `--max-turns` 软着陆 |
| 策略 | `--reflector rule`（R1–R4）、`--planner recursive`、计划 entry 持久化与重放、`/plan` |
| 界面 | TUI（Markdown / diff 渲染、审批面板、提问面板、树面板、会话选择器、设置面板、`Ctrl+G`、补全、主题、键位）、`text` / `json` / `rpc` |
| 资源 | skills、提示模板、主题、`keybindings.json`、`AGENTS.md` 上下文、记忆 |
| 上下文 | 段落按优先级排序 + 预算仲裁（技能召回、记忆预算、工具段落） |
| 工程 | 单二进制无运行时依赖、离线、依赖精确固定、体积与依赖预算、468 个测试全绿 |

## 0.2 迁移对照（执行时照着这张表，确保有处安放）

| 现有能力 | 现在在哪 | 新架构的落点 |
| --- | --- | --- |
| `read`/`write`/`edit`/`bash`/`grep`/`find`/`ls`/`powershell`/`ask_question` | `src/tools/*.rs` | `base`：`tool` 内置组件 |
| `AnyProvider` + 4 个协议实现 | `src/ai/*.rs` | `base`：`provider` 内置组件（4 个） |
| JSONL / SQLite 后端 | `src/session/{jsonl,sqlite}.rs` | `base`：`store` 内置组件（2 个） |
| 压缩摘要 | `src/compaction.rs` | `base`：`compactor` 内置组件 |
| `AgentLoop` + 事件 | `src/agent/*` | `kern`：`loop` + `bus` |
| 风险门 | `src/tools/gate.rs` | `kern`：`gate`（策略由 `risk` 配置与组件 `call-risk` 提供） |
| 装配 | `src/assembly.rs` | `kern`：`assembly` |
| 计划 / 反思 | `src/agent/{plan,reflect,planner}.rs` | `feat`：`planner` / `reflector` 内置组件；`kern` 只调用端口 |
| 预算（`--max-turns`） | `src/agent/run.rs` | `feat`：`budget` 内置组件 |
| 上下文拼接 | `src/prompt.rs` + `resources.rs` + `memory.rs` | `feat`：`context` 内置组件（3 个来源） |
| TUI | `src/tui/*` | `ui`：`channel` 内置组件 + `renderer` 内置组件 |
| 审批 / 提问 / 树 / 选择器 / 设置面板 | `src/tui/app.rs` | `ui`：`channel` 的交互状态 + `kern` 的 `gate` / `ask` 通道 |
| `Ctrl+G` 外部编辑器 | `src/tui/editor.rs` | `ui`：`channel` 内部能力（不跨界，是终端行为） |
| 键位与动作 | `src/keybindings.rs` + `app.rs` 的 `Action` | `kern`：动作 id 表；`ui`：绑定的消费者 |
| MCP 客户端 | `src/mcp.rs` | `host`：`proc` 装载器 + `tool` 适配 |
| WASM 宿主 | `src/wasm/*` | `host`：`wasm` 装载器 + 12 个适配器 |
| 技能 / 模板 / 主题 | `src/resources.rs` | `feat`：`context`（技能）与 `ui`（主题） |

---

## 1. 为什么每面一个 WIT interface

WIT 有一个物理约束：

```wit
world plugin {
  import host;
  export core;      // world 的每个 export 都必须完整实现
}
```

**interface 是导出的原子单位：要么全实现，要么不导出。** 所以不存在「一个
`extension` interface 装 30 个方法、组件只实现其中几个」的做法——那会强迫每个插件
实现全部 30 个。

正确形态：

- 仓库提供 **12 个 interface**，每个面一个，全部强类型。
- **插件自己写 world**，include 它实现的那几个：

```wit
// 某个插件的 world
world git-guard {
  import host;
  export hook;
  export renderer;
}
```

- **宿主用 `instance.get_export("wt:plugin/hook")` 探测**；没导出的面由该面的
  缺省实现补位。

于是：

| 统一的 | 分化的 |
| --- | --- |
| `host` 导入接口（组件调宿主：`call` / `emit` / `log`） | 每面的 WIT interface |
| `handle: u32`（每面一个，组件自编，宿主只回传） | 每面的 record / variant |
| 装载 · 探测 · 生命周期 · drain | — |
| Registry / Slot / 依赖图 / 版本 | — |
| Gate / 审计 / Scope | — |
| Bus（订阅 + 拦截） | — |

这与 pi 一致：`registerTool(spec, fn)` 与 `on(event, fn)` 也是不同签名，统一的是那个
API 对象与 runner，不是参数形状。

**因为没有兼容包袱**，interface 可以随时加方法、加字段；`api_version` 只是让宿主
能给出清晰的错误，不是兼容桥。

---

## 2. 机制

### 2.1 handle

组件在 `init` 里为它实现的每个面取一个 handle（组件自编，通常从 0 递增）：

```wit
interface init {
  init: func(config: string) -> result<list<registration>, string>;
}

record registration {
  kind: string,        // "hook" | "renderer" | "tool" | ...
  handle: u32,
  priority: u32,
  version: string,     // 该面接口版本，如 "1.0.0"
}
```

宿主校验 `kind` 在 kind 表里、`version` ≤ 宿主版本，然后把槽位指向组件实例。

### 2.2 调用

```rust
struct Slot {
    kind: &'static str,
    id: String,
    priority: u32,
    handle: u32,
    owner: Arc<dyn Extension>,
    state: SlotState,   // Ready / Failed(reason) / Obsolescent
}

trait Extension {
    fn invoke(&self, kind: &str, handle: u32, method: &str, payload: &str) -> Result<String>;
}
```

`invoke` 只在适配器里出现一次：WASM 适配器把 `(kind, method)` 映射到
`instance.get_export("wt:plugin/<kind>")` 的强类型方法并编解码；进程适配器映射到
`<kind>.<method>` 的 JSON-RPC 方法。

内核的调用点形如：

```rust
let verdict = slots.resolve(Kind::Hook)
    .map(|slot| hook_port.on_event(slot, &event))
```

`on_event` 是强类型 trait 方法，返回值是 `Verdict` 枚举——**内核代码里没有字符串
分派**。字符串只存在于适配器内部。

### 2.3 组件调宿主

```wit
interface host {
  /// 宿主能力（网络、文件、存储、审计），沿用现有 Scope 与审计。
  call: func(capability: string, method: string, payload: string) -> result<string, string>;
  /// 组件主动发事件（进总线，不拦截）。
  emit: func(topic: string, payload: string);
  log:   func(level: string, message: string);
}
```

`call` 保持 JSON：宿主能力的参数形状由各能力自己定义，且要过 Scope 与审计，
与「面契约」不是一回事。

---

## 3. 十二个面

每面的 WIT 只列关键形状；完整定义在 `wit/plugin/`。

### 3.1 `tool`

```wit
interface tool {
  tool-list:   func(handle: u32) -> list<tool-spec>;
  tool-call:   func(handle: u32, call: tool-call) -> tool-reply;
  tool-risk:   func(handle: u32, call: tool-call) -> risk-tier;
  tool-summary: func(handle: u32) -> string;
}
```

调用点：`loop` 执行工具前 → `Gate`（风险/Scope/审批）→ `tool-call`。
缺省：无（工具集合由配置决定）。载体：三者皆可。

### 3.2 `provider`

```wit
interface provider {
  provider-models: func(handle: u32, base-url: string) -> list<model-info>;
  provider-start:  func(handle: u32, request: provider-request) -> result<resource<stream>, string>;
  resource stream {
    next:  func(max: u32) -> list<chunk>;   // 批量拉取
    close: func();
  }
}
```

**拉取式 + 批量**：`next(max)` 一次返回多个 chunk，宿主循环到 `done`。逐 token
跨界太贵，批量把调用次数降到每几十 token 一次。

调用点：`loop.stream_with_retry`。缺省：`base` 的 4 个 provider 组件。载体：三者皆可。

### 3.3 `store`

```wit
interface store {
  store-create:   func(handle: u32, header: session-header) -> result<string, store-error>;
  store-load:     func(handle: u32, id: string) -> result<session-data, store-error>;
  store-append:   func(handle: u32, id: string, entry: string, expect-version: u64) -> result<u64, store-error>;
  store-set-leaf: func(handle: u32, id: string, leaf: option<string>, expect-version: u64) -> result<u64, store-error>;
  store-list:     func(handle: u32, cwd: string) -> result<list<session-summary>, store-error>;
  store-delete:   func(handle: u32, id: string) -> result<_, store-error>;
  store-instances: func(handle: u32) -> list<instance-row>;
}
```

`entry` 保持 string（JSONL 行原文），因为「逐字节可导出」是现有承诺。
载体：**builtin / proc 为主**；WASM 每次写一次跨界，只适合实验后端。

### 3.4 `context`

```wit
interface context {
  context-build: func(handle: u32, input: context-input) -> list<section>;
}
record section { id: string, content: string, priority: u8, tag: option<string> }
```

宿主按 `priority` 排序、预算裁剪、同 `tag` 覆盖（内置 `<skills>` 可被插件替换）。
调用点：每轮请求前。缺省：`feat` 的 `agents-md` / `skills` / `memory` 三个组件。

### 3.5 `compactor`

```wit
interface compactor {
  compactor-summarize: func(handle: u32, request: compact-request) -> result<string, string>;
  compactor-retain:    func(handle: u32, messages: list<string>, keep-recent: u64) -> list<string>;
}
```

调用点：80% 预算检查点、溢出重试。缺省：`base` 的 `summary` 组件。

### 3.6 `planner`

```wit
interface planner {
  planner-plan:   func(handle: u32, objective: objective) -> result<string, string>;
  planner-replan: func(handle: u32, previous: string, feedback: string) -> result<string, string>;
}
```

缺省：`feat` 的 `static`（空操作）与 `recursive`。调用点：会话首轮前。

### 3.7 `reflector`

```wit
interface reflector {
  reflector-after-turn: func(handle: u32, turn: turn-facts) -> verdict;
}
variant verdict { accept, retry(string), abandon(string) }
```

调用点：每轮出口（现有 R1–R4 位置）。缺省：`feat` 的 `rule`。

### 3.8 `budget`

```wit
interface budget {
  budget-check: func(handle: u32, state: budget-state) -> action;
}
variant action { continue, wind-down(string), stop(string) }
```

调用点：每轮开始前。缺省：`feat` 的 `default`（`--max-turns` + 上下文预算）。

### 3.9 `channel`

```wit
interface channel {
  channel-send:    func(handle: u32, event: ui-event) -> result<_, string>;
  channel-receive: func(handle: u32) -> option<ui-command>;
  channel-ready:   func(handle: u32) -> bool;
  channel-close:   func(handle: u32);
}
```

载体：**只 builtin / proc**。通道要驱动终端或标准流，WASM 做不到。
缺省：`ui` 的 `tui` / `text` / `json` / `rpc` 四个组件。

### 3.10 `renderer`

```wit
interface renderer {
  renderer-matches:  func(handle: u32, target: render-target) -> bool;
  renderer-priority: func(handle: u32) -> u32;
  renderer-render:   func(handle: u32, target: render-target, width: u16) -> view;
}
record span { text: string, style: option<style> }
record row  { spans: list<span>, indent: u8 }
record view { rows: list<row> }
```

渲染是**数据**：行、span、样式。宿主按 priority 找第一个 `matches`，没有就纯文本。
缺省：`ui` 的 `markdown` / `diff` / `text`。

### 3.11 `command`

```wit
interface command {
  command-list: func(handle: u32) -> list<command-spec>;
  command-run:  func(handle: u32, name: string, args: string) -> command-outcome;
}
```

命令暴露为动作 id `cmd.<name>`，可被 `keybindings.json` 绑定。内置命令是
`builtin.*` 动作，走同一张动作表。**动作 id 是字符串**——这是快捷键可插的唯一形态。

### 3.12 `hook`

```wit
interface hook {
  hook-priority: func(handle: u32) -> u32;
  hook-on-event: func(handle: u32, event: hook-event) -> hook-verdict;
}
variant hook-event {
  tool-call(string), tool-result(string), before-request(string),
  after-turn(string), before-compact(string),
}
variant hook-verdict { allow, modify(string), deny(string) }
```

payload 用 string（JSON）：事件类型会随时间增长，record 每加一种就要改契约，而
事件内容本来就不是强类型可表达的（它就是任意 JSON）。

宿主按 priority 串行：`modify` 传给下一个，`deny` 立即终止。**同步语义**：每个 hook
有超时（默认 200ms），超时按 `deny` 处理，不允许 hook 把环拖死。
调用点：`Gate` 之后（hook 不能绕过审批）。

---

## 4. 内置与外部同构

```rust
/// 每个面一个 trait，放在 kern/ports/。
pub trait ToolPort: Send + Sync {
    fn list(&self) -> Vec<ToolSpec>;
    fn call(&self, call: &ToolCall) -> Result<ToolReply>;
    fn risk(&self, call: &ToolCall) -> RiskTier;
    fn summary(&self) -> String;
}

/// 载体适配器实现同一个 trait。
pub struct WasmTool { slot: Slot, ... }
pub struct ProcTool { slot: Slot, ... }
pub struct BuiltinTool { ... }        // 内置
```

三个实现调用点相同，内核不认识来源。

| 载体 | 实现方式 |
| --- | --- |
| builtin | Rust 结构体直接实现 trait |
| wasm | `host` crate：`get_export("wt:plugin/tool")` + 生成的绑定 |
| proc | `host` crate：JSON-RPC，`tool.call` 等 |

**内置不是特例**：`read` 工具就是一个 `ToolPort` 实现，与 WASM 插件走同一调用点。

---

## 5. 四层与 crate

```
crates/kern/      端口（ports/*.rs）· slot · registry · bus · gate · assembly · loop
                  · actions（动作 id 表）· kinds（kind 表）
crates/host/      wasm/（wasmtime 装载 + 12 个适配）· proc/（JSON-RPC 装载 + 12 个适配）
crates/base/      tools/ · providers/ · stores/ · compactors/
crates/feat/      planners/ · reflectors/ · budgets/ · contexts/ · commands/ · renderers/ · hooks/
crates/ui/        channels/{tui,text,json,rpc}.rs · renderers/{markdown,diff,text}.rs
src/main.rs       bin
```

依赖方向：`kern` ← `host` / `base` / `feat` / `ui` ← `bin`。`host` 不依赖 `base`。

守卫（`tests/architecture.rs` 升级版）：

| 断言 | 手段 |
| --- | --- |
| kern 无业务类型 | 源码扫描：不出现 `ToolSpec` / `Message` / `SessionEntry` / `AnyProvider` |
| kern 无 IO | 不出现 `std::fs` / `std::process` / `wasmtime` / `rusqlite` |
| 契约一致 | `wit/plugin/*.wit` 的每个 interface 在 `kern/ports/` 有同名 trait，方法集合一致 |
| 装配唯一 | `bin` 只有一处 `Assembly` |
| UI 单向 | `base` / `feat` 不引用 `ui` |

---

## 6. 类型安全

WIT 强类型意味着**装载期就能拒绝签名不符的组件**：wasmtime 做组件类型匹配。
「不考虑兼容」之后，这一层完全保留，不需要 JSON Schema 补偿。

只补两件事：

1. **`api_version`**：组件声明的每个面版本必须 ≤ 宿主提供的版本，否则
   `ContractMismatch`（带面名与两个版本号）。
2. **装载探针**：`ready` 后对每个 handle 调一次无副作用的元信息方法
   （`tool-summary`、`renderer-priority`、`hook-priority`），确认能正常返回。
   一个「装得上但一调用就崩」的组件在这里就会暴露。

---

## 7. 生命周期

```
discover → validate(manifest · api_version · sha256) → load
        → init(config) → 校验 registration 列表 → 探针 → ready
        → [obsolescent → drain → unload]        # 热替换
```

- **drain**：槽位置 `Obsolescent`（不再被选中），等在飞调用返回（超时 5s），
  再 `shutdown` + drop。超时强拆并记审计。
- **热替换**：新版本先 `ready`；旧版本 drain 完成前两者并存（新调用走新版本）。
- **崩溃**：调用失败 → 槽位 `Failed` → 回落到同面缺省；缺省也无则返回结构化错误，
  不 panic。
- **多面组件**：任一面的槽位失败只标该面，其余面继续。

---

## 8. 依赖与版本

- `manifest.api_version`：每面版本（`wt:plugin/hook@1.0.0`），装载时比对。
- `manifest.depends_on = ["tool:git", "provider:openai"]`：装配时拓扑排序，循环即拒绝。
- 卸载被引用的组件：级联卸载或拒绝（配置决定）。
- `manifest.sha256`：只防撕裂与错配，**不是防篡改**（无签名锚点，文档如实写）。

---

## 9. 总线

| 层 | 用途 | 形态 |
| --- | --- | --- |
| 热路径 | token / thinking 增量 | 现有借用式 `AgentEvent<'a>` + listener，零分配，**不经过 hook** |
| 可拦截 | tool call/result、请求前、轮末、压缩前 | `hook` 面，串行、可改写、可拒绝 |
| 只观察 | 组件状态变化、审计 | `Registry::subscribe()` 广播 |

三层不合并：为了拦一次工具调用而给每个 token 加锁是不可接受的。

---

## 10. 装配

```toml
# components.toml
[core]
planner   = "builtin.static"
reflector = "builtin.rule"
budget    = "builtin.default"
compactor = "builtin.summary"
store     = "builtin.sqlite"
channel   = "builtin.tui"

[[component]]
id = "git-guard"
path = "./components/git-guard"   # 目录或 "builtin"
enabled = true
[component.config]
protected = [".env", "node_modules/"]
```

`Assembly::build` 是唯一构造点：读配置 → 校验 → 拓扑加载 → 按面填槽（缺省补位）→
注册动作 → 绑定键位。CLI 语义（`--tools` / `--components` / `--no-*`）保持不变，
映射到这份配置。

---

## 11. 加一个面要做什么

以 `metrics`（每轮上报用量）为例：

1. `wit/plugin/metrics.wit`：一个 interface，两个方法。
2. `crates/kern/ports/metrics.rs`：一个 trait。
3. `crates/host/{wasm,proc}`：各一个适配（机械翻译）。
4. `crates/kern/loop.rs`：一个调用点（约 5 行）。
5. `crates/feat/metrics/`：一个内置实现（可空）。
6. 契约快照测试自动覆盖（它遍历 interface 列表）。

**不改 Registry、不改 Slot、不改生命周期、不改总线、不改门禁。** 这是这套机制
存在的理由。

---

## 12. 分片计划

| 片 | 内容 | 出口条件（含功能回归门） | 估时 |
| --- | --- | --- | --- |
| **S0**（已完成） | `wit/plugin/` 12 个 interface + `host.wit` + `kern/ports/` 12 个 trait + 契约快照测试 | 每个 interface 有同名 trait，方法集合一致；不动现有代码 | 1 周 |
| **S1**（已完成：端口 + Slot/Registry/Bus/Gate/Assembly + turn 环，假实现跑通；`main.rs` 接线属 S2） | 建 `crates/kern`，搬端口与 `Slot/Registry/Bus/Gate/Assembly`；`main.rs` 只调 Assembly | kern 依赖白名单通过；用假实现跑通空环；现有 468 测试仍全绿（旧代码未动） | 1.5 周 |
| **S2**（已完成） | `base` / `feat` / `ui` 三个 crate：内置实现改走端口 | 468 测试全绿；§0.1 每一项手工冒烟通过；行为零变化 | 3 周 |
| **S3**（已完成） | `host`：WASM 适配 12 面 + 装载/版本/依赖/drain + 示例（tool/hook/renderer/context/all-faces/provider） | 示例插件改工具卡片外观、拦住危险命令；热替换与装载失败回落测试 | 2.5 周 |
| **S4** | `host`：进程适配 + Python 示例 | 每个面至少一个进程实现跑通 | 2 周 |
| **S5** | 动作字符串化：`Action` enum → 动作 id 表；键位绑到动作 id；插件命令可绑 | 全部内置动作对照测试（旧 enum 与新表一一对应）；插件命令可绑键 | 1.5 周 |
| **S6** | 通道与渲染完全外部化；TUI 只是内置 channel + 内置 renderer | 换一个 WASM 渲染器，`ui` 代码零改动 | 1 周 |

合计约 12.5 周。

每片出口统一：`cargo clippy --all-targets -- -D warnings` + 全量测试 + 体积/依赖
预算不破（当前 24.9 MiB / 27 条）+ §0.1 冒烟清单。

---

## 13. 验收矩阵

| 面 | builtin | wasm | proc | 热替换 | 崩溃回落 | 功能回归 |
| --- | --- | --- | --- | --- | --- | --- |
| tool | 9 个内置 | 现有组件 | MCP | 有 | 有 | 工具表 §0.1 全项 |
| provider | 4 个 | 示例 | 示例 | 测 | 测 | 4 协议 + 11 预设 |
| store | 2 个 | 实验 | 示例 | 测 | 测 | 树/分支/压缩/导出 |
| context | 3 个 | 示例 | 示例 | 测 | 测 | AGENTS/skills/memory |
| compactor | 1 个 | 示例 | 示例 | 测 | 测 | 摘要 + 保留区间 |
| planner | 2 个 | 示例 | 示例 | 测 | 测 | static 默认行为不变 |
| reflector | 1 个 | 示例 | 示例 | 测 | 测 | R1–R4 |
| budget | 1 个 | 示例 | 示例 | 测 | 测 | `--max-turns` 软着陆 |
| channel | 4 个 | 不支持 | 示例 | 测 | 测 | TUI + 三种输出 |
| renderer | 3 个 | 示例 | 示例 | 测 | 测 | Markdown/diff |
| command | 全部内置 | 示例 | 示例 | 测 | 测 | 30+ 命令 |
| hook | 空 | 示例 | 示例 | 测 | 测 | 不改变默认行为 |

「热替换」「崩溃回落」「功能回归」每面都要有测试，不允许抽查。

---

## 14. 明确不做

| 不做 | 原因 |
| --- | --- |
| 运行期加载内核代码 | 内核是 TCB；Rust 无稳定 ABI |
| 组件间互调（消息层） | 要复用另一个组件的能力，让它导出对应面即可 |
| 跨语言 SDK | `--mode rpc` 已覆盖脚本化 |
| 进程级微内核 | WASM 已是隔离边界，进程只是语言载体 |
| 签名验证 | 无信任锚；校验和只防撕裂 |
| 任意代码渲染（`ctx.ui.custom()` 等价物） | 组件不能画终端；渲染面用结构化视图 |
| 兼容旧插件契约 | 不要求；契约可以随时演进 |

---

## 15. 与 pi 的对照

| pi | 本方案 | 为什么不同 |
| --- | --- | --- |
| `export default function(pi)` | `init(config) -> list<registration>` | 没有一等函数，用 handle |
| `pi.registerTool(spec, fn)` | 导出 `tool` interface | 回调变成面方法 |
| `pi.on("tool_call", fn)` | 导出 `hook` interface | 同上 |
| 返回 TUI 组件 | 返回 `view` 数据 | 组件不能画终端 |
| 直接注册快捷键 | 命令暴露 `cmd.*` 动作 id | 动作必须是字符串 |
| 同一进程、同语言 | WASM / 进程 | 隔离与语言无关是卖点 |

判断标准：**pi 能做的事，本方案能否表达**。除「任意代码渲染」外全部可以；
那一项在跨界下不成立，用结构化视图替代。
