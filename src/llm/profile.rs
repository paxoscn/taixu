use serde_json::Value;

use crate::ids::NpcId;

use super::error::LlmError;

/// How the model's final answer is expected to be shaped.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ResponseFormat {
    /// Plain text. A JSON object is still extracted opportunistically.
    #[default]
    Text,
    /// Ask the provider for JSON mode (`{"type":"json_object"}`).
    JsonObject,
    /// Ask the provider for a structured output schema.
    JsonSchema {
        name: String,
        schema: Value,
        strict: bool,
    },
}

/// Per-NPC LLM settings. Registered on the runtime, never persisted.
#[derive(Clone, Debug, PartialEq)]
pub struct NpcLlmProfile {
    pub npc: NpcId,
    /// Overrides [`super::LlmConfig::model`] when set.
    pub model: Option<String>,
    /// Extra instructions appended after the generated identity block.
    pub instructions: Option<String>,
    pub response_format: ResponseFormat,
    /// Tool allowlist; order is preserved in the provider request.
    pub tools: Vec<String>,
    pub max_tool_rounds: Option<u32>,
    pub history_window: Option<usize>,
}

impl NpcLlmProfile {
    pub fn new(npc: impl Into<NpcId>) -> Self {
        Self {
            npc: npc.into(),
            model: None,
            instructions: None,
            response_format: ResponseFormat::Text,
            tools: Vec::new(),
            max_tool_rounds: None,
            history_window: None,
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn with_instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }

    pub fn with_response_format(mut self, format: ResponseFormat) -> Self {
        self.response_format = format;
        self
    }

    pub fn with_tools<I, S>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.tools = tools.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_tool(mut self, tool: impl Into<String>) -> Self {
        self.tools.push(tool.into());
        self
    }

    pub fn with_max_tool_rounds(mut self, rounds: u32) -> Self {
        self.max_tool_rounds = Some(rounds);
        self
    }

    pub fn with_history_window(mut self, messages: usize) -> Self {
        self.history_window = Some(messages);
        self
    }

    pub(crate) fn validate(&self) -> Result<(), LlmError> {
        if let Some(model) = &self.model {
            if model.trim().is_empty() {
                return Err(LlmError::config("profile model must not be empty"));
            }
        }
        if let Some(rounds) = self.max_tool_rounds {
            if rounds == 0 {
                return Err(LlmError::config(
                    "profile max_tool_rounds must be greater than zero",
                ));
            }
        }
        if let Some(window) = self.history_window {
            if window == 0 {
                return Err(LlmError::config(
                    "profile history_window must be greater than zero",
                ));
            }
        }
        match &self.response_format {
            ResponseFormat::Text | ResponseFormat::JsonObject => {}
            ResponseFormat::JsonSchema { name, schema, .. } => {
                if name.trim().is_empty() {
                    return Err(LlmError::config("response schema name must not be empty"));
                }
                if !schema.is_object() {
                    return Err(LlmError::config("response schema must be a JSON object"));
                }
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for tool in &self.tools {
            if tool.trim().is_empty() {
                return Err(LlmError::config("tool names must not be empty"));
            }
            if !seen.insert(tool) {
                return Err(LlmError::config(format!("duplicate tool {tool:?}")));
            }
        }
        Ok(())
    }
}
