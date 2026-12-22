# mcp_rs

A small [Model Context Protocol](https://modelcontextprotocol.io) (MCP) server for
devices. An AI assistant can use it to read a sensor or switch a light. It runs on a
microcontroller by itself, or on a computer.

- `no_std`, no heap and no `unsafe`
- Streamable HTTP, and stdio on a computer
- MCP version 2026-07-28, and 2025-03-26 to 2025-11-25 for older clients
- Units, safety classes, approval of dangerous actions and dry runs, through
  [`mcp-device`](https://crates.io/crates/mcp-device)

**It hasn't been tested with real hardware yet.** It's only a server, and only for one
device with tools and a state. For clients, prompts or a general server, use the
official SDK, [`rmcp`](https://crates.io/crates/rmcp).

> **Version 0.2 is a new library.** It has nothing in common with 0.1, which was based
> on tokio. If you use that, stay on 0.1.

## Example

A relay, served on a computer over stdio:

```toml
[dependencies]
mcp_rs = { version = "0.2", features = ["std"] }
```

```rust,no_run
use std::fmt::Write;

use mcp_rs::host::{Host, serve_stdio};
use mcp_rs::mcp_device::device::{CallError, CallMeta, Device};
use mcp_rs::mcp_device::guard::Request;
use mcp_rs::mcp_device::validate::validate;
use mcp_rs::mcp_device::{
    ArgValue, Decision, Field, Guard, Outcome, Param, ParamKind, SafetyClass, Tool, desc,
};

const STATE: &[Field] = &[Field {
    name: "on",
    description: "Whether the relay is on.",
    kind: ParamKind::Bool,
}];

static TOOLS: [Tool; 2] = [
    // Clients can also read this one as a resource.
    Tool {
        output: STATE,
        ..Tool::observe("read_state", "Read the relay", "Whether the relay is on.")
    },
    Tool {
        params: &[Param {
            name: "on",
            description: "Whether it should be on.",
            kind: ParamKind::Bool,
            required: true,
        }],
        output: STATE,
        safety: SafetyClass::Actuate,
        ..Tool::observe("set_relay", "Switch the relay", "Turn the relay on or off.")
    },
];

struct Relay {
    on: bool,
    /// Remembers 8 requests, so that a repeated one doesn't act again.
    guard: Guard<8, 0>,
}

impl Device for Relay {
    fn tools(&self) -> &'static [Tool] {
        &TOOLS
    }

    fn info(&self) -> (&'static str, &'static str) {
        ("relay", "1.0.0")
    }

    fn call<'a>(
        &mut self,
        tool: &str,
        args: &mut dyn Iterator<Item = (&'a str, ArgValue<'a>)>,
        meta: CallMeta,
        out: &mut dyn Write,
    ) -> Result<Outcome, CallError> {
        let tool = desc::find(&TOOLS, tool).ok_or(CallError::UnknownTool)?;
        let args = validate(tool, args).map_err(CallError::Invalid)?;
        if meta.dry_run {
            return Err(CallError::DryRunUnsupported);
        }
        if let Some(on) = args.bool("on") {
            let request = Request {
                tool,
                now_ms: meta.now_ms,
                idempotency_key: meta.idempotency_key,
                args_digest: args.digest(),
                lease_ms: None,
                confirmed: meta.confirmed,
            };
            match self.guard.admit(&request) {
                decision @ Decision::Proceed { .. } => {
                    self.on = on; // Switch the real relay here.
                    self.guard.record(&request, decision, Outcome::Applied);
                }
                Decision::Replay(_) => {}
                refused => return Err(CallError::Policy(refused)),
            }
        }
        let _ = write!(out, "{{\"on\":{}}}", self.on);
        Ok(Outcome::Applied)
    }

    fn poll(&mut self, _now_ms: u64, _out: &mut dyn Write) -> Option<&'static str> {
        None // Nothing happens by itself.
    }
}

fn main() {
    let relay = Relay { on: false, guard: Guard::new() };
    serve_stdio(Host::new(relay), |_, _| {});
}
```

To use it in Claude Code:

```sh
claude mcp add relay -- /path/to/the/program
```

Over stdio, the device stops when the client leaves. For real hardware, use
`serve_http` or a microcontroller.

## Features

None are on by default.

| Feature | Adds |
|---|---|
| `std` | `host`, to serve a device from a computer over stdio or HTTP |
| `embassy-net` | `net`, to serve it from a microcontroller with [`embassy-net`](https://crates.io/crates/embassy-net) |
| `tls` | TLS 1.3 for `embassy-net`, with Mbed TLS. Needs a heap. On targets without a prebuilt library, such as computers, it also needs clang, cmake and ninja to build |

It needs Rust 1.85, or 1.91 with `embassy-net` or `tls`.

Every HTTP request needs a token. **Without `tls`, the token and everything else is sent
unencrypted,** so use that only on your own computer or behind something that encrypts.

With another network stack, `http` works on plain bytes. The repository has
[firmware for an ESP32-C6](https://github.com/EmilLindfors/mcp/tree/master/firmware/esp32c6-light)
with WiFi and TLS.
