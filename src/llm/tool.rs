use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use crate::game::Game;
use crate::ids::{AccountId, NpcId};

use super::error::LlmError;
use super::wire::ToolDef;

/// Extra context passed to a tool for the current turn.
///
/// Tools receive `&Game`, so they can query or mutate world state through the
/// facade. Keep side effects idempotent: the runtime does not roll tools back.
pub struct ToolContext<'a> {
    pub game: &'a Game,
    pub npc: &'a NpcId,
    pub account: &'a AccountId,
    pub call_id: &'a str,
}

/// A host-provided function the model may call.
#[async_trait]
pub trait LlmTool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    /// JSON Schema describing the arguments object.
    fn parameters(&self) -> &Value;
    async fn call(&self, context: &ToolContext<'_>, arguments: Value) -> Result<Value, LlmError>;
}

/// One tool invocation recorded for the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCallRecord {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub round: u32,
}

pub(crate) fn definition(tool: &dyn LlmTool) -> ToolDef {
    ToolDef::function(
        tool.name().to_owned(),
        tool.description().to_owned(),
        tool.parameters().clone(),
    )
}

pub(crate) fn validate_definition(
    name: &str,
    description: &str,
    parameters: &Value,
) -> Result<(), LlmError> {
    if name.is_empty()
        || name.len() > 64
        || !name.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
    {
        return Err(LlmError::config(format!(
            "invalid tool name {name:?}; use 1-64 ASCII alphanumerics, '_' or '-'"
        )));
    }
    if description.trim().is_empty() {
        return Err(LlmError::config(format!(
            "tool {name:?} must have a description"
        )));
    }
    if !parameters.is_object() {
        return Err(LlmError::config(format!(
            "tool {name:?} parameters must be a JSON object"
        )));
    }
    Ok(())
}

struct FnTool<F> {
    name: String,
    description: String,
    parameters: Value,
    call: F,
}

#[async_trait]
impl<F> LlmTool for FnTool<F>
where
    F: Fn(Value) -> Result<Value, LlmError> + Send + Sync + 'static,
{
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> &Value {
        &self.parameters
    }

    async fn call(&self, _context: &ToolContext<'_>, arguments: Value) -> Result<Value, LlmError> {
        (self.call)(arguments)
    }
}

/// Wrap a synchronous function as an [`LlmTool`].
///
/// The function runs inline on the caller's executor. Implement [`LlmTool`]
/// manually for long-running computations that should move to a blocking
/// thread pool.
pub fn fn_tool<F>(
    name: impl Into<String>,
    description: impl Into<String>,
    parameters: Value,
    call: F,
) -> Arc<dyn LlmTool>
where
    F: Fn(Value) -> Result<Value, LlmError> + Send + Sync + 'static,
{
    Arc::new(FnTool {
        name: name.into(),
        description: description.into(),
        parameters,
        call,
    })
}
