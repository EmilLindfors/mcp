//! [`Host`] with parsed JSON. Also used by the tests of other crates.
#![allow(dead_code, reason = "not every test needs both")]

use mcp_rs::host::Host;
use mcp_rs::mcp_device::device::Device;
use serde_json::Value;

pub trait JsonHost {
    fn handle(&mut self, message: &Value, now_ms: u64) -> Option<Value>;
    fn event(&mut self, now_ms: u64) -> Option<(&'static str, Value)>;
}

impl<D: Device> JsonHost for Host<D> {
    fn handle(&mut self, message: &Value, now_ms: u64) -> Option<Value> {
        let reply = self.handle_line(&message.to_string(), now_ms)?;
        Some(serde_json::from_str(&reply).expect("the server writes JSON"))
    }

    fn event(&mut self, now_ms: u64) -> Option<(&'static str, Value)> {
        let (name, payload) = self.poll(now_ms)?;
        Some((
            name,
            serde_json::from_str(&payload).expect("events are JSON"),
        ))
    }
}
