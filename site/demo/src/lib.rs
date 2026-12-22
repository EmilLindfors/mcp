//! The real server and light, in a simulated room, compiled to WebAssembly for the
//! project's web page. Messages are passed through one shared buffer.

use std::cell::RefCell;

use mcp_rs::Server;
use mcp_rs::mcp_device::device::Device;
use rgb_light::RgbLight;
use rgb_light::sim::{Fault, Room, SimLed, SimSensor, room};

const BUFFER: usize = 32 * 1024;
const STATE: usize = 2 * 1024;

struct Demo {
    world: Room,
    server: Server<RgbLight<SimLed, SimSensor>>,
}

thread_local! {
    static SHARED: RefCell<[u8; BUFFER]> = const { RefCell::new([0; BUFFER]) };
    static DEMO: RefCell<Demo> = RefCell::new({
        let (world, led, sensor) = room();
        let mut light = RgbLight::new(led, sensor);
        light.calibrate(&mut || {});
        // Only approvals need random numbers, and the page never approves anything.
        Demo { world, server: Server::new(light, |bytes| bytes.fill(0)) }
    });
}

/// Where messages are written and read.
#[unsafe(no_mangle)]
pub extern "C" fn buffer() -> *const u8 {
    SHARED.with_borrow(|shared| shared.as_ptr())
}

fn share(text: &str) -> usize {
    SHARED.with_borrow_mut(|shared| {
        shared[..text.len()].copy_from_slice(text.as_bytes());
        text.len()
    })
}

/// Handle the message of `length` bytes in the buffer. The reply replaces it.
#[unsafe(no_mangle)]
pub extern "C" fn handle(length: usize, now_ms: f64) -> usize {
    let message = SHARED.with_borrow(|shared| shared[..length].to_vec());
    DEMO.with_borrow_mut(|demo| {
        let mut state = [0; STATE];
        let reply = demo
            .server
            .handle(&message, None, now_ms as u64, &mut state);
        reply.map_or(0, |reply| share(&reply.to_string()))
    })
}

/// Let the light do its own work. Returns the length of an event, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn poll(now_ms: f64) -> usize {
    DEMO.with_borrow_mut(|demo| {
        let mut event = String::new();
        let light = demo.server.device_mut();
        light
            .poll(now_ms as u64, &mut event)
            .map_or(0, |_| share(&event))
    })
}

/// Plug the lamp in, or pull the plug. The server isn't told.
#[unsafe(no_mangle)]
pub extern "C" fn plug(plugged: bool) {
    DEMO.with_borrow(|demo| {
        demo.world.borrow_mut().fault = if plugged {
            Fault::None
        } else {
            Fault::Unplugged
        };
    });
}

/// The light in the room, as `0xRRGGBB`.
#[unsafe(no_mangle)]
pub extern "C" fn glow() -> u32 {
    DEMO.with_borrow(|demo| {
        let light = demo.world.borrow().emitted();
        u32::from_be_bytes([0, light.r, light.g, light.b])
    })
}
