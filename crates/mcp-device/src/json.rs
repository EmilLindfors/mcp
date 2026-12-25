//! MCP 2026-07-28 `tools/list` entries generated from [`Tool`] descriptions.
//!
//! Written through `core::fmt::Write`, with no allocation. A device can
//! render its list once at build time and serve it from flash; a gateway can
//! render it at runtime.
//!
//! What maps to standard MCP:
//! - parameters → `inputSchema` (JSON Schema, `additionalProperties: false`);
//! - output fields → `outputSchema`;
//! - [`SafetyClass`](crate::SafetyClass) and `idempotent` → `annotations`
//!   (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`).
//!
//! What goes in the extension block (`_meta["no.lindfors/device"]`): safety
//! class, units per parameter, lease policy, minimum interval, and whether
//! dry-run is supported.

use core::fmt::{self, Write};

use crate::EXTENSION_ID;
use crate::desc::{Event, Field, Param, ParamKind, Tool};
use crate::device::CallError;
use crate::guard::Decision;

/// Write one string as a JSON string literal.
pub fn string(w: &mut impl Write, s: &str) -> fmt::Result {
    w.write_char('"')?;
    Escaper(w).write_str(s)?;
    w.write_char('"')
}

/// Escapes JSON string content (no surrounding quotes).
pub struct Escaper<'w, W: Write>(pub &'w mut W);

impl<W: Write> Write for Escaper<'_, W> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            match c {
                '"' => self.0.write_str("\\\"")?,
                '\\' => self.0.write_str("\\\\")?,
                '\n' => self.0.write_str("\\n")?,
                '\r' => self.0.write_str("\\r")?,
                '\t' => self.0.write_str("\\t")?,
                c if (c as u32) < 0x20 => write!(self.0, "\\u{:04x}", c as u32)?,
                c => self.0.write_char(c)?,
            }
        }
        Ok(())
    }
}

fn kind_schema(w: &mut impl Write, kind: &ParamKind, description: &str) -> fmt::Result {
    w.write_char('{')?;
    match kind {
        ParamKind::Number { min, max, .. } => {
            write!(w, "\"type\":\"number\",\"minimum\":{min},\"maximum\":{max}")?
        }
        ParamKind::Integer { min, max, .. } => write!(
            w,
            "\"type\":\"integer\",\"minimum\":{min},\"maximum\":{max}"
        )?,
        ParamKind::Enum(variants) => {
            w.write_str("\"type\":\"string\",\"enum\":[")?;
            for (i, v) in variants.iter().enumerate() {
                if i > 0 {
                    w.write_char(',')?;
                }
                string(w, v)?;
            }
            w.write_char(']')?;
        }
        ParamKind::Bool => w.write_str("\"type\":\"boolean\"")?,
    }
    // Keep the unit visible to models that ignore _meta.
    w.write_str(",\"description\":\"")?;
    let mut e = Escaper(w);
    e.write_str(description)?;
    if let Some(u) = unit_of(kind) {
        e.write_str(" [unit: ")?;
        e.write_str(u)?;
        e.write_str("]")?;
    }
    w.write_str("\"}")
}

fn unit_of(kind: &ParamKind) -> Option<&'static str> {
    match kind {
        ParamKind::Number { unit, .. } => Some(unit.code()),
        ParamKind::Integer { unit: Some(u), .. } => Some(u.code()),
        _ => None,
    }
}

/// Schema of the optional `preview` member that a dry run adds to the output.
const PREVIEW_SCHEMA: &str = ",\"preview\":{\"type\":\"object\",\"description\":\"Only on a dry run: what the call would do. The other fields still describe the current state\",\"properties\":{\"admitted\":{\"type\":\"boolean\",\"description\":\"Whether the device would accept the call now\"},\"reason\":{\"type\":\"string\",\"description\":\"Why not, if not admitted\"},\"retry_after_ms\":{\"type\":\"integer\",\"minimum\":0,\"description\":\"When to try again, if deferred\"},\"would_set\":{\"type\":\"object\",\"description\":\"Predicted state, with the same field names as the current state\"}},\"required\":[\"admitted\",\"would_set\"]}";

/// Continue a JSON object with the `preview` member, up to and including the
/// opening brace of `would_set`. The caller writes the predicted fields and
/// closes with `}}`.
pub fn begin_preview(w: &mut impl Write, decision: Decision) -> fmt::Result {
    let admitted = matches!(decision, Decision::Proceed { .. });
    write!(w, ",\"preview\":{{\"admitted\":{admitted}")?;
    if !admitted {
        write!(w, ",\"reason\":\"{}\"", CallError::Policy(decision).code())?;
    }
    if let Decision::Deferred { retry_after_ms } = decision {
        write!(w, ",\"retry_after_ms\":{retry_after_ms}")?;
    }
    w.write_str(",\"would_set\":{")
}

