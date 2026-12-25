//! An MCP server on stdio, as a client of 2026-07-28 sees it.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Longest time for an answer.
const ANSWER: Duration = Duration::from_secs(20);

pub enum Failure {
    /// Trying again wouldn't help.
    Refused(String),
    /// The server has to be started again.
    Lost(String),
    /// The server works, but can't tell at the moment. Its device may not answer.
    Unsure(String),
}

pub struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    id: u64,
}

impl Server {
    pub fn start(command: &[String]) -> Result<Self, Failure> {
        let mut child = Command::new(&command[0])
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| Failure::Refused(format!("can't start {}: {e}", command[0])))?;
        let stdin = child.stdin.take().expect("it is piped");
        let stdout = child.stdout.take().expect("it is piped");
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            lines,
            id: 0,
        })
    }

    /// Send a request and wait for its result.
    pub fn ask(&mut self, method: &str, mut params: Value) -> Result<Value, Failure> {
        self.id += 1;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": {
                "name": "mcp-wake",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let request = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        let lost = |()| Failure::Lost("the server has stopped".into());
        writeln!(self.stdin, "{request}").map_err(|_| lost(()))?;

        let until = Instant::now() + ANSWER;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let line = self.lines.recv_timeout(left);
            let line = line.map_err(|e| match e {
                RecvTimeoutError::Timeout => Failure::Lost("the server doesn't answer".into()),
                RecvTimeoutError::Disconnected => lost(()),
            })?;
            let Ok(mut answer) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if answer["id"] != self.id {
                continue;
            }
            if answer["error"].is_null() {
                return Ok(answer["result"].take());
            }
            let message = answer["error"]["message"].as_str();
            let message = format!("the server says: {}", message.unwrap_or("error"));
            return Err(match answer["error"]["code"].as_i64() {
                // An internal error.
                Some(-32603) => Failure::Unsure(message),
                _ => Failure::Refused(message),
            });
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
