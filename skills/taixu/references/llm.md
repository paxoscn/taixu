# LLM NPC 运行时(`llm` feature)

`llm` feature 在 `npc` 的扩展点之上提供一个开箱即用的 OpenAI 兼容运行时：

- 配置 base URL、API key、模型名；
- 每个 NPC 独立的额外指令、响应格式、工具白名单、模型覆盖；
- 按 NPC 人设、与玩家的历史、调用方传入的当前游戏状态和工具列表生成回应；
- 回应前可以多轮调用宿主注册的工具；
- 通过 NPC ID 随时传入新的消息/状态并拿回响应。

运行时对象 `LlmRuntime` 与 `NpcRuntime` 一样**不在** `GameState` 中：API key、历史与工具不进入快照，必须在启动时重新注册。

## 启用

```toml
[dependencies]
taixu = { version = "0.2", features = ["llm"] }
```

核心功能不受影响；不开启 `llm` 时，crate 仍无网络依赖、无异步运行时依赖。

内置 HTTP 传输需要 Tokio 运行时（reqwest 的要求）。宿主使用其他运行时或代理时，实现 `LlmTransport` 并通过 `LlmRuntime::with_transport` 注入。

## 快速开始

```rust
use std::sync::Arc;
use serde_json::json;
use taixu::llm::{
    fn_tool, LlmConfig, LlmRequest, LlmRuntime, NpcLlmProfile, ResponseFormat,
};
use taixu::prelude::*;

fn demo() -> Result<(), Box<dyn std::error::Error>> {
    let game = Game::new();
    game.create_region("asia", "Asia", None, None)?;
    let player = game.create_account("alice", "Alice", "asia")?;

    // 1) 世界里的 NPC 定义(会进入快照)。
    game.register_npc(
        NpcDef::new("vega", "Vega", "A calm, aggressive heads-up poker player.")
            .in_region("asia"),
    )?;

    // 2) LLM 运行时(不会进入快照)。
    let llm = LlmRuntime::new(
        LlmConfig::new("https://api.deepseek.com/v1", "deepseek-chat")
            .with_api_key(std::env::var("DEEPSEEK_API_KEY")?),
    )?;

    // 3) 宿主工具:胜率脚本、赔率计算、对手统计等。
    llm.register_tool(fn_tool(
        "equity",
        "Estimate hero equity against a range",
        json!({"type": "object", "properties": {"hand": {"type": "array"}}}),
        |_args| Ok(json!({"equity": 0.62})),
    ))?;

    // 4) 每个 NPC 的 LLM 配置。
    llm.register_profile(
        NpcLlmProfile::new("vega")
            .with_response_format(ResponseFormat::JsonObject)
            .with_tool("equity"),
    )?;

    // 5) 任意时刻按 NPC ID 传入消息/状态。
    let response = futures::executor::block_on(llm.respond(
        &game,
        LlmRequest::new("vega", player.id.clone(), "Your turn").with_state(json!({
            "street": "flop",
            "pot": 120,
            "to_call": 40,
            "hero_hole_cards": ["Ah", "Kh"],
            "board": ["Qh", "Jh", "2c"]
        })),
    ))?;

    println!("{:?}", response.json); // {"action":"raise","amount":120}
    Ok(())
}
```

`register_npc` + `register_profile` 也可以合并为 `LlmRuntime::create_npc(&game, NpcDef, profile)`；profile 会先校验，非法时不会注册世界 NPC。

## `LlmConfig`

| 字段 | 默认 | 说明 |
| --- | ---: | --- |
| `base_url` | — | OpenAI 兼容 API 根，如 `https://api.openai.com/v1` 或 `http://localhost:11434/v1` |
| `api_key` | `None` | `None` 时不发送 `Authorization`（本地 Ollama 等） |
| `model` | — | 默认模型；profile 可覆盖 |
| `temperature` / `max_tokens` | `None` | 原样透传 |
| `timeout` | 30s | 单次 HTTP 请求超时 |
| `max_tool_rounds` | 4 | 工具执行轮数上限（最终回答不计入） |
| `max_tool_calls` | 16 | 单回合工具调用总数上限 |
| `max_history_messages` / `max_history_chars` | 40 / 32000 | 托管历史双上限 |
| `max_message_chars` | 8000 | 单次玩家消息上限 |
| `max_state_chars` | 32000 | 序列化后的游戏状态上限 |
| `max_tool_result_chars` | 16000 | 回填给模型的工具结果上限 |
| `max_response_bytes` | 1 MiB | 单次 HTTP 响应体上限 |
| `max_conversations` | 1024 | 内存中会话数上限（LRU 淘汰） |
| `extra_headers` | 空 | 自定义头（Azure `api-key`、OpenRouter 等） |

