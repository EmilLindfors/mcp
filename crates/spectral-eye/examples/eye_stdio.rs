//! The eye in a simulated room, over MCP stdio.
//!
//! ```sh
//! cargo run -p spectral-eye --features sim --example eye_stdio
//! ```
//!
//! It starts in daylight with nothing in front of it. To change the room while it
//! runs, write lines such as `object red` or `lux 5` to the file that
//! `EYE_SIM_ROOM` names. `World::follow` lists them all. Events go to stderr.

use mcp_rs::host::{Host, serve_stdio};
use spectral_eye::Eye;
use spectral_eye::sim::room;

fn main() {
    let path = std::env::var("EYE_SIM_ROOM").ok();
    let (world, sensor) = room();
    serve_stdio(Host::new(Eye::new(sensor)), move |_, now| {
        let mut world = world.borrow_mut();
        world.now_ms = now;
        if let Some(path) = &path {
            world.follow(path);
        }
    });
}
