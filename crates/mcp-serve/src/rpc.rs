//! What each message does.

use std::sync::Arc;

use mcp_rs::http::same_text;
use mcp_rs::{Headers, LEGACY, MODERN};
use serde_json::{Map, Value, json};

use crate::{Call, Caller, Server, ToolResult};

const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

/// How long a client may keep the list of tools. A new release can change it.
const LIST_TTL_MS: u64 = 5 * 60 * 1000;

/// A JSON-RPC error and its HTTP status.
struct Fault {
    status: u16,
    code: i32,
    message: String,
    data: Option<Value>,
}

fn fault(status: u16, code: i32, message: impl Into<String>) -> Fault {
    Fault {
        status,
        code,
        message: message.into(),
        data: None,
    }
}

/// Handle one message. Returns the HTTP status and the reply, which a notification
/// doesn't get.
pub(crate) async fn handle<S: Server>(
    server: &Arc<S>,
    caller: Caller,
    headers: Headers<'_>,
    body: &[u8],
) -> (u16, Option<Value>) {
    let Ok(message) = serde_json::from_slice::<Value>(body) else {
        return reply(Value::Null, Err(fault(400, -32700, "Parse error")));
    };
    let id = message.get("id");
    let method = message.get("method").and_then(Value::as_str);
    if id.is_none() && method.is_some() {
        return (202, None);
    }
    let id = id.filter(|id| id.is_string() || id.is_i64() || id.is_u64());
    let (Some(method), Some(id), Some("2.0")) =
        (method, id, message.get("jsonrpc").and_then(Value::as_str))
    else {
        let id = id.cloned().unwrap_or_default();
        return reply(id, Err(fault(400, -32600, "Invalid request")));
    };
    let params = message.get("params").unwrap_or(&Value::Null);
    let result = run(server, caller, headers, method, params).await;
    reply(id.clone(), result)
}

fn reply(id: Value, result: Result<Value, Fault>) -> (u16, Option<Value>) {
    let (status, name, value) = match result {
        Ok(result) => (200, "result", result),
        Err(fault) => {
            let mut error = json!({"code": fault.code, "message": fault.message});
            if let Some(data) = fault.data {
                error["data"] = data;
            }
            (fault.status, "error", error)
        }
    };
    (
        status,
        Some(json!({"jsonrpc": "2.0", "id": id, name: value})),
    )
}

async fn run<S: Server>(
    server: &Arc<S>,
    caller: Caller,
    headers: Headers<'_>,
    method: &str,
    params: &Value,
) -> Result<Value, Fault> {
    check_headers(headers, method, params)?;
    if method == "initialize" {
        let asked = params.get("protocolVersion").and_then(Value::as_str);
        let version = LEGACY.iter().find(|&&v| asked == Some(v));
        let mut result = introduce(&**server);
        result.insert(
            "protocolVersion".into(),
            (*version.unwrap_or(&LEGACY[0])).into(),
        );
        return Ok(Value::Object(result));
    }
    let discover = method == "server/discover";
    let modern = modern(headers, params, discover)?;
    let mut result = match method {
        "server/discover" => {
            let mut result = introduce(&**server);
            let versions: Vec<&str> = [MODERN].iter().chain(LEGACY).copied().collect();
            result.insert("supportedVersions".into(), versions.into());
            let info = result.remove("serverInfo");
            result.insert(
                "_meta".into(),
                json!({"io.modelcontextprotocol/serverInfo": info}),
            );
            result
        }
        "ping" if !modern => Map::new(),
        "tools/list" => {
            let tools = server.tools(&caller).into_iter();
            let tools: Vec<Value> = tools.map(crate::Tool::into_json).collect();
            Map::from_iter([("tools".to_string(), tools.into())])
        }
        "tools/call" => call(server, caller, params).await?,
        _ => {
            let message = format!("Method not found: {method}");
            return Err(fault(404, -32601, message));
        }
    };
    if modern || discover {
        result.insert("resultType".into(), "complete".into());
        if method != "tools/call" {
            result.insert("ttlMs".into(), LIST_TTL_MS.into());
            result.insert("cacheScope".into(), "private".into());
        }
    }
    Ok(Value::Object(result))
}