约束：

- `base_url` 必须以 `http://` 或 `https://` 开头，不能内嵌用户名/密码，不能带 fragment。
- `LlmConfig` 的 `Debug` 会把 `api_key` 显示为 `<redacted>`，`extra_headers` 只显示名字。
- 配置不实现 `Serialize`，不会进入任何快照。
- `default-features = false` 的 reqwest 不读取系统代理、不支持自签证书；企业网络请自定义 `LlmTransport`。

## `NpcLlmProfile`

```rust
NpcLlmProfile::new("vega")
    .with_model("deepseek-reasoner")          // 覆盖全局模型
    .with_instructions("Prefer small bets.")  // 追加在人设之后
    .with_response_format(ResponseFormat::JsonObject)
    .with_tools(["equity", "pot_odds"])       // 工具白名单
    .with_max_tool_rounds(2)                  // 不超过全局值
    .with_history_window(12)                  // 不超过全局值
```

`ResponseFormat`：

- `Text`：纯文本；如果文本里能提取出 JSON，`LlmResponse::json` 仍会填充。
- `JsonObject`：请求 `{"type":"json_object"}`，prompt 同时要求只输出 JSON。
- `JsonSchema { name, schema, strict }`：请求结构化输出；支持度取决于 provider。

profile 引用的工具必须已经注册，否则 `register_profile` 返回 `LlmError::UnknownTool`。

## 工具

```rust
use async_trait::async_trait;
use serde_json::Value;
use taixu::llm::{LlmError, LlmTool, ToolContext};

struct OpponentStats;

#[async_trait]
impl LlmTool for OpponentStats {
    fn name(&self) -> &str { "opponent_stats" }
    fn description(&self) -> &str { "Look up historical opponent tendencies" }
    fn parameters(&self) -> &Value {
        // JSON Schema
        static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
        SCHEMA.get_or_init(|| serde_json::json!({"type": "object"}))
    }

    async fn call(
        &self,
        context: &ToolContext<'_>,
        arguments: Value,
    ) -> Result<Value, LlmError> {
        // context.game / context.npc / context.account / context.call_id
        Ok(serde_json::json!({"vpip": 0.32, "pfr": 0.24}))
    }
}
```

- 简单同步函数用 `fn_tool(name, description, schema, |args| ...)` 包装；它在调用方执行器上内联运行，长计算请自行 `spawn_blocking` 或实现为异步工具。
- 工具按模型给出的顺序**串行**执行。
- 未知工具、参数 JSON 非法、工具返回错误都会以 `{"error": ...}` 回填给模型，让它自行纠正。
- 工具结果超过 `max_tool_result_chars` 会被截断后回填。
- **工具副作用无法回滚**：后续轮次或请求失败时，已经执行过的工具不会撤销。尽量使用只读/幂等工具；不要在已执行工具后盲目重试整回合。
- 工具错误会发送给模型，因此不要在错误字符串里放密钥或隐藏信息。

轮次语义：最多 `max_tool_rounds` 轮工具执行，之后必须给出最终回答。超过轮数返回 `ToolRoundsExceeded`；超过 `max_tool_calls` 返回 `ToolCallsExceeded`。

## 请求、权限与状态

`respond` 的执行顺序：

1. 读取 profile；不存在返回 `NoProfile`。
2. 校验消息、状态大小。
3. 调用 `Game::npc_context`：校验账号、NPC 启用、消息长度与频道/房间/区域访问权限。消息长度同时受 `LlmConfig.max_message_chars` 与 `GameConfig.max_chat_message_len`（默认 2000）约束，取两者较小值。
4. 镜像 `apply_npc_turn` 的规则：账号所在区域为 `Closed` 时拒绝（`RegionNotOpen`）。
5. 预留 `(npc, account)` 会话；同一会话并发请求返回 `ConversationBusy`。
6. 组装 prompt → 多轮工具调用 → 解析最终输出。
7. 成功后才写入托管历史；失败不留半成品历史。

`state` 是调用方显式传入的任意 JSON。**不要**把对手底牌等隐藏信息放进去；taixu 不会自动序列化 `GameState` 或 `NpcDef.metadata`。

## 历史

