//! # mcp-serve
//!
//! A small MCP server for tools on a computer. It covers what a private server for
//! a few agents needs, and no more: tools, Streamable HTTP and OAuth.
//!
//! - Implement [`Server`], choose who gets in with [`Access`], and call [`serve`].
//! - Each request stands alone. There are no sessions, and replies are always one
//!   JSON object, never an event stream. So there is no progress, no subscriptions
//!   and no questions to the person.
//! - It speaks 2026-07-28, and 2025-03-26 to 2025-11-25 for clients that start with
//!   `initialize`.
//! - It has no TLS. Put it behind a proxy that does, or keep it on one computer.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod access;
mod http;
#[cfg(feature = "jwt")]
pub mod jwt;
mod rpc;
mod tool;

pub use access::{Access, Caller, Refusal, Resource, Verify};
pub use http::{Limits, serve, serve_with};
pub use tool::{Call, Tool, ToolResult};

/// How a server introduces itself.
#[derive(Debug, Clone, Default)]
pub struct Info {
    /// Its name, for programs.
    pub name: String,
    /// Its version.
    pub version: String,
    /// Its name, for people.
    pub title: Option<String>,
    /// What a model should know about the tools as a whole.
    pub instructions: Option<String>,
}

/// The tools to serve.
pub trait Server: Send + Sync + 'static {
    /// How it introduces itself.
    fn info(&self) -> Info;

    /// The tools that `caller` may use. Others can't be called either.
    fn tools(&self, caller: &Caller) -> Vec<Tool>;

    /// Run a tool. An `Err` is shown to the model as the tool's error, so it should
    /// say what to do differently.
    ///
    /// Once started, this runs to its end, also if the client leaves.
    fn call(&self, call: Call) -> impl Future<Output = Result<ToolResult, String>> + Send;
}

// Tests the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