fn object_schema<'a, I>(w: &mut impl Write, fields: I, input: bool, extra: &str) -> fmt::Result
where
    I: Iterator<Item = (&'a str, &'a ParamKind, &'a str, bool)> + Clone,
{
    w.write_str("{\"type\":\"object\",\"properties\":{")?;
    for (i, (name, kind, desc, _)) in fields.clone().enumerate() {
        if i > 0 {
            w.write_char(',')?;
        }
        string(w, name)?;
        w.write_char(':')?;
        kind_schema(w, kind, desc)?;
    }
    w.write_str(extra)?;
    w.write_str("},\"required\":[")?;
    let mut first = true;
    for (name, _, _, required) in fields {
        if required {
            if !first {
                w.write_char(',')?;
            }
            first = false;
            string(w, name)?;
        }
    }
    w.write_char(']')?;
    if input {
        w.write_str(",\"additionalProperties\":false")?;
    }
    w.write_char('}')
}

fn params(ps: &[Param]) -> impl Iterator<Item = (&str, &ParamKind, &str, bool)> + Clone {
    ps.iter()
        .map(|p| (p.name, &p.kind, p.description, p.required))
}

fn fields(fs: &[Field]) -> impl Iterator<Item = (&str, &ParamKind, &str, bool)> + Clone {
    fs.iter().map(|f| (f.name, &f.kind, f.description, true))
}

/// Write one MCP `Tool` object.
pub fn tool(w: &mut impl Write, t: &Tool) -> fmt::Result {
    w.write_str("{\"name\":")?;
    string(w, t.name)?;
    w.write_str(",\"title\":")?;
    string(w, t.title)?;
    w.write_str(",\"description\":")?;
    string(w, t.description)?;
    w.write_str(",\"inputSchema\":")?;
    object_schema(w, params(t.params), true, "")?;
    if !t.output.is_empty() {
        w.write_str(",\"outputSchema\":")?;
        let preview = if t.dry_run { PREVIEW_SCHEMA } else { "" };
        object_schema(w, fields(t.output), false, preview)?;
    }
    write!(
        w,
        ",\"annotations\":{{\"readOnlyHint\":{},\"destructiveHint\":{},\"idempotentHint\":{},\"openWorldHint\":true}}",
        t.safety.read_only(),
        t.safety.destructive(),
        t.idempotent
    )?;
    w.write_str(",\"_meta\":{")?;
    string(w, EXTENSION_ID)?;
    write!(
        w,
        ":{{\"safety\":\"{}\",\"dryRun\":{},\"minIntervalMs\":{}",
        t.safety.as_str(),
        t.dry_run,
        t.min_interval_ms
    )?;
    if let Some(l) = t.lease {
        write!(w, ",\"lease\":{{\"maxMs\":{}", l.max_ms)?;
        if let Some(d) = l.default_ms {
            write!(w, ",\"defaultMs\":{d}")?;
        }
        write!(w, ",\"required\":{}}}", l.required)?;
    }
    w.write_str(",\"units\":{")?;
    let mut first = true;
    for p in t.params {
        if let Some(u) = unit_of(&p.kind) {
            if !first {
                w.write_char(',')?;
            }
            first = false;
            string(w, p.name)?;
            w.write_char(':')?;
            string(w, u)?;
        }
    }
    w.write_str("}}}}")
}

/// Write one `EventType` object of the MCP extension for events, for a server that
/// clients poll.
pub fn event(w: &mut impl Write, e: &Event) -> fmt::Result {
    w.write_str("{\"name\":")?;
    string(w, e.name)?;
    w.write_str(",\"title\":")?;
    string(w, e.title)?;
    w.write_str(",\"description\":")?;
    string(w, e.description)?;
    w.write_str(",\"delivery\":[\"poll\"],\"inputSchema\":")?;
    object_schema(w, params(&[]), true, "")?;
    w.write_str(",\"payloadSchema\":")?;
    object_schema(w, fields(e.data), false, "")?;
    w.write_char('}')
}

/// Write a complete `tools/list` result (2026-07-28 shape, with the
/// `CacheableResult` fields). Tools are emitted in table order, which is
/// stable, as the spec asks.
pub fn tools_list_result(w: &mut impl Write, tools: &[Tool], ttl_ms: u64) -> fmt::Result {
    w.write_str("{\"resultType\":\"complete\",\"tools\":[")?;
    for (i, t) in tools.iter().enumerate() {
        if i > 0 {
            w.write_char(',')?;
        }
        tool(w, t)?;
    }
    write!(w, "],\"ttlMs\":{ttl_ms},\"cacheScope\":\"private\"}}")
}

/// `core::fmt::Write` over a byte buffer, for `no_std` callers.
pub struct SliceWriter<'b> {
    buf: &'b mut [u8],
    len: usize,
    overflow: bool,
}

impl<'b> SliceWriter<'b> {
    /// Wrap a buffer.
    pub fn new(buf: &'b mut [u8]) -> Self {
        SliceWriter {
            buf,
            len: 0,
            overflow: false,
        }
    }

    /// Return the complete text, or `None` if any write failed. Useful when
    /// the device cannot propagate formatting errors after actuation.
    pub fn finish(self) -> Option<&'b str> {
        if self.overflow {
            return None;
        }
        core::str::from_utf8(&self.buf[..self.len]).ok()
    }

    /// Bytes written so far.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl Write for SliceWriter<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let Some(dest) = self.buf[self.len..].get_mut(..s.len()) else {
            self.overflow = true;
            return Err(fmt::Error);
        };
        dest.copy_from_slice(s.as_bytes());
        self.len += s.len();
        Ok(())
    }
}
