//! What each request does.

use core::fmt::{self, Write};

use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::guard::Decision;
use mcp_device::json::SliceWriter;
use mcp_device::validate::{Args, validate};
use mcp_device::{ArgValue, EXTENSION_ID, Event, Outcome, ParamKind, Tool};

use crate::events::{Log, Wanted};
use crate::json::{Json, Text};
use crate::reply::{Body, Call, Done, Fault, Reply, Requested};
use crate::{LEGACY, MODERN, STATE_URI};

const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";

const QUESTIONS: usize = 4;
const ANSWER_WITHIN_MS: u64 = 5 * 60 * 1000;

/// Suggested time between two polls for events. Over HTTP, each needs a connection.
const POLL_MS: u32 = 1000;
const POLL_HTTP_MS: u32 = 5000;

/// An MCP server for one device.
pub struct Server<D> {
    device: D,
    random: fn(&mut [u8]),
    questions: [Option<Question>; QUESTIONS],
    unix_time: Option<fn() -> Option<u64>>,
    log: Log,
}

/// A question to a person that waits for an answer. It approves one action,
/// once.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Question {
    pub state: [u8; 16],
    pub args: Args<'static>,
    idempotency_key: Option<u64>,
    asked_ms: u64,
}

/// HTTP headers that repeat parts of the message. They must agree with it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Headers<'a> {
    /// `MCP-Protocol-Version`
    pub version: Option<&'a str>,
    /// `Mcp-Method`
    pub method: Option<&'a str>,
    /// `Mcp-Name`
    pub name: Option<&'a str>,
    /// One of them occurs twice or has characters that aren't allowed.
    pub malformed: bool,
}

#[derive(Clone, Copy)]
struct Era {
    modern: bool,
    /// The client can show a form to a person.
    can_ask: bool,
}

impl<D: Device> Server<D> {
    /// Serve `device`. `random` fills a buffer with bytes that nobody can
    /// guess. An approval is only as safe as they are.
    pub fn new(device: D, random: fn(&mut [u8])) -> Self {
        Self {
            device,
            random,
            questions: [None; QUESTIONS],
            unix_time: None,
            log: Log::new(),
        }
    }

    /// Offer the device's [`events`](Device::events) to clients. They need a date,
    /// so `unix_time` returns the seconds since 1970, or `None` as long as it's
    /// unknown. The device must be polled with [`poll`](Self::poll).
    pub fn with_clock(mut self, unix_time: fn() -> Option<u64>) -> Self {
        self.unix_time = Some(unix_time);
        self
    }

