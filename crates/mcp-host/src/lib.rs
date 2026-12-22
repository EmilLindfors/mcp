//! # mcp-host
//!
//! Serve an [`mcp_device::Device`] over MCP on stdio. Dual-era, as the
//! 2026-07-28 versioning rules describe:
//!
//! - **Modern clients** (2026-07-28): every request carries `_meta` with the
//!   protocol version and client capabilities. `server/discover` is
//!   implemented, unsupported versions get `UnsupportedProtocolVersionError`
//!   (-32022), results carry `resultType`, and hazardous tools ask for human
//!   confirmation with an `input_required` result (multi round-trip requests)
//!   whose `requestState` is integrity-protected with HMAC-SHA256.
//! - **Legacy clients** (2025-11-25 and earlier): `initialize` selects legacy
//!   semantics for the process. Hazardous tools are refused, because legacy
//!   confirmation needs server-initiated requests, which this host doesn't send.
//!
//! A parameterless, read-only `read_state` tool also serves the live JSON
//! resource [`STATE_URI`] in both versions. No subscriptions are advertised.
//!
//! JSON-RPC handling runs through [`Host::handle`] with an
//! explicit clock, so it's tested without stdio.

mod input;

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::validate::ArgValue;
use mcp_device::{EXTENSION_ID, json as dj};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// The modern protocol version this host implements.
pub const MODERN: &str = "2026-07-28";
/// Legacy versions accepted through `initialize`.
pub const LEGACY: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

/// Server-local resource for a fresh device state snapshot.
pub const STATE_URI: &str = "device://local/state";

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const META_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";
const CONFIRM_KEY: &str = "confirm";
const MAX_PENDING: usize = 32;
const CONFIRM_TTL_MS: u64 = 5 * 60 * 1000;

/// An MCP host for one device.
pub struct Host<D> {
    device: D,
    legacy: Option<LegacySession>,
    secret: [u8; 32],
    next_confirmation: u64,
    pending: VecDeque<u64>,
    instructions: String,
}

struct LegacySession {
    version: String,
}

enum Era {
    Modern { elicitation: bool },
    Legacy,
}

impl<D: Device> Host<D> {
    /// Wrap a device. The `requestState` key is random per process.
    pub fn new(device: D) -> Self {
        let mut secret = [0u8; 32];
        getrandom::fill(&mut secret).expect("OS randomness");
        Self::with_secret(device, secret)
    }

    /// Wrap a device with a fixed `requestState` key (tests).
    pub fn with_secret(device: D, secret: [u8; 32]) -> Self {
        let (name, _) = device.info();
        Host {
            device,
            legacy: None,
            secret,
            next_confirmation: 0,
            pending: VecDeque::new(),
            instructions: format!(
                "Tools for the physical device '{name}'. Results report an outcome \
                 (verified, applied, unknown, mismatch, deferred) and whether state was \
                 commanded or measured; read state back before assuming a change took effect."
            ),
        }
    }

    /// The wrapped device.
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    /// Run device housekeeping. Returns `(event, payload)` when something happened.
    pub fn poll(&mut self, now_ms: u64) -> Option<(&'static str, Value)> {
        let mut s = String::new();
        let name = self.device.poll(now_ms, &mut s)?;
        Some((name, serde_json::from_str(&s).unwrap_or(Value::String(s))))
    }

