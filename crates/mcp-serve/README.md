# mcp-serve

A small [Model Context Protocol](https://modelcontextprotocol.io) (MCP) server for
tools on a computer. It's for private servers that a few agents use, where the
official SDK, [`rmcp`](https://crates.io/crates/rmcp), is more than you need.

It covers tools, Streamable HTTP, fixed tokens and OAuth. It speaks 2026-07-28, and
2025-03-26 to 2025-11-25 for older clients. It shares its HTTP parsing and version
rules with [`mcp_rs`](../mcp_rs), the server for devices.

**This is a first version.** Claude Code and `rmcp`'s client can use it, and it hasn't
been in production.

## Example

```rust,no_run
use mcp_serve::{Access, Call, Caller, Info, Server, Tool, ToolResult, serve};
use serde_json::json;

struct Greeter;

impl Server for Greeter {
    fn info(&self) -> Info {
        Info { name: "greeter".into(), version: "1.0.0".into(), ..Info::default() }
    }

    fn tools(&self, _: &Caller) -> Vec<Tool> {
        // Or make the schema from a type, with `schemars::schema_for!(T).into()`.
        let input = json!({"properties": {"name": {"type": "string"}}, "required": ["name"]});
        vec![Tool::new("greet", "Greet someone", input).read_only(true)]
    }

    async fn call(&self, call: Call) -> Result<ToolResult, String> {
        #[derive(serde::Deserialize)]
        struct Greet {
            name: String,
        }
        let greet: Greet = call.parse()?;
        Ok(ToolResult::text(format!("Hello, {}", greet.name)))
    }
}

async fn run(token: String) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
    serve(listener, Greeter, Access::tokens([token]), std::future::pending()).await
}
```

[`examples/clock.rs`](examples/clock.rs) can be run as it is.

## OAuth

`Access::oauth` tells clients where to sign in (RFC 9728) and checks their tokens. It
isn't an authorization server, so you need one, such as Kanidm or Keycloak.

With the feature `jwt`, `jwt::Issuer` checks JWTs against the issuer's published keys.
You give it the function that fetches them, so this crate brings no HTTP client:

```rust,ignore
let http = reqwest::Client::builder()
    .timeout(Duration::from_secs(10))
    .redirect(reqwest::redirect::Policy::none())
    .build()?;
let fetch = move |url: String| {
    let request = http.get(url).send();
    async move {
        let response = request.await.and_then(|r| r.error_for_status());
        let body = response.map_err(|e| e.to_string())?.bytes().await;
        Ok(body.map_err(|e| e.to_string())?.to_vec())
    }
};
let url = "https://mcp.example.org/mcp";
let issuer = "https://id.example.org";
let rules = Rules { scopes: vec!["greet".into()], ..Rules::new(issuer, url) };
let resource = Resource {
    url: url.into(),
    issuers: vec![issuer.into()],
    scopes: vec!["greet".into()],
};
let access = Access::oauth(resource, Issuer::discover(rules, fetch).await?)?;
```

For tokens that only their issuer can read, implement `Verify`. `Call::caller` says who
asks.

## What it leaves out

Use `rmcp` if you need any of these:

- Progress, subscriptions and anything else that needs an event stream
- Questions to the person (elicitation), and tasks
- Resources, prompts and completions
- stdio, and clients

And some choices to know about:

- **It has no TLS.** Put it behind a proxy that has it. The proxy must send a
  `Content-Length`, as chunked requests are refused.
- Each connection carries one request, and there are no sessions.
- A tool that has started runs to its end, also if the client leaves.
- Web pages can't use it: a request with an `Origin` is refused.

## Size

The same server with one tool and a fixed token, built with `lto = "thin"` and stripped,
on x86-64 Linux with 4 cores:

| | `mcp-serve` | `rmcp` 3.17 with `axum` |
|---|---|---|
| Crates | 20 | 84 |
| Release build from nothing | 13 s | 84 s |
| Program | 0.9 MB | 4.0 MB |
| Memory when idle | 3.1 MB | 4.8 MB |

OAuth with `reqwest` and `rustls` makes that 105 crates and 5.8 MB. Nearly all of it is TLS
and cryptography, which `rmcp` would need too. A server that already uses `reqwest` for its
own work therefore saves less.
