//! The device extension (`extension/device.md`) on `rmcp`, the official Rust
//! MCP SDK. The SDK handles the protocol: versions, lifecycle and the shape of
//! each result. This crate adds what the extension defines.
//!
//! [`DeviceServer`] serves any [`Device`]. Hazardous tools need a client on
//! 2026-07-28 that can show a form, and are refused for all others.

mod confirm;
mod worker;

use std::sync::Mutex;
use std::time::Instant;

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::{EXTENSION_ID, Outcome, Tool, json as device_json};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    InputRequiredResult, JsonObject, ListResourcesResult, ListToolsResult, MetaObject,
    PaginatedRequestParams, ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse,
    ReadResourceResult, RequestMetaObject, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use confirm::{Action, Confirmations};
use worker::{Lost, Worker};

/// The resource with the device's current state.
pub const STATE_URI: &str = "device://local/state";

const CONFIRM: &str = "confirm";
const LIST_TTL_MS: u64 = 3_600_000;

/// Serves one device over MCP.
pub struct DeviceServer {
    worker: Worker,
    confirmations: Mutex<Confirmations>,
}

impl DeviceServer {
    /// Build the device on a thread of its own, which also keeps its timers
    /// running. The device itself doesn't have to be `Send`. It stops when the
    /// server is dropped.
    ///
    /// # Panics
    ///
    /// If `build` panics.
    pub fn start<D: Device>(build: impl FnOnce() -> D + Send + 'static) -> Self {
        Self {
            worker: Worker::start(build),
            confirmations: Mutex::default(),
        }
    }

    /// The tool behind [`STATE_URI`].
    fn state_tool(&self) -> Option<&'static Tool> {
        mcp_device::desc::find(self.worker.tools, "read_state")
            .filter(|t| t.safety.read_only() && t.params.is_empty())
    }
}

impl ServerHandler for DeviceServer {
    fn get_info(&self) -> ServerConfig {
        let mut settings = JsonObject::new();
        let mut capabilities = ServerCapabilities::builder().enable_tools().build();
        if self.state_tool().is_some() {
            settings.insert("stateResource".into(), STATE_URI.into());
            capabilities.resources = Some(Default::default());
        }
        capabilities.extensions = Some([(EXTENSION_ID.to_string(), settings)].into());

        let (name, version) = self.worker.info;
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(name, version))
            .with_instructions(format!(
                "Tools for the physical device '{name}'. Results report an outcome and whether \
                 the state was commanded or measured. Read the state before assuming that a \
                 change took effect."
            ))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let mut text = String::new();
        device_json::tools_list_result(&mut text, self.worker.tools, LIST_TTL_MS)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        serde_json::from_str(&text).map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let controls = Controls::from_meta(&context.meta)?;
        let tool = mcp_device::desc::find(self.worker.tools, &request.name).ok_or_else(|| {
            ErrorData::invalid_params(format!("Unknown tool: {}", request.name), None)
        })?;
        let report = Report {
            dry_run: controls.dry_run,
            read_only: tool.safety.read_only(),
        };
        let mut meta = CallMeta {
            idempotency_key: controls
                .idempotency_key
                .as_ref()
                .map(|key| mcp_device::fnv1a64(key.as_bytes())),
            dry_run: controls.dry_run,
            ..CallMeta::default()
        };
        let action = Action {
            tool: tool.name,
            arguments: request.arguments.unwrap_or_default(),
            idempotency_key: controls.idempotency_key,
        };
        let can_ask = can_ask(&context);
        // Without an answer, the device refuses and the person is asked again.
        let answer = request
            .input_responses
            .as_ref()
            .and_then(|responses| responses.get(CONFIRM))
            .filter(|answer| !answer.is_null());
        if let Some(answer) = answer
            && tool.safety.requires_confirmation()
            && can_ask
            && !controls.dry_run
        {
            let state = request.request_state.as_deref().unwrap_or_default();
            let asked = self.confirmations().take(state, &action, Instant::now());
            // A "no" counts even if the question has expired.
            if answer["action"] != "accept" || answer["content"]["approve"] != true {
                let text = "Action was not approved.";
                return Ok(report
                    .error("rejected", "confirmation_declined", text)
                    .into());
            }
            meta.confirmed = asked;
        }