    /// Drive the device, as [`Device::poll`] does. That has to happen often, also
    /// when no request arrives. The latest events are kept for clients that ask for
    /// them.
    pub fn poll(&mut self, now_ms: u64, out: &mut dyn Write) -> Option<&'static str> {
        if self.events().is_empty() {
            return self.device.poll(now_ms, out);
        }
        let mut data = [0; 256];
        let mut tee = Tee {
            data: SliceWriter::new(&mut data),
            out,
        };
        let name = self.device.poll(now_ms, &mut tee)?;
        if self.device.events().iter().any(|event| event.name == name) {
            self.log.add(name, now_ms, tee.data.finish());
        }
        Some(name)
    }

    /// Those that are offered.
    fn events(&self) -> &'static [Event] {
        match self.unix_time {
            Some(_) => self.device.events(),
            None => &[],
        }
    }

    /// The device. To drive it, use [`poll`](Self::poll).
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    /// Handle one message. Returns `None` for a notification. `headers` are
    /// those of an HTTP request. `now_ms` is the device's clock, which never
    /// goes back.
    ///
    /// The device writes its state to `state`. If that's too small, or the
    /// state exceeds the limits in [`json`](crate::json), it is lost, and an
    /// action is reported as `delivery_unknown`. 1 KB is plenty for a simple
    /// device. A picture that goes with a result also has to fit.
    ///
    /// The reply doesn't borrow the server, so the device can be polled while
    /// a slow client receives it.
    pub fn handle<'a>(
        &mut self,
        message: &'a [u8],
        headers: Option<Headers<'a>>,
        now_ms: u64,
        state: &'a mut [u8],
    ) -> Option<Reply<'a>> {
        let mut reply = Reply {
            id: None,
            tools: self.device.tools(),
            events: self.events(),
            info: self.device.info(),
            modern: false,
            body: Body::Fault(Fault::NotJson),
        };
        let Some(message) = core::str::from_utf8(message)
            .ok()
            .and_then(|text| Json::parse(text).ok())
        else {
            return Some(reply);
        };
        let method = message.get("method").and_then(Json::as_text);
        let id = message.get("id");
        if id.is_none() && method.is_some() {
            return None;
        }
        reply.id = id.filter(is_id).map(Json::raw);
        reply.body = Body::Fault(Fault::InvalidRequest);
        let version = message.get("jsonrpc").and_then(Json::as_text);
        let (Some(method), Some(_), true) = (
            method,
            reply.id,
            version.is_some_and(|version| version == *"2.0"),
        ) else {
            return Some(reply);
        };
        let request = Request {
            method,
            params: message.get("params"),
            headers,
            now_ms,
        };
        match self.run(&request, &mut reply.modern, state) {
            Ok(body) => reply.body = body,
            Err(fault) => reply.body = Body::Fault(fault),
        }
        Some(reply)
    }

    fn run<'a>(
        &mut self,
        request: &Request<'a>,
        modern: &mut bool,
        state: &'a mut [u8],
    ) -> Result<Body<'a>, Fault<'a>> {
        request.check_headers()?;
        let method = request.method;
        if method == *"initialize" {
            let requested = request.text("protocolVersion");
            let version = LEGACY
                .iter()
                .find(|&&v| requested.is_some_and(|r| r == *v))
                .unwrap_or(&LEGACY[0]);
            return Ok(Body::Initialize { version });
        }
        let discover = method == *"server/discover";
        let era = request.era(discover)?;
        *modern = era.modern || discover;
        let state_tool = Reply::state_tool(self.device.tools());
        if discover {
            Ok(Body::Discover)
        } else if method == *"ping" && !era.modern {
            Ok(Body::Pong)
        } else if method == *"tools/list" {
            Ok(Body::Tools)
        } else if method == *"tools/call" {
            self.call(request, era, state)
        } else if method == *"resources/list" {
            Ok(Body::Resources)
        } else if method == *"resources/templates/list" && state_tool.is_some() {
            Ok(Body::Templates)
        } else if method == *"resources/read" {
            let uri = request
                .text("uri")
                .ok_or(Fault::Params("resources/read needs a URI"))?;
            match state_tool {
                Some(tool) if uri == *STATE_URI => self.read_state(tool, request.now_ms, state),
                _ => Err(Fault::UnknownResource(uri)),
            }
        } else if !era.modern || self.events().is_empty() {
            Err(Fault::NoMethod(method))
        } else if method == *"events/list" {
            Ok(Body::EventTypes)
        } else if method == *"events/poll" {
            self.read_events(request, state)
        } else if method == *"events/stream" {
            Err(Fault::Delivery("push"))
        } else if method == *"events/subscribe" {
            Err(Fault::Delivery("webhook"))
        } else {
            Err(Fault::NoMethod(method))
        }
    }

    fn read_events<'a>(
        &mut self,
        request: &Request<'a>,
        state: &'a mut [u8],
    ) -> Result<Body<'a>, Fault<'a>> {
        let name = request
            .text("name")
            .ok_or(Fault::Params("events/poll needs the name of an event"))?;
        let event = self.events().iter().find(|event| name == *event.name);
        let event = event.ok_or(Fault::UnknownEvent(name))?;
        let given = |name| request.param(name).filter(|value| !value.is_null());
        if given("arguments").is_some_and(|a| !a.is_object() || a.members().next().is_some()) {
            return Err(Fault::Params("Events take no arguments"));
        }
        let cursor = given("cursor").map(|c| c.as_text().ok_or(Fault::Params("Invalid cursor")));
        let number = |name, least| match given(name).map(Json::as_number) {
            None => Ok(None),
            Some(Some(ArgValue::Int(n))) if n >= least => Ok(Some(n.unsigned_abs())),
            Some(_) => Err(Fault::Params("maxEvents and maxAgeMs are whole numbers")),
        };
        let wanted = Wanted {
            name: event.name,
            cursor: cursor.transpose()?,
            max_events: number("maxEvents", 1)?.unwrap_or(u64::MAX),
            max_age_ms: number("maxAgeMs", 0)?,
        };
        let unix_time = self.unix_time.and_then(|now| now()).ok_or(Fault::NoDate)?;
        // "Nothing happened" would be wrong if the device can't tell.
        if let Some(tool) = Reply::state_tool(self.device.tools()) {
            self.read_state(tool, request.now_ms, &mut *state)
                .map_err(|_| Fault::NoState)?;
        }
        let page = self
            .log
            .read(&wanted, request.now_ms, unix_time, self.random, state)
            .ok_or(Fault::NoState)?;
        let wait_ms = match request.headers {
            Some(_) => POLL_HTTP_MS,
            None => POLL_MS,
        };
        Ok(Body::Events { page, wait_ms })
    }

    fn read_state<'a>(
        &mut self,
        tool: &Tool,
        now_ms: u64,
        state: &'a mut [u8],
    ) -> Result<Body<'a>, Fault<'a>> {
        let meta = CallMeta {
            now_ms,
            ..CallMeta::default()
        };
        // Never an old state: either the device answers now, or this fails.
        let args = &mut core::iter::empty();
        match act(&mut self.device, state, tool, args, meta) {
            Ok(Done {
                outcome: Outcome::Applied | Outcome::Verified,
                state,
                ..
            }) => Ok(Body::State(state)),
            _ => Err(Fault::NoState),
        }
    }

    fn call<'a>(
        &mut self,
        request: &Request<'a>,
        era: Era,
        state: &'a mut [u8],
    ) -> Result<Body<'a>, Fault<'a>> {
        let name = request
            .text("name")
            .ok_or(Fault::Params("tools/call needs a tool name"))?;
        let arguments = request.param("arguments");
        if arguments.is_some_and(|a| !a.is_object()) {
            return Err(Fault::Params("arguments must be an object"));
        }
        let mut meta = request.controls()?;
        let tool = self
            .device
            .tools()
            .iter()
            .find(|tool| name == *tool.name)
            .ok_or(Fault::UnknownTool(name))?;
        let call = Call {
            tool,
            dry_run: meta.dry_run,
        };
        let mut args = arguments
            .into_iter()
            .flat_map(Json::members)
            .map(|(name, value)| argument(tool, name, value));

        let mut question = None;
        if tool.safety.requires_confirmation() && era.can_ask && !meta.dry_run {
            let args = match validate(tool, args.clone()) {
                Ok(args) => args,
                Err(reject) => {
                    let error = CallError::Invalid(reject);
                    return Ok(Body::Refused { call, error });
                }
            };
            let answer = request
                .param("inputResponses")
                .and_then(|responses| responses.get("confirm"))
                .filter(|answer| !answer.is_null());
            // Without an answer, the person is asked again.
            if let Some(answer) = answer {
                let asked = self.take(
                    request.text("requestState"),
                    &args,
                    meta.idempotency_key,
                    request.now_ms,
                );
                let accepted = answer
                    .get("action")
                    .and_then(Json::as_text)
                    .is_some_and(|action| action == *"accept")
                    && answer
                        .get("content")
                        .and_then(|content| content.get("approve"))
                        .and_then(Json::as_bool)
                        == Some(true);
                // A "no" counts even if the question has expired.
                if !accepted {
                    return Ok(Body::Declined { call });
                }
                meta.confirmed = asked;
            }
            question = Some(args);
        }

        match (
            act(&mut self.device, state, tool, &mut args, meta),
            question,
        ) {
            (Ok(done), _) => Ok(Body::Done { call, done }),
            (Err(CallError::Policy(Decision::NeedsConfirmation)), Some(args)) => {
                let question = Question {
                    state: [0; 16],
                    args,
                    idempotency_key: meta.idempotency_key,
                    asked_ms: request.now_ms,
                };
                Ok(Body::Ask(self.ask(question)))
            }
            (Err(error), _) => Ok(Body::Refused { call, error }),
        }
    }

    /// Remember a question in place of the oldest one, and identify it.
    fn ask(&mut self, mut question: Question) -> Question {
        (self.random)(&mut question.state);
        let slot = self
            .questions
            .iter_mut()
            .min_by_key(|slot| slot.as_ref().map(|question| question.asked_ms));
        if let Some(slot) = slot {
            *slot = Some(question);
        }
        question
    }

    /// Whether this question was asked about this action and is still open. If
    /// so, it's used up.
    fn take(
        &mut self,
        state: Option<Text<'_>>,
        args: &Args<'static>,
        idempotency_key: Option<u64>,
        now_ms: u64,
    ) -> bool {
        let Some(state) = state.and_then(from_hex) else {
            return false;
        };
        let found = self.questions.iter_mut().find(|slot| {
            slot.as_ref().is_some_and(|question| {
                question.state == state
                    && question.args == *args
                    && question.idempotency_key == idempotency_key
                    && now_ms.saturating_sub(question.asked_ms) < ANSWER_WITHIN_MS
            })
        });
        found.and_then(Option::take).is_some()
    }
}

