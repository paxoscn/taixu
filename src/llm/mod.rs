//! LLM-backed NPC runtime, enabled by the `llm` Cargo feature.
//!
//! This module is the batteries-included counterpart to
//! [`crate::npc::NpcRuntime`]:
//!
//! * [`LlmRuntime`] holds an OpenAI-compatible client, tool registry,
//!   per-NPC [`NpcLlmProfile`]s and in-memory conversation history.
//! * [`LlmRequest`] passes a player message plus caller-supplied game state.
//! * [`LlmResponse`] returns text, parsed JSON and a tool-call trace; it does
//!   not post chat or apply actions.
//! * [`LlmTool`] lets the model call host functions (equity calculators,
//!   probability scripts, database lookups) across multiple rounds.
//! * [`LlmAgent`] adapts a runtime profile to [`crate::npc::NpcAgent`].
//!
//! The runtime, its configuration and its history are intentionally outside
//! [`crate::GameState`]: API keys never enter snapshots and the core crate
//! keeps zero network dependencies unless this feature is enabled.
//!
//! ```no_run
//! use std::sync::Arc;
//! use serde_json::json;
//! use taixu::llm::{fn_tool, LlmConfig, LlmRequest, LlmRuntime, NpcLlmProfile, ResponseFormat};
//! use taixu::prelude::*;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let game = Game::new();
//! game.create_region("asia", "Asia", None, None)?;
//! let player = game.create_account("alice", "Alice", "asia")?;
//! game.register_npc(NpcDef::new("bot", "Bot", "A seasoned poker player.").in_region("asia"))?;
//!
//! let runtime = LlmRuntime::new(
//!     LlmConfig::new("https://api.deepseek.com/v1", "deepseek-chat")
//!         .with_api_key(std::env::var("DEEPSEEK_API_KEY")?),
//! )?;
//! runtime.register_tool(fn_tool(
//!     "equity",
//!     "Estimate win probability",
//!     json!({"type": "object"}),
//!     |_args| Ok(json!({"equity": 0.62})),
//! ))?;
//! runtime.register_profile(
//!     NpcLlmProfile::new("bot")
//!         .with_response_format(ResponseFormat::JsonObject)
//!         .with_tool("equity"),
//! )?;
//!
//! let response = runtime
//!     .respond(
//!         &game,
//!         LlmRequest::new("bot", player.id.clone(), "Your turn")
//!             .with_state(json!({"pot": 120, "to_call": 40})),
//!     )
//!     .await?;
//! println!("{:?}", response.json);
//! # Ok(())
//! # }
//! ```

mod agent;
mod config;
mod error;
mod history;
mod parse;
mod profile;
mod prompt;
mod runtime;
mod tool;
mod transport;
mod wire;

pub use agent::LlmAgent;
pub use config::LlmConfig;
pub use error::{LlmError, LlmResult};
pub use history::{ConversationKey, LlmHistory, LlmRole, LlmTurn};
pub use profile::{NpcLlmProfile, ResponseFormat};
pub use runtime::{LlmNpcRemoved, LlmRequest, LlmResponse, LlmRuntime};
pub use tool::{fn_tool, LlmTool, ToolCallRecord, ToolContext};
pub use transport::{LlmTransport, OpenAiTransport};
pub use wire::{
    ChatChoice, ChatRequest, ChatResponse, FunctionDef, LlmUsage, RequestMessage, RequestToolCall,
    ResponseFormatWire, ResponseMessage, ToolDef,
};

/// Re-exported so consumers can implement [`LlmTool`] or [`LlmTransport`]
/// without adding `async-trait` themselves.
pub use async_trait::async_trait;
