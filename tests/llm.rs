#![cfg(feature = "llm")]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::executor::block_on;
use serde_json::{json, Value};
use taixu::llm::{
    fn_tool, ChatRequest, ChatResponse, ConversationKey, LlmAgent, LlmConfig, LlmError, LlmRequest,
    LlmRuntime, LlmTransport, LlmTurn, NpcLlmProfile, ResponseFormat,
};
use taixu::npc::{NpcAgent, NpcError};
use taixu::prelude::*;

struct MockTransport {
    responses: Mutex<VecDeque<ChatResponse>>,
    requests: Mutex<Vec<ChatRequest>>,
}

impl MockTransport {
    fn new(responses: Vec<ChatResponse>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmTransport for MockTransport {
    async fn complete(&self, request: ChatRequest) -> Result<ChatResponse, LlmError> {
        self.requests.lock().unwrap().push(request);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| LlmError::transport("no scripted response"))
    }
}

fn response(content: Option<&str>, calls: &[(&str, &str, Value)]) -> ChatResponse {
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
        "model": "mock-model",
        "choices": [{
            "message": {
                "role": "assistant",
                "content": content,
                "tool_calls": tool_calls
            },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15 }
    }))
    .unwrap()
}

fn final_text(content: &str) -> ChatResponse {
    response(Some(content), &[])
}

fn setup() -> (Game, Account) {
    let game = Game::with_clock(Arc::new(ManualClock::new(1_000_000)));
    game.create_region("asia", "Asia", None, None).unwrap();
    let account = game.create_account("alice", "Alice", "asia").unwrap();
    game.register_npc(NpcDef::new("bot", "Bot", "A seasoned poker player.").in_region("asia"))
        .unwrap();
    (game, account)
}

fn runtime(transport: Arc<MockTransport>) -> LlmRuntime {
    LlmRuntime::with_transport(
        LlmConfig::new("https://example.invalid/v1", "mock-model"),
        transport,
    )
    .unwrap()
}

fn equity_tool() -> Arc<dyn taixu::llm::LlmTool> {
    fn_tool(
        "equity",
        "Estimate win probability",
        json!({"type": "object", "properties": {"hand": {"type": "array"}}}),
        |_arguments| Ok(json!({"equity": 0.62})),
    )
}

#[test]
fn tool_loop_executes_multiple_rounds_and_returns_json() {
    let transport = MockTransport::new(vec![
        response(
            Some("Let me check equity."),
            &[("call_1", "equity", json!({"hand": ["Ah", "Kh"]}))],
        ),
        response(
            None,
            &[("call_2", "pot_odds", json!({"pot": 120, "to_call": 40}))],
        ),
        final_text(r#"{"action":"call","amount":0}"#),
    ]);
    let (game, account) = setup();
    let llm = runtime(transport.clone());
    llm.register_tool(equity_tool()).unwrap();
    llm.register_tool(fn_tool(
        "pot_odds",
        "Compute pot odds",
        json!({"type": "object"}),
        |arguments| Ok(json!({"odds": 0.25, "input": arguments})),
    ))
    .unwrap();
    llm.register_profile(
        NpcLlmProfile::new("bot")
            .with_response_format(ResponseFormat::JsonObject)
            .with_tools(["equity", "pot_odds"]),
    )
    .unwrap();

    let response = block_on(
        llm.respond(
            &game,
            LlmRequest::new("bot", account.id.clone(), "Your turn")
                .with_state(json!({"pot": 120, "to_call": 40})),
        ),
    )
    .unwrap();

    assert_eq!(response.json, Some(json!({"action": "call", "amount": 0})));
    assert_eq!(response.tool_calls.len(), 2);
    assert_eq!(response.tool_rounds, 2);
    assert_eq!(response.tool_calls[0].round, 0);
    assert_eq!(response.tool_calls[1].round, 1);
    assert_eq!(
        response.usage.map(|usage| usage.total_tokens),
        Some(45),
        "usage is summed across rounds"
    );

    let requests = transport.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].tools.as_ref().unwrap().len(), 2);
    let second = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(second.contains("\\\"equity\\\":0.62"));
    assert!(second.contains("\"role\":\"tool\""));
}