        let reply = self
            .worker
            .call(tool.name, action.arguments.clone(), meta)
            .await;
        let error = match reply {
            Ok(Ok((outcome, text))) => return report.done(outcome, text).map(Into::into),
            Ok(Err(error)) => error,
            Err(Lost::BeforeCall) => CallError::Transmit,
            Err(Lost::DuringCall) => CallError::UnknownDelivery,
        };
        if error == CallError::Policy(Decision::NeedsConfirmation) && can_ask {
            return self.ask(tool, action).map(Into::into);
        }
        Ok(report.refused(tool, error).into())
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let resources: Vec<Value> = self
            .state_tool()
            .into_iter()
            .map(|tool| {
                json!({
                    "uri": STATE_URI, "name": tool.name, "title": tool.title,
                    "description": tool.description, "mimeType": "application/json",
                })
            })
            .collect();
        from_json(json!({ "resources": resources, "ttlMs": LIST_TTL_MS, "cacheScope": "private" }))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let tool = self
            .state_tool()
            .filter(|_| request.uri == STATE_URI)
            .ok_or_else(|| {
                ErrorData::resource_not_found(
                    "Resource not found",
                    Some(json!({ "uri": request.uri })),
                )
            })?;
        let reply = self
            .worker
            .call(tool.name, JsonObject::new(), CallMeta::default())
            .await;
        // Never an old state: either the device answers now, or this fails.
        let Ok(Ok((Outcome::Applied | Outcome::Verified, text))) = reply else {
            return Err(ErrorData::internal_error("Device state unavailable", None));
        };
        let result: ReadResourceResult = from_json(json!({
            "contents": [{ "uri": STATE_URI, "mimeType": "application/json", "text": text }],
            "ttlMs": 0, "cacheScope": "private",
        }))?;
        Ok(result.into())
    }
}

impl DeviceServer {
    fn confirmations(&self) -> std::sync::MutexGuard<'_, Confirmations> {
        self.confirmations.lock().expect("no panic while locked")
    }

    fn ask(&self, tool: &Tool, action: Action) -> Result<InputRequiredResult, ErrorData> {
        let arguments = Value::Object(action.arguments.clone());
        let state = self
            .confirmations()
            .issue(action, Instant::now())
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
        let name = tool.name;
        from_json(json!({
            "resultType": "input_required",
            "inputRequests": { CONFIRM: {
                "method": "elicitation/create",
                "params": {
                    "mode": "form",
                    "message": format!(
                        "{} Allow '{name}' once with arguments {arguments}?", tool.description
                    ),
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "approve": { "type": "boolean", "title": format!("Allow {name}") }
                        },
                        "required": ["approve"],
                    },
                },
            }},
            "requestState": state,
        }))
    }
}

/// Whether a person can be asked with an `input_required` result.
fn can_ask(context: &RequestContext<RoleServer>) -> bool {
    let modern = context
        .protocol_version()
        .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str());
    modern
        && context
            .client_capabilities()
            .and_then(|c| c.elicitation)
            .is_some_and(|e| e.supports_form())
}

/// The request controls. An unknown or malformed one is refused, since a
/// misspelled `dryRun` must not become a live action.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Controls {
    dry_run: bool,
    #[serde(deserialize_with = "nonempty")]
    idempotency_key: Option<String>,
}

impl Controls {
    fn from_meta(meta: &RequestMetaObject) -> Result<Self, ErrorData> {
        let Some(raw) = meta.get(EXTENSION_ID) else {
            return Ok(Self::default());
        };
        let invalid = |e: &str| ErrorData::invalid_params(format!("{EXTENSION_ID}: {e}"), None);
        // serde would also accept an array of the fields in order.
        if !raw.is_object() {
            return Err(invalid("must be an object"));
        }
        let controls = Self::deserialize(raw).map_err(|e| invalid(&e.to_string()))?;
        if controls.dry_run && controls.idempotency_key.is_some() {
            return Err(invalid("dryRun and idempotencyKey exclude each other"));
        }
        Ok(controls)
    }
}

