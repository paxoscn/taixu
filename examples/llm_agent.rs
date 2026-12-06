//! Offline LLM NPC demo: a poker-style bot that calls an equity tool before
//! deciding. The transport is scripted so the example runs without a network.
//!
//! To talk to a real OpenAI-compatible provider, replace the scripted
//! transport with `LlmRuntime::new(...)`:
//!
//! ```ignore
//! let llm = LlmRuntime::new(
//!     LlmConfig::new("https://api.deepseek.com/v1", "deepseek-chat")
//!         .with_api_key(std::env::var("DEEPSEEK_API_KEY")?),
//! )?;
//! ```

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::{json, Value};
use taixu::llm::{
    fn_tool, ChatRequest, ChatResponse, LlmConfig, LlmError, LlmRequest, LlmRuntime, LlmTransport,
    NpcLlmProfile, ResponseFormat,
};
use taixu::prelude::*;

struct ScriptedTransport {
    responses: Mutex<VecDeque<ChatResponse>>,
}

impl ScriptedTransport {
    fn new(responses: Vec<ChatResponse>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
        })
    }
}

#[async_trait]
impl LlmTransport for ScriptedTransport {
    async fn complete(&self, _request: ChatRequest) -> Result<ChatResponse, LlmError> {
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| LlmError::transport("the demo ran out of scripted responses"))
    }
}

fn assistant_message(content: Option<&str>, calls: &[(&str, &str, Value)]) -> ChatResponse {
    let tool_calls: Vec<Value> = calls
        .iter()
        .map(|(id, name, arguments)| {
            json!({
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": arguments.to_string() }
            })
        })
        .collect();
    serde_json::from_value(json!({
        "model": "scripted-poker-bot",
        "choices": [{
            "message": { "role": "assistant", "content": content, "tool_calls": tool_calls },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 42, "completion_tokens": 12, "total_tokens": 54 }
    }))
    .unwrap()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let game = Game::new();
    game.create_region("asia", "Asia", None, None)?;
    let alice = game.create_account("alice", "Alice", "asia")?;
    game.register_npc(
        NpcDef::new(
            "vega",
            "Vega",
            "A calm, aggressive heads-up poker player. Reasons in ranges, \
             respects pot odds, and mixes in bluffs.",
        )
        .in_region("asia"),
    )?;

    // Round 1: the model asks for equity. Round 2: it returns a decision.
    let transport = ScriptedTransport::new(vec![
        assistant_message(
            Some("Let me check my equity first."),
            &[(
                "call_1",
                "equity",
                json!({"hand": ["Ah", "Kh"], "board": ["Qh", "Jh", "2c"], "villain_range": "top-30%"}),
            )],
        ),
        assistant_message(
            Some(r#"{"action":"raise","amount":120,"talk":"Let's find out."}"#),
            &[],
        ),
    ]);

    let llm = LlmRuntime::with_transport(
        LlmConfig::new("https://example.invalid/v1", "scripted-poker-bot"),
        transport,
    )?;

    // The host's probability script. In a real game this could call a
    // combinatorial evaluator, a Monte Carlo simulator, or an external service.
    llm.register_tool(fn_tool(
        "equity",
        "Estimate hero equity against a villain range",
        json!({
            "type": "object",
            "properties": {
                "hand": {"type": "array", "items": {"type": "string"}},
                "board": {"type": "array", "items": {"type": "string"}},
                "villain_range": {"type": "string"}
            },
            "required": ["hand", "board"]
        }),
        |arguments| {
            let hand = arguments
                .get("hand")
                .and_then(Value::as_array)
                .map(|cards| cards.len())
                .unwrap_or(0);
            Ok(json!({
                "equity": 0.62,
                "note": "scripted demo value",
                "cards_seen": hand
            }))
        },
    ))?;

    llm.register_profile(
        NpcLlmProfile::new("vega")
            .with_response_format(ResponseFormat::JsonObject)
            .with_tool("equity"),
    )?;

    let response = block_on(llm.respond(
        &game,
        LlmRequest::new("vega", alice.id.clone(), "Your turn").with_state(json!({
            "street": "flop",
            "pot": 120,
            "to_call": 40,
            "hero_stack": 900,
            "villain_stack": 880,
            "hero_position": "in_position",
            "hero_hole_cards": ["Ah", "Kh"],
            "board": ["Qh", "Jh", "2c"],
            "action_history": [
                {"player": "alice", "action": "bet", "amount": 40}
            ]
        })),
    ))?;

    println!("model: {}", response.model);
    println!("decision: {}", response.json.as_ref().unwrap());
    println!("tool calls: {}", response.tool_calls.len());
    for call in &response.tool_calls {
        println!(
            "  - {} round={} result={:?}",
            call.name, call.round, call.result
        );
    }
    println!("usage: {:?}", response.usage);
    Ok(())
}