    /// Handle one JSON-RPC message. Returns the response, or `None` for notifications.
    /// Callers decoding JSON must reject duplicate object keys before
    /// constructing the value, as [`serve_stdio`] does.
    pub fn handle(&mut self, msg: &Value, now_ms: u64) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let r = match method {
            "initialize" => Ok(self.initialize(&params)),
            "server/discover" => self.era(&params, true).map(|_| self.discover()),
            "ping" => self.era(&params, false).map(|_| json!({})),
            "resources/list" => self
                .era(&params, false)
                .map(|era| self.resources_list(&era)),
            "resources/templates/list" if self.state_tool().is_some() => self
                .era(&params, false)
                .map(|era| cacheable(&era, json!({"resourceTemplates":[]}), 3_600_000)),
            "resources/read" => self
                .era(&params, false)
                .and_then(|era| self.resources_read(&params, &era, now_ms)),
            "tools/list" => self.era(&params, false).map(|era| self.tools_list(&era)),
            "tools/call" => self
                .era(&params, false)
                .and_then(|era| self.tools_call(&params, &era, now_ms)),
            _ => Err(rpc_error(
                -32601,
                format!("Method not found: {method}"),
                None,
            )),
        };
        Some(match r {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        })
    }

    fn era(&self, params: &Value, discovery: bool) -> Result<Era, Value> {
        let invalid = |field| {
            rpc_error(
                -32602,
                format!("Missing or malformed request field: {field}"),
                None,
            )
        };
        let meta = match params.get("_meta") {
            Some(Value::Object(m)) => Some(m),
            Some(_) => return Err(invalid("_meta")),
            None => None,
        };
        let version = match meta.and_then(|m| m.get(META_VERSION)) {
            Some(Value::String(version)) => Some(version.as_str()),
            Some(_) => return Err(invalid(META_VERSION)),
            None if discovery => return Err(invalid(META_VERSION)),
            None => None,
        };
        if let Some(other) = version.filter(|v| *v != MODERN && !LEGACY.contains(v)) {
            let mut supported = vec![MODERN];
            supported.extend_from_slice(LEGACY);
            return Err(rpc_error(
                -32022,
                "Unsupported protocol version".into(),
                Some(json!({"supported": supported, "requested": other})),
            ));
        }
        let modern = version == Some(MODERN);
        if modern || discovery {
            // Optional, but well-formed if present.
            let malformed = |info: &Value| {
                ["name", "version"]
                    .iter()
                    .any(|field| !info.get(field).is_some_and(Value::is_string))
            };
            if meta.and_then(|m| m.get(META_CLIENT)).is_some_and(malformed) {
                return Err(invalid(META_CLIENT));
            }
            let caps = meta
                .and_then(|m| m.get(META_CAPS))
                .and_then(Value::as_object)
                .ok_or_else(|| invalid(META_CAPS))?;
            if modern {
                let elicitation = match caps.get("elicitation") {
                    None => false,
                    Some(Value::Object(m)) => {
                        for mode in ["form", "url"] {
                            if m.get(mode).is_some_and(|v| !v.is_object()) {
                                return Err(invalid(META_CAPS));
                            }
                        }
                        // An empty elicitation declaration signals form support.
                        m.contains_key("form") || !m.contains_key("url")
                    }
                    Some(_) => return Err(invalid(META_CAPS)),
                };
                return Ok(Era::Modern { elicitation });
            }
        }
        Ok(Era::Legacy)
    }

    fn initialize(&mut self, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(LEGACY[0]);
        let version = if LEGACY.contains(&requested) {
            requested
        } else {
            LEGACY[0]
        };
        self.legacy = Some(LegacySession {
            version: version.to_string(),
        });
        let (name, ver) = self.device.info();
        json!({
            "protocolVersion": version,
            "capabilities": self.capabilities(&Era::Legacy),
            "serverInfo": {"name": name, "version": ver},
            "instructions": self.instructions,
        })
    }

    fn discover(&self) -> Value {
        let (name, ver) = self.device.info();
        let mut supported = vec![MODERN];
        supported.extend_from_slice(LEGACY);
        json!({
            "resultType": "complete",
            "supportedVersions": supported,
            "capabilities": self.capabilities(&Era::Modern { elicitation: false }),
            "_meta": {META_SERVER: {"name": name, "version": ver}},
            "instructions": self.instructions,
            "ttlMs": 3_600_000,
            "cacheScope": "private",
        })
    }

    fn state_tool(&self) -> Option<&'static mcp_device::Tool> {
        mcp_device::desc::find(self.device.tools(), "read_state")
            .filter(|t| t.safety.read_only() && t.params.is_empty())
    }

    fn capabilities(&self, era: &Era) -> Value {
        let mut caps = match era {
            Era::Legacy => json!({"tools":{"listChanged":false}}),
            Era::Modern { .. } => json!({"tools":{}, "extensions":{EXTENSION_ID:{}}}),
        };
        if self.state_tool().is_some() {
            caps["resources"] = json!({});
            if matches!(era, Era::Modern { .. }) {
                caps["extensions"][EXTENSION_ID]["stateResource"] = STATE_URI.into();
            }
        }
        caps
    }

    fn resources_list(&self, era: &Era) -> Value {
        let resources: Vec<_> = self
            .state_tool()
            .into_iter()
            .map(|t| {
                json!({
                    "uri":STATE_URI, "name":t.name, "title":t.title,
                    "description":t.description, "mimeType":"application/json",
                })
            })
            .collect();
        cacheable(era, json!({"resources": resources}), 3_600_000)
    }

    fn resources_read(&mut self, params: &Value, era: &Era, now_ms: u64) -> Result<Value, Value> {
        let uri = params
            .get("uri")
            .and_then(Value::as_str)
            .ok_or_else(|| rpc_error(-32602, "resources/read needs a URI".into(), None))?;
        let tool = self
            .state_tool()
            .filter(|_| uri == STATE_URI)
            .ok_or_else(|| {
                let code = match era {
                    Era::Modern { .. } => -32602,
                    Era::Legacy => -32002,
                };
                rpc_error(code, "Resource not found".into(), Some(json!({"uri":uri})))
            })?;
        let mut text = String::new();
        let meta = CallMeta {
            now_ms,
            ..CallMeta::default()
        };
        let outcome = self
            .device
            .call(tool.name, &mut std::iter::empty(), meta, &mut text);
        if !matches!(
            outcome,
            Ok(mcp_device::Outcome::Applied | mcp_device::Outcome::Verified)
        ) || !serde_json::from_str::<Value>(&text).is_ok_and(|v| v.is_object())
        {
            return Err(rpc_error(-32603, "Device state unavailable".into(), None));
        }
        Ok(cacheable(
            era,
            json!({"contents":[{
                "uri":STATE_URI, "mimeType":"application/json", "text":text
            }]}),
            0,
        ))
    }

    fn tools_list(&self, era: &Era) -> Value {
        let mut s = String::new();
        dj::tools_list_result(&mut s, self.device.tools(), 3_600_000).expect("fmt to String");
        let mut v: Value = serde_json::from_str(&s).expect("valid tools/list JSON");
        if matches!(era, Era::Legacy) {
            let o = v.as_object_mut().expect("object");
            for k in ["resultType", "ttlMs", "cacheScope"] {
                o.remove(k);
            }
        }
        v
    }

    fn tools_call(&mut self, params: &Value, era: &Era, now_ms: u64) -> Result<Value, Value> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| rpc_error(-32602, "tools/call needs a tool name".into(), None))?;
        let empty = Map::new();
        let arguments = match params.get("arguments") {
            None => &empty,
            Some(Value::Object(args)) => args,
            _ => {
                return Err(rpc_error(
                    -32602,
                    "arguments must be an object".into(),
                    None,
                ));
            }
        };
        let mut meta = call_meta(params, now_ms)?;
        let safety = mcp_device::desc::find(self.device.tools(), name)
            .ok_or_else(|| rpc_error(-32602, format!("Unknown tool: {name}"), None))?
            .safety;
        let read_only = safety.read_only();
        // A preview or a read can't have an effect, whatever went wrong.
        let effect = |outcome: &str| match (meta.dry_run, read_only) {
            (true, _) => json!({"dryRun": true}),
            (_, true) => json!({}),
            _ => json!({"outcome": outcome}),
        };

        // Arrays and objects aren't valid for any device parameter.
        if let Some((k, _)) = arguments
            .iter()
            .find(|(_, v)| v.is_array() || v.is_object())
        {
            return Ok(self.tool_error(
                era,
                "type",
                &format!("argument '{k}' has an unsupported type"),
                effect("rejected"),
            ));
        }
        let digest = args_digest(name, arguments, &meta);
        // Without an answer the challenge stays open, and the person is asked again.
        let response = &params["inputResponses"][CONFIRM_KEY];
        if matches!(era, Era::Modern { elicitation: true })
            && safety.requires_confirmation()
            && !response.is_null()
        {
            let valid = self.take_confirmation(params, &digest, now_ms);
            // A "no" counts even if the question has expired.
            if response["action"] != "accept" || response["content"]["approve"] != true {
                return Ok(self.tool_error(
                    era,
                    "confirmation_declined",
                    "Action was not approved.",
                    effect("rejected"),
                ));
            }
            meta.confirmed = valid;
        }

        let mut it = arguments.iter().map(|(k, v)| (k.as_str(), to_arg(v)));
        let mut out = String::new();
        match self.device.call(name, &mut it, meta, &mut out) {
            Ok(outcome) => {
                let structured: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
                let mut r = json!({
                    "content": [{"type": "text", "text": out}],
                    "structuredContent": structured,
                    "isError": outcome.is_error(),
                    "_meta": {EXTENSION_ID: effect(outcome.as_str())},
                });
                if matches!(era, Era::Modern { .. }) {
                    r["resultType"] = "complete".into();
                }
                Ok(r)
            }
            Err(CallError::UnknownTool) => Err(rpc_error(-32602, format!("Unknown tool: {name}"), None)),
            Err(CallError::Policy(Decision::NeedsConfirmation)) => match era {
                Era::Modern { elicitation: true } => Ok(self.ask_confirmation(name, arguments, &digest, now_ms)),
                _ => Ok(self.tool_error(
                    era,
                    "needs_confirmation",
                    &format!("'{name}' requires a person to confirm each call, and this client can't ask (no elicitation support)."),
                    effect("rejected"),
                )),
            },
            Err(e) => {
                let mut ext = effect(e.outcome().as_str());
                if let CallError::Policy(Decision::Deferred { retry_after_ms }) = e {
                    ext["retryAfterMs"] = retry_after_ms.into();
                }
                let detail = match e {
                    CallError::Invalid(r) => match r.param() {
                        Some(p) => format!("rejected: {} ({p})", r.code()),
                        None => format!("rejected: {}", r.code()),
                    },
                    CallError::Policy(Decision::Deferred { retry_after_ms }) => {
                        format!("deferred: try again in {retry_after_ms} ms")
                    }
                    CallError::UnknownDelivery => "No conclusive reply from the device. Read the state before trying again, and reuse the same idempotency key if you retry.".into(),
                    other => other.code().to_string(),
                };
                Ok(self.tool_error(era, e.code(), &detail, ext))
            }
        }
    }

    fn tool_error(&self, era: &Era, code: &str, text: &str, mut ext: Value) -> Value {
        ext["reason"] = code.into();
        let mut r = json!({
            "content": [{"type": "text", "text": text}],
            "isError": true,
            "_meta": {EXTENSION_ID: ext},
        });
        if matches!(era, Era::Modern { .. }) {
            r["resultType"] = "complete".into();
        }
        r
    }

    fn ask_confirmation(
        &mut self,
        tool: &str,
        args: &Map<String, Value>,
        digest: &str,
        now_ms: u64,
    ) -> Value {
        let exp = now_ms.saturating_add(CONFIRM_TTL_MS);
        let id = self.next_confirmation;
        self.next_confirmation = id.checked_add(1).expect("confirmation counter exhausted");
        // Eviction invalidates an outstanding challenge, never a used-token marker.
        if self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back(id);
        let body = format!("v2.{id}.{exp}.{digest}");
        let description = mcp_device::desc::find(self.device.tools(), tool)
            .map_or("Hazardous operation.", |t| t.description);
        let arguments = serde_json::to_string(args).expect("JSON arguments");
        let state = format!("{body}.{}", hex(&self.tag(&body)));
        json!({
            "resultType": "input_required",
            "inputRequests": {
                CONFIRM_KEY: {
                    "method": "elicitation/create",
                    "params": {
                        "mode": "form",
                        "message": format!("{description} Allow '{tool}' once with arguments {arguments}?"),
                        "requestedSchema": {
                            "type": "object",
                            "properties": {"approve": {"type": "boolean", "title": format!("Allow {tool}")}},
                            "required": ["approve"]
                        }
                    }
                }
            },
            "requestState": state,
        })
    }

    /// A retry is confirmed only if the person accepted *and* the state was
    /// issued by this process, for these exact arguments, and hasn't expired.
    fn take_confirmation(&mut self, params: &Value, digest: &str, now_ms: u64) -> bool {
        let Some(state) = params.get("requestState").and_then(Value::as_str) else {
            return false;
        };
        let Some((body, tag_hex)) = state.rsplit_once('.') else {
            return false;
        };
        let mut parts = body.splitn(4, '.');
        let (Some("v2"), Some(id), Some(exp), Some(d)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let (Ok(id), Ok(exp)) = (id.parse::<u64>(), exp.parse::<u64>()) else {
            return false;
        };
        let Some(tag) = unhex(tag_hex) else {
            return false;
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).expect("any key length");
        mac.update(body.as_bytes());
        if mac.verify_slice(&tag).is_err() || exp <= now_ms || d != digest {
            return false;
        }
        let Some(pos) = self.pending.iter().position(|&n| n == id) else {
            return false;
        };
        self.pending.remove(pos);
        true
    }

    fn tag(&self, body: &str) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.secret).expect("any key length");
        mac.update(body.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    /// The legacy protocol version negotiated with `initialize`, if any.
    pub fn legacy_version(&self) -> Option<&str> {
        self.legacy.as_ref().map(|l| l.version.as_str())
    }
}

