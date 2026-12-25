//! Tools, calls and results.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::Caller;

/// Describes a tool, as `tools/list` shows it.
#[derive(Debug, Clone)]
pub struct Tool {
    pub(crate) name: String,
    json: Map<String, Value>,
}

impl Tool {
    /// `input` is the JSON Schema of the arguments, such as from `schemars`.
    /// Anything but an object schema becomes one without properties.
    pub fn new(name: impl Into<String>, description: impl Into<String>, input: Value) -> Self {
        let name = name.into();
        let input = match input {
            Value::Object(mut schema) => {
                schema.entry("type").or_insert_with(|| "object".into());
                Value::Object(schema)
            }
            _ => json!({"type": "object"}),
        };
        let mut json = Map::new();
        json.insert("name".into(), name.clone().into());
        json.insert("description".into(), description.into().into());
        json.insert("inputSchema".into(), input);
        Self { name, json }
    }

    /// Its name, for people.
    pub fn title(self, title: impl Into<String>) -> Self {
        self.with("title", title.into())
    }

    /// The JSON Schema of [`ToolResult::json`] results.
    pub fn output(self, schema: Value) -> Self {
        self.with("outputSchema", schema)
    }

    /// It changes nothing.
    pub fn read_only(self, yes: bool) -> Self {
        self.hint("readOnlyHint", yes)
    }

    /// It may delete or overwrite something. Clients assume so of a tool that isn't
    /// read-only, unless this says no.
    pub fn destructive(self, yes: bool) -> Self {
        self.hint("destructiveHint", yes)
    }

    /// Calling it again with the same arguments changes nothing more.
    pub fn idempotent(self, yes: bool) -> Self {
        self.hint("idempotentHint", yes)
    }

    /// It reaches things outside this server's own.
    pub fn open_world(self, yes: bool) -> Self {
        self.hint("openWorldHint", yes)
    }

    /// Any other member, such as `_meta`.
    pub fn with(mut self, member: &str, value: impl Into<Value>) -> Self {
        self.json.insert(member.into(), value.into());
        self
    }

    fn hint(mut self, name: &str, yes: bool) -> Self {
        let hints = self.json.entry("annotations").or_insert_with(|| json!({}));
        hints[name] = yes.into();
        self
    }

    pub(crate) fn into_json(self) -> Value {
        Value::Object(self.json)
    }
}

/// One call of a tool.
#[derive(Debug, Clone)]
pub struct Call {
    /// The tool, which is one of [`Server::tools`](crate::Server::tools).
    pub name: String,
    /// The arguments as the client sent them. They haven't been checked against the
    /// tool's schema.
    pub arguments: Map<String, Value>,
    /// Who asks.
    pub caller: Caller,
}

impl Call {
    /// Read the arguments into `T`. The error is meant for the model.
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_value(Value::Object(self.arguments.clone()))
            .map_err(|e| format!("invalid arguments: {e}"))
    }
}

/// What a tool answers.
#[derive(Debug, Clone, Default)]
pub struct ToolResult {
    /// Content blocks, such as `{"type": "text", "text": "…"}`.
    pub content: Vec<Value>,
    /// The result as data. Tools with an output schema need it.
    pub structured: Option<Value>,
}

impl ToolResult {
    /// A text.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![json!({"type": "text", "text": text.into()})],
            structured: None,
        }
    }

    /// Data, which is also sent as text for clients that read only that.
    pub fn json(value: &impl Serialize) -> Result<Self, String> {
        let value = serde_json::to_value(value).map_err(|e| e.to_string())?;
        let mut result = Self::text(value.to_string());
        // Structured content must be an object.
        result.structured = Some(value).filter(Value::is_object);
        Ok(result)
    }
}