#[test]
fn unknown_tool_call_is_fed_back_and_recoverable() {
    let transport = MockTransport::new(vec![
        response(None, &[("call_1", "ghost", json!({}))]),
        final_text(r#"{"action":"fold"}"#),
    ]);
    let (game, account) = setup();
    let llm = runtime(transport);
    llm.register_tool(equity_tool()).unwrap();
    llm.register_profile(
        NpcLlmProfile::new("bot")
            .with_response_format(ResponseFormat::JsonObject)
            .with_tool("equity"),
    )
    .unwrap();

    let response = block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "Your turn"),
    ))
    .unwrap();

    assert_eq!(response.json, Some(json!({"action": "fold"})));
    assert_eq!(response.tool_calls.len(), 1);
    assert!(response.tool_calls[0]
        .error
        .as_deref()
        .unwrap()
        .contains("unknown tool"));
}

#[test]
fn tool_round_limit_is_enforced() {
    let transport = MockTransport::new(vec![
        response(None, &[("call_1", "equity", json!({}))]),
        response(None, &[("call_2", "equity", json!({}))]),
    ]);
    let (game, account) = setup();
    let llm = runtime(transport);
    llm.register_tool(equity_tool()).unwrap();
    llm.register_profile(
        NpcLlmProfile::new("bot")
            .with_tool("equity")
            .with_max_tool_rounds(1),
    )
    .unwrap();

    let error = block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "Your turn"),
    ))
    .unwrap_err();
    assert!(matches!(error, LlmError::ToolRoundsExceeded(1)));
}

#[test]
fn tool_call_limit_is_enforced() {
    let transport = MockTransport::new(vec![response(
        None,
        &[
            ("call_1", "equity", json!({})),
            ("call_2", "equity", json!({})),
        ],
    )]);
    let (game, account) = setup();
    let llm = LlmRuntime::with_transport(
        LlmConfig::new("https://example.invalid/v1", "mock-model").with_max_tool_calls(1),
        transport,
    )
    .unwrap();
    llm.register_tool(equity_tool()).unwrap();
    llm.register_profile(NpcLlmProfile::new("bot").with_tool("equity"))
        .unwrap();

    let error = block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "Your turn"),
    ))
    .unwrap_err();
    assert!(matches!(error, LlmError::ToolCallsExceeded(1)));
}

#[test]
fn invalid_json_is_repaired_once() {
    let transport = MockTransport::new(vec![
        final_text("I would probably raise here."),
        final_text("```json\n{\"action\":\"raise\",\"amount\":120}\n```"),
    ]);
    let (game, account) = setup();
    let llm = runtime(transport.clone());
    llm.register_profile(
        NpcLlmProfile::new("bot").with_response_format(ResponseFormat::JsonObject),
    )
    .unwrap();

    let response = block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "Your turn"),
    ))
    .unwrap();

    assert_eq!(
        response.json,
        Some(json!({"action": "raise", "amount": 120}))
    );
    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    let repair = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(repair.contains("was not valid JSON"));
}

#[test]
fn managed_history_is_per_account_and_clearable() {
    let transport = MockTransport::new(vec![
        final_text("ALICE_TURN_1"),
        final_text("ALICE_TURN_2"),
        final_text("BOB_TURN_1"),
    ]);
    let (game, account) = setup();
    let bob = game.create_account("bob", "Bob", "asia").unwrap();
    let llm = runtime(transport.clone());
    llm.register_profile(NpcLlmProfile::new("bot")).unwrap();

    block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "ALICE_MSG_1"),
    ))
    .unwrap();
    block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "ALICE_MSG_2"),
    ))
    .unwrap();
    block_on(llm.respond(&game, LlmRequest::new("bot", bob.id.clone(), "BOB_MSG_1"))).unwrap();

    let requests = transport.requests();
    let alice_second = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(
        alice_second.contains("ALICE_TURN_1"),
        "prior assistant turn is in history"
    );
    assert!(
        alice_second.contains("ALICE_MSG_1"),
        "prior user turn is in history"
    );
    let bob_first = serde_json::to_string(&requests[2].messages).unwrap();
    assert!(
        !bob_first.contains("ALICE_TURN_1"),
        "history is isolated per account"
    );

    let key = ConversationKey::new("bot", account.id.clone());
    assert_eq!(llm.history(&key).len(), 4);
    assert!(llm.clear_history(&key));
    assert!(llm.history(&key).is_empty());
}

