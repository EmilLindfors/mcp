//! The camera with a simulated picture, over MCP stdio.
//!
//! ```sh
//! cargo run -p camera --features sim --example camera_stdio
//! ```
//!
//! It shows a drawing of a desk. To show something else, put a JPEG file where
//! `CAMERA_SIM_PICTURE` says. It's read again for each picture.

use camera::Photographer;
use camera::sim::room;
use mcp_rs::host::{Host, serve_stdio};

fn main() {
    let (world, camera) = room();
    world.borrow_mut().file = std::env::var_os("CAMERA_SIM_PICTURE").map(Into::into);
    serve_stdio(Host::new(Photographer::new(camera)), move |_, now| {
        world.borrow_mut().now_ms = now;
    });
}