fn introduce(server: &impl Server) -> Map<String, Value> {
    let info = server.info();
    let mut about = json!({"name": info.name, "version": info.version});
    if let Some(title) = info.title {
        about["title"] = title.into();
    }
    let mut result = Map::new();
    result.insert("serverInfo".into(), about);
    result.insert("capabilities".into(), json!({"tools": {}}));
    if let Some(instructions) = info.instructions {
        result.insert("instructions".into(), instructions.into());
    }
    result
}

async fn call<S: Server>(
    server: &Arc<S>,
    caller: Caller,
    params: &Value,
) -> Result<Map<String, Value>, Fault> {
    let invalid = |message: &str| fault(200, -32602, message);
    let name = params.get("name").and_then(Value::as_str);
    let name = name.ok_or_else(|| invalid("tools/call needs a tool name"))?;
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => return Err(invalid("arguments must be an object")),
    };
    if !server.tools(&caller).iter().any(|tool| tool.name == name) {
        return Err(invalid(&format!("Unknown tool: {name}")));
    }
    let call = Call {
        name: name.to_string(),
        arguments,
        caller,
    };
    let server = server.clone();
    // In its own task, so that a panic becomes an error too.
    let task = tokio::spawn(async move { server.call(call).await });
    let (result, is_error) = match task.await {
        Ok(Ok(result)) => (result, false),
        Ok(Err(error)) => {
            tracing::info!(tool = name, error, "a tool refused a call");
            (ToolResult::text(error), true)
        }
        Err(_) => {
            tracing::error!(tool = name, "a tool panicked");
            // It may have done something before that.
            return Err(fault(
                200,
                -32603,
                "The tool failed. Its effect is unknown.",
            ));
        }
    };
    let mut json = Map::new();
    json.insert("content".into(), result.content.into());
    json.insert("isError".into(), is_error.into());
    if let Some(structured) = result.structured {
        json.insert("structuredContent".into(), structured);
    }
    Ok(json)
}

/// The headers that repeat parts of the message must agree with it.
fn check_headers(headers: Headers<'_>, method: &str, params: &Value) -> Result<(), Fault> {
    let bad = |message| Err(fault(400, -32020, message));
    if headers.malformed {
        return bad("An MCP header is malformed");
    }
    let version = params.get("_meta").and_then(|meta| meta.get(VERSION));
    match (headers.version, version.and_then(Value::as_str)) {
        (None, Some(_)) => return bad("MCP-Protocol-Version is missing"),
        (Some(header), Some(body)) if header != body => {
            return bad("MCP-Protocol-Version doesn't match the message");
        }
        _ => {}
    }
    if headers.version != Some(MODERN) {
        return Ok(());
    }
    if headers.method != Some(method) {
        return bad("Mcp-Method is missing or doesn't match the message");
    }
    if method == "tools/call"
        && let Some(name) = params.get("name").and_then(Value::as_str)
        && !headers
            .name
            .is_some_and(|header| same_text(header, name.chars()))
    {
        return bad("Mcp-Name is missing or doesn't match the message");
    }
    Ok(())
}

/// Whether the request is of 2026-07-28.
fn modern(headers: Headers<'_>, params: &Value, discover: bool) -> Result<bool, Fault> {
    let missing = |name| {
        let message = format!("Missing or malformed request field: {name}");
        fault(400, -32602, message)
    };
    let meta = match params.get("_meta") {
        Some(meta) if !meta.is_object() => return Err(missing("_meta")),
        meta => meta,
    };
    let field = |name: &str| meta.and_then(|meta| meta.get(name));
    let version = match field(VERSION) {
        Some(version) => Some(version.as_str().ok_or_else(|| missing(VERSION))?),
        None if discover || headers.version == Some(MODERN) => return Err(missing(VERSION)),
        None => headers.version,
    };
    if let Some(version) = version
        && version != MODERN
        && !LEGACY.contains(&version)
    {
        let supported: Vec<&str> = [MODERN].iter().chain(LEGACY).copied().collect();
        return Err(Fault {
            data: Some(json!({"supported": supported, "requested": version})),
            ..fault(400, -32022, "Unsupported protocol version")
        });
    }
    let modern = version == Some(MODERN);
    if (modern || discover) && !field(CAPABILITIES).is_some_and(Value::is_object) {
        return Err(missing(CAPABILITIES));
    }
    Ok(modern)
}
