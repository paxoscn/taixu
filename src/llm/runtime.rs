use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use parking_lot::RwLock;
use serde_json::Value;

use crate::error::GameError;
use crate::game::Game;
use crate::ids::{AccountId, NpcId};
use crate::npc::NpcDef;
use crate::region::RegionStatus;

use super::config::LlmConfig;
use super::error::LlmError;
use super::history::{trim_explicit, ConversationKey, HistoryStore, LlmHistory, LlmTurn};
use super::parse::extract_json;
use super::profile::{NpcLlmProfile, ResponseFormat};
use super::prompt::{self, PromptInput};
use super::tool::{self, LlmTool, ToolCallRecord, ToolContext};
use super::transport::{LlmTransport, OpenAiTransport};
use super::wire::{
    extract_text, parse_arguments, ChatRequest, JsonSchemaSpec, LlmUsage, RequestFunctionCall,
    RequestMessage, RequestToolCall, ResponseFormatWire, ResponseFunctionCall, ToolDef,
};

/// One request to an NPC.
pub struct LlmRequest {
    pub npc: NpcId,
    /// The player the NPC is responding to. Used for access checks and for
    /// isolating managed conversation history.
    pub account: AccountId,
    pub message: String,
    /// Game state visible to this NPC. Never serialize hidden state here.
    pub state: Option<Value>,
    pub history: LlmHistory,
    /// Extra instructions for this turn only; not stored.
    pub extra_instructions: Option<String>,
}

impl LlmRequest {
    pub fn new(
        npc: impl Into<NpcId>,
        account: impl Into<AccountId>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            npc: npc.into(),
            account: account.into(),
            message: message.into(),
            state: None,
            history: LlmHistory::Managed,
            extra_instructions: None,
        }
    }

    pub fn with_state(mut self, state: Value) -> Self {
        self.state = Some(state);
        self
    }

    pub fn with_history(mut self, history: Vec<LlmTurn>) -> Self {
        self.history = LlmHistory::Explicit(history);
        self
    }

    pub fn with_extra_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.extra_instructions = Some(instructions.into());
        self
    }
}

/// The model's answer for one turn.
#[derive(Clone, Debug)]
pub struct LlmResponse {
    pub text: String,
    /// Parsed structured output, when the profile asks for JSON and parsing
    /// succeeds (or, in text mode, when the text happens to contain JSON).
    pub json: Option<Value>,
    pub tool_calls: Vec<ToolCallRecord>,
    pub usage: Option<LlmUsage>,
    pub model: String,
    pub finish_reason: Option<String>,
    pub tool_rounds: u32,
}

/// What [`LlmRuntime::remove_npc`] removed.
#[derive(Clone, Debug, Default)]
pub struct LlmNpcRemoved {
    pub npc: Option<NpcDef>,
    pub profile: Option<NpcLlmProfile>,
}

/// LLM decision engine for NPCs.
///
/// The runtime owns the provider client, tool registry, per-NPC profiles and
/// in-memory conversation history. Like [`crate::npc::NpcRuntime`], it is not
/// part of [`crate::GameState`] and is re-created at boot.
pub struct LlmRuntime {
    config: LlmConfig,
    transport: Arc<dyn LlmTransport>,
    tools: RwLock<BTreeMap<String, Arc<dyn LlmTool>>>,
    profiles: RwLock<BTreeMap<NpcId, NpcLlmProfile>>,
    history: HistoryStore,
}

impl fmt::Debug for LlmRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlmRuntime")
            .field("config", &self.config)
            .field("tools", &self.tools.read().keys().collect::<Vec<_>>())
            .field("profiles", &self.profiles.read().keys().collect::<Vec<_>>())
            .field("conversations", &self.history.len())
            .finish()
    }
}

impl LlmRuntime {
    /// Build a runtime with the built-in OpenAI-compatible HTTP transport.
    pub fn new(config: LlmConfig) -> Result<Self, LlmError> {
        let transport = Arc::new(OpenAiTransport::new(&config)?);
        Self::with_transport(config, transport)
    }