/// Keeps what the device writes, and passes it on. The device never notices that
/// either is full.
struct Tee<'a> {
    data: SliceWriter<'a>,
    out: &'a mut dyn Write,
}

impl Write for Tee<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let _ = self.data.write_str(s);
        let _ = self.out.write_str(s);
        Ok(())
    }
}

/// Run a tool and return what the device wrote.
fn act<'s, 'a, D: Device>(
    device: &mut D,
    buf: &'s mut [u8],
    tool: &Tool,
    args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
    meta: CallMeta,
) -> Result<Done<'s>, CallError> {
    let mut out = SliceWriter::new(buf);
    let outcome = device.call(tool.name, args, meta, &mut out)?;
    // It may have acted, but without its state there is nothing to vouch for.
    let state = out.finish().ok_or(CallError::UnknownDelivery)?.len();
    let (state, rest) = buf.split_at_mut(state);
    let state = core::str::from_utf8(state)
        .ok()
        .filter(|text| Json::parse(text).is_ok_and(Json::is_object))
        .ok_or(CallError::UnknownDelivery)?;
    let (jpeg, rest) = copy(device.jpeg(), rest)?;
    let (previous, _) = copy(device.previous_jpeg(), rest)?;
    Ok(Done {
        outcome,
        state,
        jpeg,
        previous,
    })
}

