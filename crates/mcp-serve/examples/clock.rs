//! The smallest useful server.
//!
//! ```sh
//! CLOCK_TOKEN=choose-a-secret cargo run -p mcp-serve --example clock
//! claude mcp add --transport http clock http://127.0.0.1:8080/mcp \
//!   --header "Authorization: Bearer choose-a-secret"
//! ```

use std::time::SystemTime;

use mcp_serve::{Access, Call, Caller, Info, Server, Tool, ToolResult, serve};
use serde_json::{Value, json};

struct Clock;

impl Server for Clock {
    fn info(&self) -> Info {
        Info {
            name: "clock".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            ..Info::default()
        }
    }

    fn tools(&self, _: &Caller) -> Vec<Tool> {
        vec![Tool::new("now", "The time, in seconds since 1970", Value::Null).read_only(true)]
    }

    async fn call(&self, _: Call) -> Result<ToolResult, String> {
        let now = SystemTime::UNIX_EPOCH
            .elapsed()
            .map_err(|e| e.to_string())?;
        ToolResult::json(&json!({"seconds": now.as_secs()}))
    }
}

fn main() -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
        let access = Access::tokens(std::env::var("CLOCK_TOKEN"));
        serve(listener, Clock, access, std::future::pending()).await
    })
}
