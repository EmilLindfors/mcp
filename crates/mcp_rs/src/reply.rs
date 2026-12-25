//! Replies, which are written only when they're sent.

use core::fmt::{self, Display, Formatter, Write};

use mcp_device::device::CallError;
use mcp_device::guard::Decision;
use mcp_device::json::{self, Escaper};
use mcp_device::{EXTENSION_ID, Event, Outcome, Tool};

use crate::events::Page;
use crate::json::Text;
use crate::server::Question;
use crate::{EVENTS_ID, LEGACY, MODERN, STATE_URI};

const LIST_TTL_MS: u64 = 3_600_000;

/// The answer to one request. [`Display`] writes it as JSON-RPC.
#[derive(Debug, Clone)]
pub struct Reply<'a> {
    /// The ID as the client wrote it. Absent if it couldn't be read.
    pub(crate) id: Option<&'a str>,
    pub(crate) tools: &'static [Tool],
    pub(crate) events: &'static [Event],
    pub(crate) info: (&'static str, &'static str),
    pub(crate) modern: bool,
    pub(crate) body: Body<'a>,
}

#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "there is no heap, and borrowing the question would lock the server"
)]
pub(crate) enum Body<'a> {
    Fault(Fault<'a>),
    Initialize { version: &'static str },
    Discover,
    Pong,
    Resources,
    Templates,
    Tools,
    EventTypes,
    Events { page: Page<'a>, wait_ms: u32 },
    State(&'a str),
    Done { call: Call, done: Done<'a> },
    Refused { call: Call, error: CallError },
    Declined { call: Call },
    Ask(Question),
}

/// What the device said about a call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Done<'a> {
    pub outcome: Outcome,
    pub state: &'a str,
    pub jpeg: Option<&'a [u8]>,
    pub previous: Option<&'a [u8]>,
}

/// What a result says about its call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Call {
    pub tool: &'static Tool,
    pub dry_run: bool,
}

/// A JSON-RPC error.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Fault<'a> {
    NotJson,
    InvalidRequest,
    NoMethod(Text<'a>),
    /// Required request metadata is missing or malformed.
    Metadata(&'static str),
    Params(&'static str),
    Control(Text<'a>),
    UnknownTool(Text<'a>),
    UnknownResource(Text<'a>),
    UnknownEvent(Text<'a>),
    /// A way to deliver events that isn't supported.
    Delivery(&'static str),
    Version(Requested<'a>),
    Header(&'static str),
    NoState,
    NoDate,
}

/// A version, from the message or from an HTTP header.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Requested<'a> {
    Body(Text<'a>),
    Header(&'a str),
}

impl Fault<'_> {
    fn code(&self, modern: bool) -> i32 {
        match self {
            Fault::NotJson => -32700,
            Fault::InvalidRequest => -32600,
            Fault::NoMethod(_) => -32601,
            Fault::UnknownResource(_) if !modern => -32002,
            Fault::Metadata(_)
            | Fault::Params(_)
            | Fault::Control(_)
            | Fault::UnknownTool(_)
            | Fault::UnknownResource(_) => -32602,
            Fault::NoState | Fault::NoDate => -32603,
            Fault::Header(_) => -32020,
            Fault::Version(_) => -32022,
            Fault::UnknownEvent(_) => -32023,
            Fault::Delivery(_) => -32026,
        }
    }

    fn write_message(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Fault::NotJson => f.write_str(
                "Parse error, a name occurs twice in an object, or the message is too complex",
            ),
            Fault::InvalidRequest => f.write_str("Invalid request"),
            Fault::NoMethod(name) => write!(f, "Method not found: {}", name.raw()),
            Fault::Metadata(field) => write!(f, "Missing or malformed request field: {field}"),
            Fault::Params(text) | Fault::Header(text) => f.write_str(text),
            Fault::Control(name) => write!(f, "Invalid {EXTENSION_ID} control: {}", name.raw()),
            Fault::UnknownTool(name) => write!(f, "Unknown tool: {}", name.raw()),
            Fault::UnknownResource(_) => f.write_str("Resource not found"),
            Fault::Version(_) => f.write_str("Unsupported protocol version"),
            Fault::UnknownEvent(name) => write!(f, "Unknown event: {}", name.raw()),
            Fault::Delivery(_) => f.write_str("Events can only be polled"),
            Fault::NoState => f.write_str("Device state unavailable"),
            Fault::NoDate => f.write_str("The date isn't known yet"),
        }
    }
}

impl Reply<'_> {
    /// The HTTP status that goes with this reply.
    pub fn status(&self) -> u16 {
        match &self.body {
            Body::Fault(
                Fault::NotJson
                | Fault::InvalidRequest
                | Fault::Metadata(_)
                | Fault::Version(_)
                | Fault::Header(_),
            ) => 400,
            Body::Fault(Fault::NoMethod(_)) => 404,
            _ => 200,
        }
    }

    pub(crate) fn state_tool(tools: &'static [Tool]) -> Option<&'static Tool> {
        mcp_device::desc::find(tools, "read_state")
            .filter(|t| t.safety.read_only() && t.params.is_empty())
    }

    fn write_fault(&self, f: &mut Formatter<'_>, fault: &Fault<'_>) -> fmt::Result {
        write!(f, "{{\"code\":{},\"message\":\"", fault.code(self.modern))?;
        fault.write_message(f)?;
        f.write_char('"')?;
        match fault {
            Fault::UnknownResource(uri) => write!(f, ",\"data\":{{\"uri\":\"{}\"}}", uri.raw())?,
            Fault::UnknownEvent(_) => f.write_str(",\"data\":{\"kind\":\"event\"}")?,
            Fault::Delivery(mode) => write!(
                f,
                ",\"data\":{{\"feature\":\"deliveryMode\",\"value\":\"{mode}\"}}"
            )?,
            Fault::Version(requested) => {
                f.write_str(",\"data\":{\"supported\":")?;
                write_versions(f)?;
                f.write_str(",\"requested\":")?;
                match requested {
                    Requested::Body(text) => write!(f, "\"{}\"", text.raw())?,
                    Requested::Header(text) => json::string(f, text)?,
                }
                f.write_char('}')?;
            }
            _ => {}
        }
        f.write_char('}')
    }

    fn write_info(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let (name, version) = self.info;
        f.write_str("{\"name\":")?;
        json::string(f, name)?;
        f.write_str(",\"version\":")?;
        json::string(f, version)?;
        f.write_char('}')
    }

    fn write_instructions(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(",\"instructions\":\"Tools for the physical device '")?;
        Escaper(f).write_str(self.info.0)?;
        f.write_str(
            "'. Results report an outcome (verified, applied, unknown, mismatch, deferred) and \
             whether state was commanded or measured; read state back before assuming a change \
             took effect.\"",
        )
    }

    fn write_capabilities(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let state = Self::state_tool(self.tools).is_some();
        f.write_str(",\"capabilities\":{\"tools\":{}")?;
        if state {
            f.write_str(",\"resources\":{}")?;
        }
        if self.modern {
            write!(f, ",\"extensions\":{{\"{EXTENSION_ID}\":{{")?;
            if state {
                write!(f, "\"stateResource\":\"{STATE_URI}\"")?;
            }
            f.write_char('}')?;
            if !self.events.is_empty() {
                write!(f, ",\"{EVENTS_ID}\":{{}}")?;
            }
            f.write_char('}')?;
        }
        f.write_char('}')
    }

    /// Fields that 2026-07-28 adds to every result, and to those that can be
    /// cached. The result has at least one member before them.
    fn write_common(&self, f: &mut Formatter<'_>, ttl_ms: Option<u64>) -> fmt::Result {
        if !self.modern {
            return Ok(());
        }
        f.write_str(",\"resultType\":\"complete\"")?;
        match ttl_ms {
            Some(ttl) => write!(f, ",\"ttlMs\":{ttl},\"cacheScope\":\"private\""),
            None => Ok(()),
        }
    }

    fn write_result(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match &self.body {
            Body::Fault(_) => Ok(()),
            Body::Pong => f.write_str("{}"),
            Body::Initialize { version } => {
                write!(f, "{{\"protocolVersion\":\"{version}\",\"serverInfo\":")?;
                self.write_info(f)?;
                self.write_capabilities(f)?;
                self.write_instructions(f)?;
                f.write_char('}')
            }
            Body::Discover => {
                f.write_str("{\"supportedVersions\":")?;
                write_versions(f)?;
                self.write_capabilities(f)?;
                self.write_instructions(f)?;
                f.write_str(",\"_meta\":{\"io.modelcontextprotocol/serverInfo\":")?;
                self.write_info(f)?;
                f.write_char('}')?;
                self.write_common(f, Some(LIST_TTL_MS))?;
                f.write_char('}')
            }
            Body::Tools => {
                f.write_str("{\"tools\":[")?;
                for (i, tool) in self.tools.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    json::tool(f, tool)?;
                }
                f.write_char(']')?;
                self.write_common(f, Some(LIST_TTL_MS))?;
                f.write_char('}')
            }
            Body::EventTypes => {
                f.write_str("{\"events\":[")?;
                for (i, event) in self.events.iter().enumerate() {
                    if i > 0 {
                        f.write_char(',')?;
                    }
                    json::event(f, event)?;
                }
                f.write_char(']')?;
                self.write_common(f, None)?;
                f.write_char('}')
            }
            Body::Events { page, wait_ms } => {
                write!(
                    f,
                    "{{\"events\":[{}],\"cursor\":\"{}\",\"truncated\":{},\"hasMore\":{},\"nextPollMs\":{wait_ms}",
                    page.events, page.cursor, page.truncated, page.more
                )?;
                self.write_common(f, None)?;
                f.write_char('}')
            }
            Body::Resources => {
                f.write_str("{\"resources\":[")?;
                if let Some(tool) = Self::state_tool(self.tools) {
                    write!(f, "{{\"uri\":\"{STATE_URI}\",\"name\":")?;
                    json::string(f, tool.name)?;
                    f.write_str(",\"title\":")?;
                    json::string(f, tool.title)?;
                    f.write_str(",\"description\":")?;
                    json::string(f, tool.description)?;
                    f.write_str(",\"mimeType\":\"application/json\"}")?;
                }
                f.write_char(']')?;
                self.write_common(f, Some(LIST_TTL_MS))?;
                f.write_char('}')
            }
            Body::Templates => {
                f.write_str("{\"resourceTemplates\":[]")?;
                self.write_common(f, Some(LIST_TTL_MS))?;
                f.write_char('}')
            }
            Body::State(state) => {
                write!(
                    f,
                    "{{\"contents\":[{{\"uri\":\"{STATE_URI}\",\"mimeType\":\"application/json\",\"text\":"
                )?;
                json::string(f, state)?;
                f.write_str("}]")?;
                self.write_common(f, Some(0))?;
                f.write_char('}')
            }
            Body::Done { call, done } => {
                let Done {
                    outcome,
                    state,
                    jpeg,
                    previous,
                } = done;
                f.write_str("{\"content\":[{\"type\":\"text\",\"text\":")?;
                json::string(f, state)?;
                f.write_char('}')?;
                if let Some(jpeg) = jpeg {
                    write_image(f, jpeg)?;
                }
                if let Some(previous) = previous {
                    // Otherwise a model could mix them up.
                    f.write_str(",{\"type\":\"text\",\"text\":\"The previous picture:\"}")?;
                    write_image(f, previous)?;
                }
                write!(
                    f,
                    "],\"structuredContent\":{state},\"isError\":{}",
                    outcome.is_error()
                )?;
                self.write_effect(f, *call, outcome.as_str(), None, None)
            }
            Body::Declined { call } => {
                write_error_text(f, format_args!("Action was not approved."))?;
                self.write_effect(f, *call, "rejected", Some("confirmation_declined"), None)
            }
            Body::Refused { call, error } => self.write_refusal(f, *call, error),
            Body::Ask(question) => write_question(f, question),
        }
    }

    fn write_refusal(&self, f: &mut Formatter<'_>, call: Call, error: &CallError) -> fmt::Result {
        let code = error.code();
        let mut retry = None;
        match error {
            CallError::Invalid(reject) => match reject.param() {
                Some(param) => write_error_text(f, format_args!("rejected: {code} ({param})")),
                None => write_error_text(f, format_args!("rejected: {code}")),
            },
            CallError::Policy(Decision::Deferred { retry_after_ms }) => {
                retry = Some(*retry_after_ms);
                write_error_text(
                    f,
                    format_args!("deferred: try again in {retry_after_ms} ms"),
                )
            }
            CallError::Policy(Decision::NeedsConfirmation) => write_error_text(
                f,
                format_args!(
                    "'{}' requires a person to confirm each call, and this client can't ask \
                     (no elicitation support).",
                    call.tool.name
                ),
            ),
            CallError::UnknownDelivery => write_error_text(
                f,
                format_args!(
                    "No conclusive reply from the device. Read the state before trying again, \
                     and reuse the same idempotency key if you retry."
                ),
            ),
            _ => write_error_text(f, format_args!("{code}")),
        }?;
        self.write_effect(f, call, error.outcome().as_str(), Some(code), retry)
    }

    /// End a tool result with the extension's metadata.
    fn write_effect(
        &self,
        f: &mut Formatter<'_>,
        call: Call,
        outcome: &str,
        reason: Option<&str>,
        retry_after_ms: Option<u32>,
    ) -> fmt::Result {
        write!(f, ",\"_meta\":{{\"{EXTENSION_ID}\":{{")?;
        // A preview or a read has no effect, whatever went wrong.
        let mut comma = ",";
        if call.dry_run {
            f.write_str("\"dryRun\":true")?;
        } else if !call.tool.safety.read_only() {
            write!(f, "\"outcome\":\"{outcome}\"")?;
        } else {
            comma = "";
        }
        if let Some(reason) = reason {
            write!(f, "{comma}\"reason\":\"{reason}\"")?;
        }
        if let Some(ms) = retry_after_ms {
            write!(f, ",\"retryAfterMs\":{ms}")?;
        }
        f.write_str("}}")?;
        self.write_common(f, None)?;
        f.write_char('}')
    }
}

fn write_image(f: &mut Formatter<'_>, jpeg: &[u8]) -> fmt::Result {
    f.write_str(",{\"type\":\"image\",\"mimeType\":\"image/jpeg\",\"data\":\"")?;
    write_base64(f, jpeg)?;
    f.write_str("\"}")
}

fn write_base64(f: &mut Formatter<'_>, data: &[u8]) -> fmt::Result {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    // Many at once, since each write costs time.
    for data in data.chunks(48) {
        let mut text = [b'='; 64];
        for (bytes, text) in data.chunks(3).zip(text.chunks_mut(4)) {
            let byte = |i: usize| u32::from(bytes.get(i).copied().unwrap_or(0));
            let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
            for (i, digit) in text.iter_mut().take(bytes.len() + 1).enumerate() {
                *digit = DIGITS[(bits >> (18 - 6 * i)) as usize & 63];
            }
        }
        let len = data.len().div_ceil(3) * 4;
        f.write_str(core::str::from_utf8(&text[..len]).map_err(|_| fmt::Error)?)?;
    }
    Ok(())
}

fn write_question(f: &mut Formatter<'_>, question: &Question) -> fmt::Result {
    let tool = question.args.tool();
    f.write_str(
        "{\"resultType\":\"input_required\",\"inputRequests\":{\"confirm\":{\
             \"method\":\"elicitation/create\",\"params\":{\"mode\":\"form\",\"message\":\"",
    )?;
    let mut text = Escaper(f);
    write!(
        text,
        "{} Allow '{}' once with arguments ",
        tool.description, tool.name
    )?;
    question.args.write_json(&mut text)?;
    f.write_str(
        "?\",\"requestedSchema\":{\"type\":\"object\",\"properties\":{\"approve\":{\
             \"type\":\"boolean\",\"title\":\"Allow ",
    )?;
    Escaper(f).write_str(tool.name)?;
    f.write_str("\"}},\"required\":[\"approve\"]}}}},\"requestState\":\"")?;
    for byte in question.state {
        write!(f, "{byte:02x}")?;
    }
    f.write_str("\"}")
}

/// Start a tool result that is an error.
fn write_error_text(f: &mut Formatter<'_>, text: fmt::Arguments<'_>) -> fmt::Result {
    f.write_str("{\"content\":[{\"type\":\"text\",\"text\":\"")?;
    Escaper(f).write_fmt(text)?;
    f.write_str("\"}],\"isError\":true")
}

fn write_versions(f: &mut Formatter<'_>) -> fmt::Result {
    write!(f, "[\"{MODERN}\"")?;
    for version in LEGACY {
        write!(f, ",\"{version}\"")?;
    }
    f.write_char(']')
}

impl Display for Reply<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("{\"jsonrpc\":\"2.0\"")?;
        if let Some(id) = self.id {
            write!(f, ",\"id\":{id}")?;
        }
        if let Body::Fault(fault) = &self.body {
            f.write_str(",\"error\":")?;
            self.write_fault(f, fault)?;
        } else {
            f.write_str(",\"result\":")?;
            self.write_result(f)?;
        }
        f.write_char('}')
    }
}
