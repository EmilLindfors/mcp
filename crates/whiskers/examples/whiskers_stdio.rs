//! The whiskers in a simulated room, over MCP stdio.
//!
//! ```sh
//! cargo run -p whiskers --features sim --example whiskers_stdio
//! ```
//!
//! It starts with a wall 120 cm away and nothing in front of it. To change that while
//! it runs, write lines such as `object white` or `distance 30` to the file that
//! `WHISKERS_SIM_ROOM` names. `World::follow` lists them all. Events go to stderr.

use mcp_rs::host::{Host, serve_stdio};
use whiskers::Whiskers;
use whiskers::sim::room;

fn main() {
    let path = std::env::var("WHISKERS_SIM_ROOM").ok();
    let (world, sensor) = room();
    serve_stdio(Host::new(Whiskers::new(sensor)), move |_, now| {
        let mut world = world.borrow_mut();
        world.now_ms = now;
        if let Some(path) = &path {
            world.follow(path);
        }
    });
}