    /// Build a runtime with a custom transport (tests, proxies, other
    /// providers, or a non-Tokio runtime).
    pub fn with_transport(
        config: LlmConfig,
        transport: Arc<dyn LlmTransport>,
    ) -> Result<Self, LlmError> {
        config.validate()?;
        let max_conversations = config.max_conversations;
        Ok(Self {
            config,
            transport,
            tools: RwLock::new(BTreeMap::new()),
            profiles: RwLock::new(BTreeMap::new()),
            history: HistoryStore::new(max_conversations),
        })
    }

    pub fn register_tool(
        &self,
        tool: Arc<dyn LlmTool>,
    ) -> Result<Option<Arc<dyn LlmTool>>, LlmError> {
        tool::validate_definition(tool.name(), tool.description(), tool.parameters())?;
        let name = tool.name().to_owned();
        Ok(self.tools.write().insert(name, tool))
    }

    pub fn remove_tool(&self, name: &str) -> Option<Arc<dyn LlmTool>> {
        self.tools.write().remove(name)
    }

    pub fn register_profile(
        &self,
        profile: NpcLlmProfile,
    ) -> Result<Option<NpcLlmProfile>, LlmError> {
        self.validate_profile(&profile)?;
        Ok(self.profiles.write().insert(profile.npc.clone(), profile))
    }

    pub fn remove_profile(&self, npc: &NpcId) -> Option<NpcLlmProfile> {
        self.history.clear_npc(npc);
        self.profiles.write().remove(npc)
    }

    pub fn profile(&self, npc: &NpcId) -> Option<NpcLlmProfile> {
        self.profiles.read().get(npc).cloned()
    }

    /// Register both the world NPC and its LLM profile.
    ///
    /// The profile is validated before the NPC is registered, so an invalid
    /// profile leaves the world untouched.
    pub fn create_npc(
        &self,
        game: &Game,
        npc: NpcDef,
        profile: NpcLlmProfile,
    ) -> Result<(), LlmError> {
        if profile.npc != npc.id {
            return Err(LlmError::config(
                "profile npc id does not match the NpcDef id",
            ));
        }
        self.validate_profile(&profile)?;
        if self.profiles.read().contains_key(&npc.id) {
            return Err(LlmError::config(format!(
                "LLM profile already registered for npc {}",
                npc.id
            )));
        }
        game.register_npc(npc)?;
        self.profiles.write().insert(profile.npc.clone(), profile);
        Ok(())
    }

    /// Remove the world NPC and its LLM profile.
    pub fn remove_npc(&self, game: &Game, npc: &NpcId) -> LlmNpcRemoved {
        self.history.clear_npc(npc);
        LlmNpcRemoved {
            npc: game.remove_npc(npc),
            profile: self.profiles.write().remove(npc),
        }
    }

    pub fn history(&self, key: &ConversationKey) -> Vec<LlmTurn> {
        self.history.get(key, usize::MAX)
    }

    pub fn clear_history(&self, key: &ConversationKey) -> bool {
        self.history.clear(key)
    }

    pub fn clear_all_history(&self) {
        self.history.clear_all();
    }