/// Copy a picture to the start of `buf`. Also returns the rest of it.
fn copy<'s>(
    jpeg: Option<&[u8]>,
    buf: &'s mut [u8],
) -> Result<(Option<&'s [u8]>, &'s mut [u8]), CallError> {
    let Some(jpeg) = jpeg else {
        return Ok((None, buf));
    };
    let (copy, rest) = buf
        .split_at_mut_checked(jpeg.len())
        .ok_or(CallError::UnknownDelivery)?;
    copy.copy_from_slice(jpeg);
    Ok((Some(copy), rest))
}

/// The device refuses `null` for every parameter, as it must an array or an
/// object. Names and strings with escapes are matched to those the tool
/// declares. If there is no match, the raw text isn't one of them either.
fn argument<'a>(tool: &'static Tool, name: Text<'a>, value: Json<'a>) -> (&'a str, ArgValue<'a>) {
    let param = tool.params.iter().find(|param| name == *param.name);
    let value = if let Some(text) = value.as_text() {
        let variants: &[&'static str] = match param {
            Some(param) => match param.kind {
                ParamKind::Enum(variants) => variants,
                _ => &[],
            },
            None => &[],
        };
        let known = variants.iter().find(|&&variant| text == *variant);
        ArgValue::Str(known.copied().unwrap_or(text.raw()))
    } else if let Some(flag) = value.as_bool() {
        ArgValue::Bool(flag)
    } else {
        value.as_number().unwrap_or(ArgValue::Null)
    };
    (param.map_or(name.raw(), |param| param.name), value)
}

/// A string or an integer.
fn is_id(id: &Json<'_>) -> bool {
    id.as_text().is_some() || matches!(id.as_number(), Some(ArgValue::Int(_)))
}

fn from_hex(text: Text<'_>) -> Option<[u8; 16]> {
    let text = text.raw();
    if text.len() != 32 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0; 16];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(bytes)
}

struct Request<'a> {
    method: Text<'a>,
    params: Option<Json<'a>>,
    headers: Option<Headers<'a>>,
    now_ms: u64,
}

