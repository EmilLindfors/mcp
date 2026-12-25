//! The camera with a simulated picture, over MCP stdio.
//!
//! ```sh
//! cargo run -p camera --features sim,remember --example camera_stdio
//! ```
//!
//! It shows a drawing of a desk. To show something else, put a JPEG file where
//! `CAMERA_SIM_PICTURE` says. It's read again for each picture. With
//! `CAMERA_SIM_REMEMBER`, it keeps the last picture in that file, and shows it, too.

use camera::Photographer;
use camera::remember::Remembering;
use camera::sim::room;
use mcp_rs::host::{Host, serve_stdio};

fn main() {
    let (world, camera) = room();
    world.borrow_mut().file = std::env::var_os("CAMERA_SIM_PICTURE").map(Into::into);
    let camera = Photographer::new(camera);
    let time = move |now| world.borrow_mut().now_ms = now;
    match std::env::var_os("CAMERA_SIM_REMEMBER") {
        Some(file) => {
            let camera = Remembering::new(camera, file.into()).expect("CAMERA_SIM_REMEMBER");
            serve_stdio(Host::new(camera), |_, now| time(now));
        }
        None => serve_stdio(Host::new(camera), |_, now| time(now)),
    }
}