#[test]
fn explicit_history_is_not_persisted() {
    let transport = MockTransport::new(vec![
        final_text("EXPLICIT_TURN_1"),
        final_text("EXPLICIT_TURN_2"),
    ]);
    let (game, account) = setup();
    let llm = runtime(transport.clone());
    llm.register_profile(NpcLlmProfile::new("bot")).unwrap();

    for _ in 0..2 {
        block_on(
            llm.respond(
                &game,
                LlmRequest::new("bot", account.id.clone(), "next")
                    .with_history(vec![LlmTurn::user("older context")]),
            ),
        )
        .unwrap();
    }

    let key = ConversationKey::new("bot", account.id.clone());
    assert!(llm.history(&key).is_empty());
    let requests = transport.requests();
    let second = serde_json::to_string(&requests[1].messages).unwrap();
    assert!(!second.contains("EXPLICIT_TURN_1"));
}

#[test]
fn disabled_npc_and_closed_region_are_rejected() {
    let transport = MockTransport::new(vec![final_text("unused")]);
    let (game, account) = setup();
    let llm = runtime(transport);
    llm.register_profile(NpcLlmProfile::new("bot")).unwrap();

    game.set_npc_enabled(&"bot".into(), false).unwrap();
    let error =
        block_on(llm.respond(&game, LlmRequest::new("bot", account.id.clone(), "hi"))).unwrap_err();
    assert!(matches!(error, LlmError::Game(GameError::NpcDisabled(_))));

    game.set_npc_enabled(&"bot".into(), true).unwrap();
    game.set_region_status(&"asia".into(), RegionStatus::Closed)
        .unwrap();
    let error =
        block_on(llm.respond(&game, LlmRequest::new("bot", account.id.clone(), "hi"))).unwrap_err();
    assert!(matches!(error, LlmError::Game(GameError::RegionNotOpen(_))));
}

#[test]
fn profile_requires_registered_tools_and_create_npc_rolls_back() {
    let transport = MockTransport::new(vec![]);
    let (game, _account) = setup();
    let llm = runtime(transport);

    let error = llm
        .register_profile(NpcLlmProfile::new("bot").with_tool("missing"))
        .unwrap_err();
    assert!(matches!(error, LlmError::UnknownTool(_)));

    let error = llm
        .create_npc(
            &game,
            NpcDef::new("new-bot", "New", "persona").in_region("missing"),
            NpcLlmProfile::new("new-bot"),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        LlmError::Game(GameError::RegionNotFound(_))
    ));
    assert!(game.npc(&"new-bot".into()).is_err());
    assert!(llm.profile(&"new-bot".into()).is_none());
}

#[test]
fn message_and_state_size_limits_are_enforced() {
    let (game, account) = setup();
    let transport = MockTransport::new(vec![]);
    let llm = LlmRuntime::with_transport(
        {
            let mut config = LlmConfig::new("https://example.invalid/v1", "mock-model");
            config.max_message_chars = 5;
            config
        },
        transport,
    )
    .unwrap();
    llm.register_profile(NpcLlmProfile::new("bot")).unwrap();
    let error = block_on(llm.respond(
        &game,
        LlmRequest::new("bot", account.id.clone(), "x".repeat(10)),
    ))
    .unwrap_err();
    assert!(matches!(
        error,
        LlmError::TooLarge {
            field: "message",
            ..
        }
    ));
}

#[test]
fn llm_agent_maps_json_to_npc_decision() {
    let transport = MockTransport::new(vec![final_text(r#"{"reply":"I call.","actions":[]}"#)]);
    let game = Arc::new(Game::with_clock(Arc::new(ManualClock::new(1_000_000))));
    game.create_region("asia", "Asia", None, None).unwrap();
    let account = game.create_account("alice", "Alice", "asia").unwrap();
    game.register_npc(NpcDef::new("bot", "Bot", "A poker player.").in_region("asia"))
        .unwrap();
    let llm = Arc::new(
        LlmRuntime::with_transport(
            LlmConfig::new("https://example.invalid/v1", "mock-model"),
            transport,
        )
        .unwrap(),
    );
    llm.register_profile(
        NpcLlmProfile::new("bot").with_response_format(ResponseFormat::JsonObject),
    )
    .unwrap();

    let context = game
        .npc_context(&"bot".into(), &account.id, "hello")
        .unwrap();
    let agent = LlmAgent::new(game.clone(), llm, "bot");
    let decision = block_on(agent.respond(&context)).unwrap();
    assert_eq!(decision.reply.as_deref(), Some("I call."));
    assert!(decision.actions.is_empty());
}

#[test]
fn runtime_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<LlmRuntime>();
    assert_send_sync::<LlmConfig>();
    assert_send_sync::<NpcLlmProfile>();
}

#[test]
fn agent_errors_convert_to_npc_agent_errors() {
    let error = NpcError::from(LlmError::output("nope"));
    assert!(matches!(error, NpcError::Agent(_)));
}
