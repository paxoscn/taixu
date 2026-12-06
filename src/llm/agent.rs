use std::sync::Arc;

use async_trait::async_trait;

use crate::chat::ChatAuthor;
use crate::game::Game;
use crate::ids::NpcId;
use crate::npc::{NpcAgent, NpcContext, NpcDecision, NpcError};

use super::error::LlmError;
use super::history::{LlmHistory, LlmRole, LlmTurn};
use super::runtime::{LlmRequest, LlmRuntime};

/// Adapts an [`LlmRuntime`] profile to the [`NpcAgent`] interface so existing
/// [`crate::npc::NpcRuntime`] turns can be answered by an LLM.
///
/// The agent uses the context's recent chat as explicit history and posts
/// nothing itself; [`crate::npc::NpcRuntime::converse`] still applies the
/// resulting [`NpcDecision`] atomically.
pub struct LlmAgent {
    game: Arc<Game>,
    runtime: Arc<LlmRuntime>,
    npc: NpcId,
}

impl LlmAgent {
    pub fn new(game: Arc<Game>, runtime: Arc<LlmRuntime>, npc: impl Into<NpcId>) -> Self {
        Self {
            game,
            runtime,
            npc: npc.into(),
        }
    }

    pub fn npc(&self) -> &NpcId {
        &self.npc
    }
}

#[async_trait]
impl NpcAgent for LlmAgent {
    async fn respond(&self, context: &NpcContext) -> Result<NpcDecision, NpcError> {
        let history = context
            .recent_messages
            .iter()
            .map(|message| {
                let role = match &message.author {
                    ChatAuthor::Npc { .. } => LlmRole::Assistant,
                    ChatAuthor::Account { .. } | ChatAuthor::System => LlmRole::User,
                };
                LlmTurn {
                    role,
                    content: message.body.clone(),
                }
            })
            .collect();

        let state = serde_json::json!({
            "channel": context.channel.to_string(),
            "speaker": context.speaker_name,
            "speaker_level": context.speaker_level,
            "nearby_players": &context.nearby_players,
            "now_ms": context.now_ms,
        });

        let request = LlmRequest {
            npc: self.npc.clone(),
            account: context.speaker.clone(),
            message: context.message.clone(),
            state: Some(state),
            history: LlmHistory::Explicit(history),
            extra_instructions: Some(
                "Return JSON shaped like {\"reply\": string|null, \"actions\": [NpcAction]}. \
                 Valid NpcAction shapes are {\"type\":\"say\",\"text\":string}, \
                 {\"type\":\"give_reward\",\"account\":string,\"reward\":Reward} and \
                 {\"type\":\"set_score\",\"leaderboard\":string,\"account\":string,\"score\":number}."
                    .into(),
            ),
        };

        let response = self.runtime.respond(self.game.as_ref(), request).await?;
        if let Some(json) = &response.json {
            if let Ok(decision) = serde_json::from_value::<NpcDecision>(json.clone()) {
                if decision.reply.is_some() || !decision.actions.is_empty() {
                    return Ok(decision);
                }
            }
        }
        if response.text.trim().is_empty() {
            return Err(NpcError::agent("LLM returned an empty response"));
        }
        Ok(NpcDecision::reply(response.text))
    }
}

impl From<LlmError> for NpcError {
    fn from(error: LlmError) -> Self {
        NpcError::Agent(error.to_string())
    }
}