impl<'a> Request<'a> {
    fn param(&self, name: &str) -> Option<Json<'a>> {
        self.params?.get(name)
    }

    fn text(&self, name: &str) -> Option<Text<'a>> {
        self.param(name)?.as_text()
    }

    fn check_headers(&self) -> Result<(), Fault<'a>> {
        let Some(headers) = self.headers else {
            return Ok(());
        };
        if headers.malformed {
            return Err(Fault::Header("An MCP header is malformed"));
        }
        let version = self
            .param("_meta")
            .and_then(|meta| meta.get(VERSION))
            .and_then(Json::as_text);
        match (headers.version, version) {
            (None, Some(_)) => return Err(Fault::Header("MCP-Protocol-Version is missing")),
            (Some(header), Some(body)) if body != *header => {
                return Err(Fault::Header(
                    "MCP-Protocol-Version doesn't match the message",
                ));
            }
            _ => {}
        }
        if headers.version != Some(MODERN) {
            return Ok(());
        }
        if !headers.method.is_some_and(|method| self.method == *method) {
            return Err(Fault::Header(
                "Mcp-Method is missing or doesn't match the message",
            ));
        }
        let name = if self.method == *"tools/call" || self.method == *"events/poll" {
            self.text("name")
        } else if self.method == *"resources/read" {
            self.text("uri")
        } else {
            return Ok(());
        };
        match (headers.name, name) {
            // The message is refused for this later.
            (_, None) => Ok(()),
            (Some(header), Some(name)) if crate::http::same(header, name) => Ok(()),
            _ => Err(Fault::Header(
                "Mcp-Name is missing or doesn't match the message",
            )),
        }
    }

    /// The version and capabilities that the request declares.
    fn era(&self, discover: bool) -> Result<Era, Fault<'a>> {
        let meta = match self.param("_meta") {
            Some(meta) if !meta.is_object() => return Err(Fault::Metadata("_meta")),
            meta => meta,
        };
        let field = |name: &str| meta.and_then(|meta| meta.get(name));
        let header = self.headers.and_then(|headers| headers.version);
        let version = match field(VERSION) {
            Some(version) => {
                let version = version.as_text().ok_or(Fault::Metadata(VERSION))?;
                if !supported(|v| version == *v) {
                    return Err(Fault::Version(Requested::Body(version)));
                }
                Some(version)
            }
            None => match header {
                Some(header) if !supported(|v| header == v) => {
                    return Err(Fault::Version(Requested::Header(header)));
                }
                Some(MODERN) => return Err(Fault::Metadata(VERSION)),
                _ if discover => return Err(Fault::Metadata(VERSION)),
                _ => None,
            },
        };
        let modern = version.is_some_and(|version| version == *MODERN);
        if !modern && !discover {
            return Ok(Era {
                modern,
                can_ask: false,
            });
        }
        // Optional, but well-formed if present.
        if let Some(client) = field(CLIENT) {
            for name in ["name", "version"] {
                client
                    .get(name)
                    .and_then(Json::as_text)
                    .ok_or(Fault::Metadata(CLIENT))?;
            }
        }
        let capabilities = field(CAPABILITIES)
            .filter(|capabilities| capabilities.is_object())
            .ok_or(Fault::Metadata(CAPABILITIES))?;
        let can_ask = match capabilities.get("elicitation") {
            None => false,
            Some(modes) => {
                let (form, url) = (modes.get("form"), modes.get("url"));
                let malformed = |mode: Option<Json>| mode.is_some_and(|mode| !mode.is_object());
                if !modes.is_object() || malformed(form) || malformed(url) {
                    return Err(Fault::Metadata(CAPABILITIES));
                }
                // An empty declaration means forms.
                form.is_some() || url.is_none()
            }
        };
        Ok(Era {
            modern,
            can_ask: modern && can_ask,
        })
    }

    /// The extension's request controls. An unknown or malformed one is
    /// refused, since a misspelled `dryRun` must not become a live action.
    fn controls(&self) -> Result<CallMeta, Fault<'a>> {
        let mut meta = CallMeta {
            now_ms: self.now_ms,
            ..CallMeta::default()
        };
        let Some(controls) = self.param("_meta").and_then(|m| m.get(EXTENSION_ID)) else {
            return Ok(meta);
        };
        if !controls.is_object() {
            return Err(Fault::Params("no.lindfors/device must be an object"));
        }
        for (name, value) in controls.members() {
            if name == *"dryRun" {
                meta.dry_run = value.as_bool().ok_or(Fault::Control(name))?;
            } else if name == *"idempotencyKey" {
                let key = value.as_text().filter(|key| !key.raw().is_empty());
                meta.idempotency_key = Some(hash(key.ok_or(Fault::Control(name))?));
            } else {
                return Err(Fault::Control(name));
            }
        }
        // A preview is not an action, so there is nothing to identify.
        if meta.dry_run && meta.idempotency_key.is_some() {
            return Err(Fault::Params(
                "no.lindfors/device: dryRun and idempotencyKey exclude each other",
            ));
        }
        Ok(meta)
    }
}

fn supported(is: impl Fn(&str) -> bool) -> bool {
    is(MODERN) || LEGACY.iter().any(|version| is(version))
}

/// Of the key it stands for, so that escapes make no difference.
fn hash(key: Text<'_>) -> u64 {
    let mut hash = mcp_device::Fnv::default();
    for c in key.chars() {
        hash.bytes(c.encode_utf8(&mut [0; 4]).as_bytes());
    }
    hash.finish()
}