fn cacheable(era: &Era, mut result: Value, ttl_ms: u64) -> Value {
    if matches!(era, Era::Modern { .. }) {
        result["resultType"] = "complete".into();
        result["ttlMs"] = ttl_ms.into();
        result["cacheScope"] = "private".into();
    }
    result
}

// Unknown controls could be misspelled safety instructions. Only the device
// extension is closed. Other MCP metadata belongs to the caller.
fn call_meta(params: &Value, now_ms: u64) -> Result<CallMeta, Value> {
    let mut meta = CallMeta {
        now_ms,
        ..CallMeta::default()
    };
    let Some(raw) = params.get("_meta") else {
        return Ok(meta);
    };
    let fields = raw
        .as_object()
        .ok_or_else(|| rpc_error(-32602, "_meta must be an object".into(), None))?;
    let Some(ext) = fields.get(EXTENSION_ID) else {
        return Ok(meta);
    };
    let controls = ext
        .as_object()
        .ok_or_else(|| rpc_error(-32602, format!("{EXTENSION_ID} must be an object"), None))?;
    for (field, value) in controls {
        match (field.as_str(), value) {
            ("dryRun", Value::Bool(dry)) => meta.dry_run = *dry,
            ("idempotencyKey", Value::String(key)) if !key.is_empty() => {
                meta.idempotency_key = Some(mcp_device::fnv1a64(key.as_bytes()));
            }
            _ => {
                return Err(rpc_error(
                    -32602,
                    format!("Invalid {EXTENSION_ID} control: {field}"),
                    None,
                ));
            }
        }
    }
    if meta.dry_run && meta.idempotency_key.is_some() {
        // A preview is not an action, so there is nothing to identify.
        return Err(rpc_error(
            -32602,
            format!("{EXTENSION_ID}: dryRun and idempotencyKey exclude each other"),
            None,
        ));
    }
    Ok(meta)
}