- `LlmHistory::Managed`（默认）：按 `(npc, account)` 隔离保存在内存，每轮成功后追加用户消息和最终回答；工具轨迹不保存。
- `LlmHistory::Explicit(turns)`：只用于本次请求，不读也不写存储。适合宿主自己管理历史，例如把 `NpcContext::recent_messages` 映射进来。
- 历史按条数和字符数双上限淘汰最旧内容，并避免以 assistant 开头。
- `history(&key)`、`clear_history(&key)`、`clear_all_history()` 可查询/清理。
- 历史不与快照一起持久化；重启后为空。

## 响应

```rust
pub struct LlmResponse {
    pub text: String,                 // 最终文本
    pub json: Option<Value>,          // JSON 模式下的解析结果
    pub tool_calls: Vec<ToolCallRecord>,
    pub usage: Option<LlmUsage>,      // 多轮累加
    pub model: String,
    pub finish_reason: Option<String>,
    pub tool_rounds: u32,
}
```

`respond` **不会**自动写聊天或执行 `NpcAction`。需要时由宿主调用 `game.send_npc_message(...)`，或使用下面的 `LlmAgent`。

## 与 `NpcRuntime` 集成

```rust
use std::sync::Arc;
use taixu::llm::{LlmAgent, LlmRuntime, NpcLlmProfile};
use taixu::prelude::*;

fn wire(game: Arc<Game>, llm: Arc<LlmRuntime>) -> taixu::Result<()> {
    let mut npcs = NpcRuntime::new();
    npcs.register("vega", Arc::new(LlmAgent::new(game, llm, "vega")));
    Ok(())
}
```

`LlmAgent` 实现 `NpcAgent`：把 `NpcContext.recent_messages` 作为显式历史，把上下文摘要作为 state，最终 JSON 能解析成 `NpcDecision` 就直接使用，否则把文本作为 `reply`。随后仍由 `NpcRuntime::converse` 原子提交聊天与动作。

## Provider 兼容性

| Provider | `base_url` 示例 | 备注 |
| --- | --- | --- |
| OpenAI | `https://api.openai.com/v1` | 支持 tools 与 `json_schema` |
| DeepSeek | `https://api.deepseek.com/v1` | OpenAI 兼容 |
| Qwen / 通义 | DashScope OpenAI 兼容地址 | 以官方文档为准 |
| Moonshot / Kimi | `https://api.moonshot.cn/v1` | OpenAI 兼容 |
| vLLM | `http://host:8000/v1` | 需模型支持 tool calling |
| Ollama | `http://localhost:11434/v1` | `api_key` 可省略 |
| Azure OpenAI | 部署的 `/chat/completions` 地址 | 用 `extra_headers` 传 `api-key`，不要设置 `api_key` |

不同 provider 对 `response_format`、并行工具调用、`content` 数组的支持不一致。taixu 不做自动降级或自动重试：provider 返回 4xx/5xx 时原样返回 `Provider { status, body }`，由宿主决定是否改用 `Text` 模式或重试。

## 错误

`LlmError` 与 `GameError` 分离，避免扩展 `NpcError` 的公开变体：

- `Config`、`NoProfile`、`UnknownTool`、`ConversationBusy`
- `ToolRoundsExceeded`、`ToolCallsExceeded`
- `Transport`、`Timeout`、`Provider { status, body }`
- `Output`、`TooLarge { field, max }`
- `Npc(#[from] NpcError)`、`Game(#[from] GameError)`

`LlmError` 到 `NpcError` 的转换把错误折叠为 `NpcError::Agent`，供 `LlmAgent` 使用。

## 安全清单

- [ ] 只把 AI 应该知道的信息放进 `state`；隐藏信息永远不要进入 prompt。
- [ ] 玩家消息、历史、state、工具结果都视为不可信数据；分隔符只是尽力而为，不是安全边界。
- [ ] 不要记录 `LlmConfig` 的 Debug 之外的内容；API key 只在配置里。
- [ ] 为 `respond` 设置总超时（单请求超时 × 轮数）。
- [ ] 限制工具额度、奖励额度与动作数量；运行时没有经济上限。
- [ ] 自定义 transport/工具时不要输出密钥；provider 错误体会剥离 `api_key`，但工具错误不会。
- [ ] 使用内置 transport 时确保进程内有 Tokio 运行时。

## 并发与超时

- 同一 `(npc, account)` 同时只允许一个 Managed 回合；显式历史模式不占用会话。
- `OpenAiTransport` 的超时是单次 HTTP 请求级别；整个回合最长约为 `(max_tool_rounds + 1) * timeout`。宿主应在外层再加总超时。
- 工具自身负责超时；长时间计算应移出异步执行器。