    /// Ask the NPC for a response. The turn is returned to the caller; chat
    /// messages and `NpcAction`s are not applied automatically.
    pub async fn respond(&self, game: &Game, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let profile = self.require_profile(&request.npc)?;
        if request.message.chars().count() > self.config.max_message_chars {
            return Err(LlmError::TooLarge {
                field: "message",
                max: self.config.max_message_chars,
            });
        }
        if let Some(state) = &request.state {
            let length = serde_json::to_string(state)
                .map_err(|error| LlmError::config(format!("state is not serializable: {error}")))?
                .chars()
                .count();
            if length > self.config.max_state_chars {
                return Err(LlmError::TooLarge {
                    field: "game state",
                    max: self.config.max_state_chars,
                });
            }
        }

        let context = game.npc_context(&request.npc, &request.account, &request.message)?;
        let account = game.account(&request.account)?;
        let region = game.region(&account.region)?;
        if region.status == RegionStatus::Closed {
            return Err(GameError::RegionNotOpen(account.region).into());
        }

        let key = ConversationKey::new(request.npc.clone(), request.account.clone());
        let managed = matches!(&request.history, LlmHistory::Managed);
        let _reservation = if managed {
            Some(self.history.reserve(key.clone())?)
        } else {
            None
        };

        let window = profile
            .history_window
            .unwrap_or(self.config.max_history_messages)
            .min(self.config.max_history_messages);
        let history = match &request.history {
            LlmHistory::Managed => self.history.get(&key, window),
            LlmHistory::Explicit(turns) => {
                trim_explicit(turns.clone(), window, self.config.max_history_chars)
            }
        };

        let resolved = self.resolve_tools(&profile)?;
        let mut messages = prompt::build(
            &PromptInput {
                npc: &context.npc,
                profile: &profile,
                history: &history,
                message: &context.message,
                state: request.state.as_ref(),
                extra_instructions: request.extra_instructions.as_deref(),
            },
            self.config.max_state_chars,
        )?;

        let mut outcome = self
            .run_tool_loop(
                game,
                &request,
                &profile,
                &resolved.map,
                &resolved.definitions,
                &mut messages,
            )
            .await?;
        let json = self
            .finalize_json(&profile, &mut messages, &mut outcome)
            .await?;

        if managed {
            self.history.commit(
                &key,
                vec![
                    LlmTurn::user(context.message.clone()),
                    LlmTurn::assistant(outcome.text.clone()),
                ],
                self.config.max_history_messages,
                self.config.max_history_chars,
            );
        }

        Ok(LlmResponse {
            text: outcome.text,
            json,
            tool_calls: outcome.tool_calls,
            usage: outcome.usage,
            model: outcome.model,
            finish_reason: outcome.finish_reason,
            tool_rounds: outcome.tool_rounds,
        })
    }

    fn require_profile(&self, npc: &NpcId) -> Result<NpcLlmProfile, LlmError> {
        self.profiles
            .read()
            .get(npc)
            .cloned()
            .ok_or_else(|| LlmError::NoProfile(npc.clone()))
    }

    fn validate_profile(&self, profile: &NpcLlmProfile) -> Result<(), LlmError> {
        profile.validate()?;
        let registered = self.tools.read();
        for name in &profile.tools {
            if !registered.contains_key(name) {
                return Err(LlmError::UnknownTool(name.clone()));
            }
        }
        Ok(())
    }

    fn resolve_tools(&self, profile: &NpcLlmProfile) -> Result<ResolvedTools, LlmError> {
        let registered = self.tools.read();
        let mut resolved = ResolvedTools::default();
        for name in &profile.tools {
            let tool = registered
                .get(name)
                .cloned()
                .ok_or_else(|| LlmError::UnknownTool(name.clone()))?;
            resolved.definitions.push(tool::definition(tool.as_ref()));
            resolved.map.insert(name.clone(), tool);
        }
        Ok(resolved)
    }

