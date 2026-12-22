//! Strict argument validation against a [`Tool`] description.
//!
//! Rejects rather than coerces. The Python DCP Bridge (pydcp 0.3.1) accepts
//! NaN, turns `"false"` into `true` and truncates `10.9` to `10`; each of
//! those is an error here.

use core::fmt::{self, Write};

use crate::desc::{Fnv, ParamKind, Tool};

/// Maximum parameters per tool (keeps [`Args`] fixed-size).
pub const MAX_PARAMS: usize = 16;

/// A raw argument value, as decoded from JSON or CBOR.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArgValue<'a> {
    /// A floating-point number.
    Number(f64),
    /// An integer.
    Int(i64),
    /// A boolean.
    Bool(bool),
    /// A string.
    Str(&'a str),
    /// `null`.
    Null,
}

#[cfg(feature = "dcp")]
impl<'a> From<dcp_wire::cbor::Value<'a>> for ArgValue<'a> {
    fn from(v: dcp_wire::cbor::Value<'a>) -> Self {
        use dcp_wire::cbor::Value;
        match v {
            Value::Int(i) => ArgValue::Int(i),
            Value::Float(f) => ArgValue::Number(f),
            Value::Bool(b) => ArgValue::Bool(b),
            Value::Str(s) => ArgValue::Str(s),
            Value::Null => ArgValue::Null,
        }
    }
}

