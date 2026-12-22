//! The real server with a simulated lamp or pH meter, compiled to WebAssembly for the
//! project's web page. Messages are passed through one shared buffer.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use atlas_ezo::sim::{self as ezo, SimBus};
use mcp_rs::Server;
use mcp_rs::mcp_device::device::Device;
use ph_meter::{Config, Memory, PhMeter, RECORD};
use rgb_light::RgbLight;
use rgb_light::sim::{Fault, Room, SimLed, SimSensor, room};

const BUFFER: usize = 32 * 1024;
const STATE: usize = 2 * 1024;

enum Demo {
    Lamp(Room, Server<RgbLight<SimLed, SimSensor>>),
    Meter(Rc<RefCell<ezo::World>>, Server<PhMeter<SimBus, Record>>),
}

thread_local! {
    static SHARED: RefCell<[u8; BUFFER]> = const { RefCell::new([0; BUFFER]) };
    static DEMO: RefCell<Demo> = RefCell::new(Demo::lamp());
    static UNIX_TIME: Cell<u64> = const { Cell::new(0) };
}

/// The meter's record of its calibration, until the page is closed.
struct Record([u8; RECORD]);

impl Memory for Record {
    fn load(&mut self) -> [u8; RECORD] {
        self.0
    }

    fn forget(&mut self) -> bool {
        self.0 = [0; RECORD];
        true
    }

    fn save(&mut self, record: &[u8; RECORD]) {
        self.0 = *record;
    }
}

/// An approval only protects the visitor's own simulation, so anyone may guess it.
fn random(bytes: &mut [u8]) {
    bytes.fill(0);
}

impl Demo {
    fn lamp() -> Self {
        let (world, led, sensor) = room();
        let mut light = RgbLight::new(led, sensor);
        light.calibrate(&mut || {});
        Demo::Lamp(world, Server::new(light, random))
    }

    fn meter() -> Self {
        let (world, i2c) = ezo::bus(ezo::Fault::None);
        world.borrow_mut().put("rtd", 25.0);
        let config = Config {
            unix_time: || Some(UNIX_TIME.get()),
            calibrate_every_days: Some(30),
        };
        let meter = PhMeter::new(i2c, Record([0; RECORD]), config);
        Demo::Meter(world, Server::new(meter, random))
    }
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

/// Start again with a new pH meter, or a new lamp.
#[unsafe(no_mangle)]
pub extern "C" fn start(meter: bool, unix_time: f64) {
    UNIX_TIME.set(unix_time as u64);
    DEMO.set(if meter { Demo::meter() } else { Demo::lamp() });
}

/// Handle the message of `length` bytes in the buffer. The reply replaces it.
#[unsafe(no_mangle)]
pub extern "C" fn handle(length: usize, now_ms: f64) -> usize {
    let message = SHARED.with_borrow(|shared| shared[..length].to_vec());
    let (now, mut state) = (now_ms as u64, [0; STATE]);
    DEMO.with_borrow_mut(|demo| {
        let reply = match demo {
            Demo::Lamp(_, server) => server
                .handle(&message, None, now, &mut state)
                .map(|reply| reply.to_string()),
            Demo::Meter(world, server) => {
                world.borrow_mut().now_ms = now;
                server
                    .handle(&message, None, now, &mut state)
                    .map(|reply| reply.to_string())
            }
        };
        reply.map_or(0, |reply| share(&reply))
    })
}

/// Let the device do its own work.
#[unsafe(no_mangle)]
pub extern "C" fn poll(now_ms: f64) {
    let (now, mut event) = (now_ms as u64, String::new());
    DEMO.with_borrow_mut(|demo| match demo {
        Demo::Lamp(_, server) => server.device_mut().poll(now, &mut event),
        Demo::Meter(world, server) => {
            world.borrow_mut().now_ms = now;
            server.device_mut().poll(now, &mut event)
        }
    });
}

/// Plug the lamp in, or pull the plug. The server isn't told.
#[unsafe(no_mangle)]
pub extern "C" fn plug(plugged: bool) {
    DEMO.with_borrow(|demo| {
        if let Demo::Lamp(room, _) = demo {
            room.borrow_mut().fault = if plugged {
                Fault::None
            } else {
                Fault::Unplugged
            };
        }
    });
}

/// Move the pH probe to water or a solution with this pH.
#[unsafe(no_mangle)]
pub extern "C" fn put(ph: f64) {
    DEMO.with_borrow(|demo| {
        if let Demo::Meter(world, _) = demo {
            world.borrow_mut().put("ph", ph);
        }
    });
}

/// The lamp's light in the room, as `0xRRGGBB`.
#[unsafe(no_mangle)]
pub extern "C" fn glow() -> u32 {
    DEMO.with_borrow(|demo| match demo {
        Demo::Lamp(room, _) => {
            let light = room.borrow().emitted();
            u32::from_be_bytes([0, light.r, light.g, light.b])
        }
        Demo::Meter(..) => 0,
    })
}