    async fn run_tool_loop(
        &self,
        game: &Game,
        request: &LlmRequest,
        profile: &NpcLlmProfile,
        tool_map: &BTreeMap<String, Arc<dyn LlmTool>>,
        tool_defs: &[ToolDef],
        messages: &mut Vec<RequestMessage>,
    ) -> Result<LoopOutcome, LlmError> {
        let max_rounds = profile
            .max_tool_rounds
            .unwrap_or(self.config.max_tool_rounds)
            .min(self.config.max_tool_rounds);
        let default_model = profile
            .model
            .clone()
            .unwrap_or_else(|| self.config.model.clone());
        let tools = if tool_defs.is_empty() {
            None
        } else {
            Some(tool_defs.to_vec())
        };
        let response_format = wire_response_format(&profile.response_format);
        let mut tool_calls = Vec::new();
        let mut usage = None;
        let mut rounds = 0u32;
        let mut calls = 0usize;

        loop {
            let chat = ChatRequest {
                model: default_model.clone(),
                messages: messages.clone(),
                tools: tools.clone(),
                tool_choice: tools.as_ref().map(|_| "auto".to_owned()),
                temperature: self.config.temperature,
                max_tokens: self.config.max_tokens,
                response_format: response_format.clone(),
            };
            let response = self.transport.complete(chat).await?;
            usage = merge_usage(usage, response.usage());
            let model = response
                .model
                .clone()
                .unwrap_or_else(|| default_model.clone());
            let choice = response
                .choices
                .into_iter()
                .next()
                .ok_or_else(|| LlmError::output("provider returned no choices"))?;
            let finish_reason = choice.finish_reason;
            let message = choice.message.unwrap_or_default();
            let text = extract_text(message.content.as_ref());
            let tool_calls_response = message.tool_calls.unwrap_or_default();

            if tool_calls_response.is_empty() {
                return Ok(LoopOutcome {
                    text,
                    tool_calls,
                    usage,
                    model,
                    finish_reason,
                    tool_rounds: rounds,
                });
            }
            if rounds >= max_rounds {
                return Err(LlmError::ToolRoundsExceeded(max_rounds));
            }

            let mut assistant_calls = Vec::new();
            let mut pending = Vec::new();
            for (index, call) in tool_calls_response.into_iter().enumerate() {
                let id = call
                    .id
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| format!("call_{rounds}_{index}"));
                let function = call.function.unwrap_or(ResponseFunctionCall {
                    name: String::new(),
                    arguments: Value::Null,
                });
                let (arguments, parse_error) = match parse_arguments(&function.arguments) {
                    Ok(arguments) => (arguments, None),
                    Err(error) => (Value::Object(Default::default()), Some(error)),
                };
                let encoded = serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".to_owned());
                assistant_calls.push(RequestToolCall {
                    id: id.clone(),
                    kind: "function".into(),
                    function: RequestFunctionCall {
                        name: function.name.clone(),
                        arguments: encoded,
                    },
                });
                pending.push((id, function.name, arguments, parse_error));
            }
            messages.push(RequestMessage::assistant(
                if text.trim().is_empty() {
                    None
                } else {
                    Some(text)
                },
                Some(assistant_calls),
            ));

            for (id, name, arguments, parse_error) in pending {
                calls += 1;
                if calls > self.config.max_tool_calls {
                    return Err(LlmError::ToolCallsExceeded(self.config.max_tool_calls));
                }
                let (result, error) = if let Some(error) = parse_error {
                    (None, Some(format!("invalid tool arguments: {error}")))
                } else if let Some(tool) = tool_map.get(&name) {
                    let context = ToolContext {
                        game,
                        npc: &request.npc,
                        account: &request.account,
                        call_id: &id,
                    };
                    match tool.call(&context, arguments.clone()).await {
                        Ok(value) => (Some(value), None),
                        Err(error) => (None, Some(error.to_string())),
                    }
                } else {
                    (None, Some(format!("unknown tool: {name}")))
                };
                let content =
                    encode_tool_result(&result, &error, self.config.max_tool_result_chars);
                messages.push(RequestMessage::tool(id.clone(), content));
                tool_calls.push(ToolCallRecord {
                    id,
                    name,
                    arguments,
                    result,
                    error,
                    round: rounds,
                });
            }
            rounds = rounds.saturating_add(1);
        }
    }

    async fn finalize_json(
        &self,
        profile: &NpcLlmProfile,
        messages: &mut Vec<RequestMessage>,
        outcome: &mut LoopOutcome,
    ) -> Result<Option<Value>, LlmError> {
        match &profile.response_format {
            ResponseFormat::Text => Ok(extract_json(&outcome.text)),
            _ => {
                if let Some(value) = extract_json(&outcome.text) {
                    return Ok(Some(value));
                }
                messages.push(RequestMessage::assistant(Some(outcome.text.clone()), None));
                messages.push(RequestMessage::user(
                    "Your previous response was not valid JSON. Return only one JSON object \
                     with no markdown fences and no extra text.",
                ));
                let chat = ChatRequest {
                    model: profile
                        .model
                        .clone()
                        .unwrap_or_else(|| self.config.model.clone()),
                    messages: messages.clone(),
                    tools: None,
                    tool_choice: None,
                    temperature: self.config.temperature,
                    max_tokens: self.config.max_tokens,
                    response_format: wire_response_format(&profile.response_format),
                };
                let response = self.transport.complete(chat).await?;
                let usage = response.usage();
                let choice = response
                    .choices
                    .into_iter()
                    .next()
                    .ok_or_else(|| LlmError::output("provider returned no choices"))?;
                outcome.usage = merge_usage(outcome.usage, usage);
                outcome.finish_reason = choice.finish_reason;
                let message = choice.message.unwrap_or_default();
                if message
                    .tool_calls
                    .as_ref()
                    .is_some_and(|calls| !calls.is_empty())
                {
                    return Err(LlmError::output(
                        "model requested tools during the JSON repair turn",
                    ));
                }
                outcome.text = extract_text(message.content.as_ref());
                extract_json(&outcome.text).map(Some).ok_or_else(|| {
                    LlmError::output(format!(
                        "model did not return valid JSON{}",
                        outcome
                            .finish_reason
                            .as_deref()
                            .map(|reason| format!(" (finish_reason: {reason})"))
                            .unwrap_or_default()
                    ))
                })
            }
        }
    }
}