/// Why a call was rejected before reaching the actuator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// An argument the tool does not declare.
    UnknownParam,
    /// The same argument given twice.
    Duplicate(&'static str),
    /// A required argument is missing.
    Missing(&'static str),
    /// Wrong JSON/CBOR type (including strings for numbers or booleans).
    Type(&'static str),
    /// NaN or infinity.
    NotFinite(&'static str),
    /// A float where an integer is required, with a fractional part.
    NotIntegral(&'static str),
    /// Outside the declared range.
    Range(&'static str),
    /// A string that is not one of the declared variants.
    UnknownVariant(&'static str),
    /// The argument can't be combined with another one given in the same call.
    Conflict(&'static str),
    /// The tool has more parameters than [`MAX_PARAMS`].
    TooManyParams,
}

impl Reject {
    /// The offending parameter, if known.
    pub const fn param(&self) -> Option<&'static str> {
        match *self {
            Reject::Duplicate(p)
            | Reject::Missing(p)
            | Reject::Type(p)
            | Reject::NotFinite(p)
            | Reject::NotIntegral(p)
            | Reject::Range(p)
            | Reject::UnknownVariant(p)
            | Reject::Conflict(p) => Some(p),
            Reject::UnknownParam | Reject::TooManyParams => None,
        }
    }

    /// Short machine-readable reason.
    pub const fn code(&self) -> &'static str {
        match self {
            Reject::UnknownParam => "unknown_param",
            Reject::Duplicate(_) => "duplicate",
            Reject::Missing(_) => "missing",
            Reject::Type(_) => "type",
            Reject::NotFinite(_) => "not_finite",
            Reject::NotIntegral(_) => "not_integral",
            Reject::Range(_) => "range",
            Reject::UnknownVariant(_) => "unknown_variant",
            Reject::Conflict(_) => "conflict",
            Reject::TooManyParams => "too_many_params",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Typed {
    Number(f64),
    Int(i64),
    Bool(bool),
    Variant(&'static str),
}

/// Validated, typed arguments for one call. Two are equal if they ask the same
/// tool for the same thing, however that was written.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Args<'t> {
    tool: &'t Tool,
    values: [Option<Typed>; MAX_PARAMS],
}

impl<'t> Args<'t> {
    /// The tool they are for.
    pub fn tool(&self) -> &'t Tool {
        self.tool
    }

    fn get(&self, name: &str) -> Option<Typed> {
        let (i, _) = self.tool.param(name)?;
        self.values[i]
    }

    /// A `Number` argument (`None` if absent).
    pub fn number(&self, name: &str) -> Option<f64> {
        match self.get(name)? {
            Typed::Number(f) => Some(f),
            _ => None,
        }
    }

    /// An `Integer` argument.
    pub fn int(&self, name: &str) -> Option<i64> {
        match self.get(name)? {
            Typed::Int(i) => Some(i),
            _ => None,
        }
    }

    /// A `Bool` argument.
    pub fn bool(&self, name: &str) -> Option<bool> {
        match self.get(name)? {
            Typed::Bool(b) => Some(b),
            _ => None,
        }
    }

    /// An `Enum` argument, as the tool's own `'static` variant string.
    pub fn variant(&self, name: &str) -> Option<&'static str> {
        match self.get(name)? {
            Typed::Variant(s) => Some(s),
            _ => None,
        }
    }

    /// Digest of the values, equal for equal calls however the arguments were
    /// ordered or written (`10` and `10.0`). Tells a retry from another call.
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::default();
        for (i, v) in self.values.iter().enumerate() {
            let Some(v) = v else { continue };
            h.bytes(&[i as u8]);
            match *v {
                // Adding 0.0 turns -0.0 into 0.0.
                Typed::Number(f) => h.bytes(&(f + 0.0).to_bits().to_be_bytes()),
                Typed::Int(i) => h.bytes(&i.to_be_bytes()),
                Typed::Bool(b) => h.bytes(&[u8::from(b)]),
                Typed::Variant(s) => {
                    h.bytes(s.as_bytes());
                    h.bytes(&[0xff]);
                }
            }
        }
        h.0
    }

    /// Write the values as a JSON object, in the order the tool declares them.
    pub fn write_json(&self, w: &mut impl Write) -> fmt::Result {
        w.write_char('{')?;
        let mut comma = "";
        for (param, value) in self.tool.params.iter().zip(&self.values) {
            let Some(value) = value else { continue };
            w.write_str(comma)?;
            comma = ",";
            crate::json::string(w, param.name)?;
            w.write_char(':')?;
            match *value {
                Typed::Number(f) => write!(w, "{f}")?,
                Typed::Int(i) => write!(w, "{i}")?,
                Typed::Bool(b) => write!(w, "{b}")?,
                Typed::Variant(s) => crate::json::string(w, s)?,
            }
        }
        w.write_char('}')
    }

    /// Whether the argument was supplied.
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
}

/// Validate `args` against `tool`.
pub fn validate<'t, 'a>(
    tool: &'t Tool,
    args: impl IntoIterator<Item = (&'a str, ArgValue<'a>)>,
) -> Result<Args<'t>, Reject> {
    if tool.params.len() > MAX_PARAMS {
        return Err(Reject::TooManyParams);
    }
    let mut values = [None; MAX_PARAMS];
    for (name, value) in args {
        let (i, p) = tool.param(name).ok_or(Reject::UnknownParam)?;
        if values[i].is_some() {
            return Err(Reject::Duplicate(p.name));
        }
        values[i] = Some(check(p.name, &p.kind, value)?);
    }
    for (i, p) in tool.params.iter().enumerate() {
        if p.required && values[i].is_none() {
            return Err(Reject::Missing(p.name));
        }
    }
    Ok(Args { tool, values })
}

fn check(name: &'static str, kind: &ParamKind, v: ArgValue<'_>) -> Result<Typed, Reject> {
    match (*kind, v) {
        (ParamKind::Number { min, max, .. }, ArgValue::Number(f)) => {
            if !f.is_finite() {
                return Err(Reject::NotFinite(name));
            }
            in_range(name, f >= min && f <= max).map(|()| Typed::Number(f))
        }
        (ParamKind::Number { min, max, .. }, ArgValue::Int(i)) => {
            let f = i as f64;
            if f as i64 != i {
                return Err(Reject::Range(name)); // not exactly representable
            }
            in_range(name, f >= min && f <= max).map(|()| Typed::Number(f))
        }
        (ParamKind::Integer { min, max, .. }, ArgValue::Int(i)) => {
            in_range(name, i >= min && i <= max).map(|()| Typed::Int(i))
        }
        (ParamKind::Integer { min, max, .. }, ArgValue::Number(f)) => {
            if !f.is_finite() {
                return Err(Reject::NotFinite(name));
            }
            // Accept 22.0 (JSON clients often send it) but never truncate 21.9.
            let i = f as i64;
            if i as f64 != f {
                return Err(Reject::NotIntegral(name));
            }
            in_range(name, i >= min && i <= max).map(|()| Typed::Int(i))
        }
        (ParamKind::Enum(variants), ArgValue::Str(s)) => variants
            .iter()
            .find(|v| **v == s)
            .map(|v| Typed::Variant(v))
            .ok_or(Reject::UnknownVariant(name)),
        (ParamKind::Bool, ArgValue::Bool(b)) => Ok(Typed::Bool(b)),
        _ => Err(Reject::Type(name)),
    }
}

fn in_range(name: &'static str, ok: bool) -> Result<(), Reject> {
    if ok { Ok(()) } else { Err(Reject::Range(name)) }
}
