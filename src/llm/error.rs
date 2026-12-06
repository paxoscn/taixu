use std::time::Duration;

use thiserror::Error;

use crate::error::GameError;
use crate::ids::NpcId;
use crate::npc::NpcError;

use super::history::ConversationKey;

/// Errors returned by the LLM runtime.
///
/// This is deliberately separate from [`crate::npc::NpcError`]: the LLM
/// feature is optional, and extending `NpcError` would break exhaustive
/// matches for existing consumers.
#[derive(Debug, Error)]
pub enum LlmError {
    /// The configuration or a profile is invalid.
    #[error("invalid LLM configuration: {0}")]
    Config(String),
    /// No [`super::NpcLlmProfile`] is registered for the NPC.
    #[error("no LLM profile registered for npc {0}")]
    NoProfile(NpcId),
    /// Another turn for the same `(npc, account)` pair is already running.
    #[error("conversation {0:?} is already in flight")]
    ConversationBusy(ConversationKey),
    /// A profile references a tool that is not registered.
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    /// The model kept requesting tools past the configured round limit.
    #[error("tool round limit exceeded ({0})")]
    ToolRoundsExceeded(u32),
    /// The model requested more tool calls than the configured limit.
    #[error("tool call limit exceeded ({0})")]
    ToolCallsExceeded(usize),
    /// The transport failed before a response could be read.
    #[error("LLM transport error: {0}")]
    Transport(String),
    /// A request exceeded the configured timeout.
    #[error("LLM request timed out after {0:?}")]
    Timeout(Duration),
    /// The provider answered with a non-success HTTP status.
    #[error("LLM provider returned status {status}: {body}")]
    Provider { status: u16, body: String },
    /// The model output could not be parsed as required.
    #[error("invalid model output: {0}")]
    Output(String),
    /// An input or response exceeded a configured size limit.
    #[error("{field} exceeds the configured limit ({max} chars)")]
    TooLarge { field: &'static str, max: usize },
    /// An NPC-layer error (for example an access check).
    #[error(transparent)]
    Npc(#[from] NpcError),
    /// A game-layer error (for example a closed region).
    #[error(transparent)]
    Game(#[from] GameError),
}

impl LlmError {
    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }

    pub fn output(message: impl Into<String>) -> Self {
        Self::Output(message.into())
    }

    pub fn transport(message: impl Into<String>) -> Self {
        Self::Transport(message.into())
    }
}

/// Convenience alias for LLM operations.
pub type LlmResult<T> = std::result::Result<T, LlmError>;