#[derive(Default)]
struct ResolvedTools {
    map: BTreeMap<String, Arc<dyn LlmTool>>,
    definitions: Vec<ToolDef>,
}

struct LoopOutcome {
    text: String,
    tool_calls: Vec<ToolCallRecord>,
    usage: Option<LlmUsage>,
    model: String,
    finish_reason: Option<String>,
    tool_rounds: u32,
}

fn wire_response_format(format: &ResponseFormat) -> Option<ResponseFormatWire> {
    match format {
        ResponseFormat::Text => None,
        ResponseFormat::JsonObject => Some(ResponseFormatWire::JsonObject),
        ResponseFormat::JsonSchema {
            name,
            schema,
            strict,
        } => Some(ResponseFormatWire::JsonSchema {
            json_schema: JsonSchemaSpec {
                name: name.clone(),
                schema: schema.clone(),
                strict: Some(*strict),
            },
        }),
    }
}

fn merge_usage(current: Option<LlmUsage>, next: Option<LlmUsage>) -> Option<LlmUsage> {
    match (current, next) {
        (None, None) => None,
        (Some(usage), None) | (None, Some(usage)) => Some(usage),
        (Some(left), Some(right)) => Some(LlmUsage {
            prompt_tokens: left.prompt_tokens.saturating_add(right.prompt_tokens),
            completion_tokens: left
                .completion_tokens
                .saturating_add(right.completion_tokens),
            total_tokens: left.total_tokens.saturating_add(right.total_tokens),
        }),
    }
}

fn encode_tool_result(result: &Option<Value>, error: &Option<String>, max_chars: usize) -> String {
    let value = match (result, error) {
        (Some(value), _) => value.clone(),
        (None, Some(error)) => serde_json::json!({ "error": error }),
        (None, None) => Value::Null,
    };
    let text = serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned());
    if text.chars().count() <= max_chars {
        return text;
    }
    let mut truncated: String = text.chars().take(max_chars.saturating_sub(18)).collect();
    truncated.push_str("...<truncated>");
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_sums_across_rounds() {
        let first = LlmUsage {
            prompt_tokens: 10,
            completion_tokens: 2,
            total_tokens: 12,
        };
        let second = LlmUsage {
            prompt_tokens: 20,
            completion_tokens: 3,
            total_tokens: 23,
        };
        assert_eq!(
            merge_usage(Some(first), Some(second)),
            Some(LlmUsage {
                prompt_tokens: 30,
                completion_tokens: 5,
                total_tokens: 35,
            })
        );
    }

    #[test]
    fn tool_results_are_truncated() {
        let value = Value::String("x".repeat(100));
        let encoded = encode_tool_result(&Some(value), &None, 40);
        assert!(encoded.ends_with("...<truncated>"));
        assert!(encoded.chars().count() <= 40);
    }
}