/// Unlike a plain `Option`, this refuses `null`.
fn nonempty<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let key = String::deserialize(d)?;
    if key.is_empty() {
        return Err(serde::de::Error::custom("idempotencyKey is empty"));
    }
    Ok(Some(key))
}

/// Builds results with the extension's metadata.
#[derive(Clone, Copy)]
struct Report {
    dry_run: bool,
    read_only: bool,
}

impl Report {
    /// A preview or a read has no effect, whatever went wrong.
    fn effect(self, outcome: &str) -> JsonObject {
        let mut effect = JsonObject::new();
        if self.dry_run {
            effect.insert("dryRun".into(), true.into());
        } else if !self.read_only {
            effect.insert("outcome".into(), outcome.into());
        }
        effect
    }

    fn result(self, text: String, is_error: bool, effect: JsonObject) -> CallToolResult {
        let content = vec![ContentBlock::text(text)];
        let mut result = if is_error {
            CallToolResult::error(content)
        } else {
            CallToolResult::success(content)
        };
        let mut meta = MetaObject::default();
        meta.insert(EXTENSION_ID.into(), effect.into());
        result.meta = Some(meta);
        result
    }

    /// The device completed the call and described its state in `text`.
    fn done(self, outcome: Outcome, text: String) -> Result<CallToolResult, ErrorData> {
        let state: Value = serde_json::from_str(&text)
            .map_err(|_| ErrorData::internal_error("The device wrote invalid JSON", None))?;
        let effect = self.effect(outcome.as_str());
        let mut result = self.result(text, outcome.is_error(), effect);
        result.structured_content = Some(state);
        Ok(result)
    }

    fn error(self, outcome: &str, reason: &str, text: impl Into<String>) -> CallToolResult {
        let mut effect = self.effect(outcome);
        effect.insert("reason".into(), reason.into());
        self.result(text.into(), true, effect)
    }

    fn refused(self, tool: &Tool, error: CallError) -> CallToolResult {
        let code = error.code();
        let text = match error {
            CallError::Invalid(reject) => match reject.param() {
                Some(param) => format!("rejected: {code} ({param})"),
                None => format!("rejected: {code}"),
            },
            CallError::Policy(Decision::Deferred { retry_after_ms }) => {
                format!("deferred: try again in {retry_after_ms} ms")
            }
            CallError::Policy(Decision::NeedsConfirmation) => format!(
                "'{}' requires a person to confirm each call, and this client can't ask \
                 (no elicitation support).",
                tool.name
            ),
            CallError::UnknownDelivery => "No conclusive reply from the device. Read the state \
                 before trying again, and reuse the same idempotency key if you retry."
                .into(),
            _ => code.into(),
        };
        let mut result = self.error(error.outcome().as_str(), code, text);
        if let CallError::Policy(Decision::Deferred { retry_after_ms }) = error
            && let Some(Value::Object(effect)) =
                result.meta.as_mut().and_then(|m| m.get_mut(EXTENSION_ID))
        {
            effect.insert("retryAfterMs".into(), retry_after_ms.into());
        }
        result
    }
}

/// Many SDK types can't be built field by field outside the SDK.
fn from_json<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ErrorData> {
    serde_json::from_value(value).map_err(|e| ErrorData::internal_error(e.to_string(), None))
}

/// Serve a device over stdin and stdout until stdin closes. Use a
/// single-threaded runtime, so that calls reach the device in the order they
/// were sent.
pub async fn serve_stdio<D: Device>(
    build: impl FnOnce() -> D + Send + 'static,
) -> Result<(), Box<dyn std::error::Error>> {
    let server = DeviceServer::start(build);
    rmcp::serve_server(server, rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mismatch_is_an_error_that_still_shows_the_state() {
        let report = Report {
            dry_run: false,
            read_only: false,
        };
        let result = report.done(Outcome::Mismatch, r#"{"on":true}"#.into());
        let result = result.unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.structured_content, Some(json!({"on": true})));
        let meta = result.meta.unwrap();
        assert_eq!(meta[EXTENSION_ID], json!({"outcome": "mismatch"}));
    }
}
