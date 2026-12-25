#![allow(dead_code, reason = "not every test uses all of it")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use mcp_serve::{Access, Call, Caller, Info, Limits, Server, Tool, ToolResult, serve_with};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

#[derive(Clone, Default)]
pub struct Notes {
    pub finished: Arc<AtomicUsize>,
}

impl Server for Notes {
    fn info(&self) -> Info {
        Info {
            name: "notes".into(),
            version: "1.2.3".into(),
            instructions: Some("Say \"hi\".".into()),
            ..Info::default()
        }
    }

    fn tools(&self, caller: &Caller) -> Vec<Tool> {
        let text = json!({"properties": {"text": {"type": "string"}}, "required": ["text"]});
        let mut tools = vec![
            Tool::new("echo", "Say it back", text).read_only(true),
            Tool::new("sleep", "Take 300 ms", Value::Null),
            Tool::new("panic", "Fail badly", Value::Null),
            Tool::new("whoami", "Who asks", Value::Null).title("Who am I?"),
            Tool::new("føy", "A name that needs encoding", Value::Null),
        ];
        if caller.subject == "admin" {
            tools.push(Tool::new("admin", "Only for one", Value::Null));
        }
        tools
    }

    async fn call(&self, call: Call) -> Result<ToolResult, String> {
        #[derive(serde::Deserialize)]
        struct Echo {
            text: String,
        }
        match &*call.name {
            "echo" => Ok(ToolResult::text(call.parse::<Echo>()?.text)),
            "sleep" => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                self.finished.fetch_add(1, Ordering::SeqCst);
                Ok(ToolResult::text("slept"))
            }
            "panic" => panic!("as asked"),
            "whoami" => ToolResult::json(&json!({"subject": call.caller.subject})),
            _ => Ok(ToolResult::text(call.name)),
        }
    }
}

pub struct Running {
    pub address: String,
    pub stop: oneshot::Sender<()>,
    pub done: tokio::task::JoinHandle<std::io::Result<()>>,
}

pub async fn start(notes: Notes, access: Access, limits: Limits) -> Running {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (stop, stopped) = oneshot::channel();
    let done = tokio::spawn(serve_with(listener, notes, access, limits, async {
        let _ = stopped.await;
    }));
    Running {
        address,
        stop,
        done,
    }
}

/// The status, the head and the body.
pub type Response = (u16, String, String);

pub async fn send(address: &str, request: &str) -> Response {
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let length = format!("Content-Length: {}", body.len());
    assert!(head.lines().any(|line| line == length), "{response}");
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, head.into(), body.into())
}

pub fn post(token: &str, headers: &str, body: &str) -> String {
    format!(
        "POST /mcp HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// A request of 2026-07-28.
pub fn modern(token: &str, method: &str, mut params: Value) -> String {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let mut headers = format!("MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\n");
    if let Some(name) = params["name"].as_str() {
        headers += &format!("Mcp-Name: {name}\r\n");
    }
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    post(token, &headers, &body.to_string())
}

/// A request of an older version.
pub fn legacy(token: &str, method: &str, params: Value) -> String {
    let body = json!({"jsonrpc": "2.0", "id": "a", "method": method, "params": params});
    post(
        token,
        "MCP-Protocol-Version: 2025-11-25\r\n",
        &body.to_string(),
    )
}

/// Send one that must succeed.
pub async fn result(address: &str, request: &str) -> Value {
    let (status, _, body) = send(address, request).await;
    assert_eq!(status, 200, "{body}");
    let mut body: Value = serde_json::from_str(&body).unwrap();
    assert!(body.get("error").is_none(), "{body}");
    body["result"].take()
}