fn to_arg(v: &Value) -> ArgValue<'_> {
    match v {
        Value::Null => ArgValue::Null,
        Value::Bool(b) => ArgValue::Bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => ArgValue::Int(i),
            None => ArgValue::Number(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => ArgValue::Str(s),
        // Filtered out before the call.
        _ => ArgValue::Null,
    }
}

fn args_digest(tool: &str, args: &Map<String, Value>, meta: &CallMeta) -> String {
    // Bind approval to the controls as well as the ordered argument map.
    let bytes = serde_json::to_vec(&(tool, args, meta.idempotency_key, meta.dry_run))
        .expect("JSON arguments");
    hex(&Sha256::digest(bytes)[..16])
}

fn rpc_error(code: i64, message: String, data: Option<Value>) -> Value {
    let mut e = json!({"code": code, "message": message});
    if let Some(d) = data {
        e["data"] = d;
    }
    e
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Serve over stdin/stdout until stdin closes. `tick` runs before each poll
/// with the current time (simulations use it to schedule faults). Device
/// events are logged to stderr.
pub fn serve_stdio<D: Device>(mut host: Host<D>, mut tick: impl FnMut(&mut D, u64)) {
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(l) = line else { break };
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    let mut stdout = std::io::stdout();
    loop {
        let now = start.elapsed().as_millis() as u64;
        tick(host.device_mut(), now);
        while let Some((name, payload)) = host.poll(now) {
            eprintln!("[event] {name} {payload}");
        }
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(line) if line.trim().is_empty() => {}
            Ok(line) => {
                let now = start.elapsed().as_millis() as u64;
                let resp = match serde_json::from_str::<input::Message>(&line) {
                    Ok(input::Message(msg)) => host.handle(&msg, now),
                    Err(e) => Some(
                        json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("Parse error: {e}")}}),
                    ),
                };
                if let Some(r) = resp {
                    let _ = writeln!(stdout, "{r}");
                    let _ = stdout.flush();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}
