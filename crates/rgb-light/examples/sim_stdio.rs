//! A simulated RGB light served over MCP stdio, for trying the device
//! extension from Claude Code or any other MCP client.
//!
//! ```sh
//! cargo run -p rgb-light --features sim --example sim_stdio
//! ```
//!
//! Environment variables inject faults into the simulated room:
//! - `RGB_SIM_FAULT=unplugged|dead_green|sensor_dead|driver_error` from the start;
//! - `RGB_SIM_SWITCH_OFF_AFTER_S=60` cuts power to the strip after 60 s, like a
//!   wall switch, to show the device noticing an external change;
//! - `RGB_SIM_AMBIENT_LUX=40` sets daylight.
//!
//! With `RGB_SIM_HTTP=127.0.0.1:8080` it serves Streamable HTTP at `/mcp`
//! instead, as the light would do by itself on a network. `RGB_SIM_TOKEN` is
//! then required, and clients send it as `Authorization: Bearer <token>`.
//!
//! Device events (verification, lease expiry, external changes) go to stderr.

use mcp_host::{Access, Config, Host, serve_http, serve_stdio};
use rgb_light::RgbLight;
use rgb_light::sim::{Fault, room};

fn main() {
    let (world, led, sensor) = room();
    {
        let mut w = world.borrow_mut();
        if let Some(lux) = std::env::var("RGB_SIM_AMBIENT_LUX")
            .ok()
            .and_then(|s| s.parse().ok())
        {
            w.ambient_lux = lux;
        }
    }
    let mut light = RgbLight::new(led, sensor);
    match light.calibrate(&mut || {}) {
        Some(c) => eprintln!(
            "[sim] calibrated: ambient {:.0} lx, LED adds {:.0} lx at full white",
            c.ambient_lux, c.gain_lux
        ),
        None => eprintln!("[sim] calibration failed; verification disabled"),
    }

    let fault = match std::env::var("RGB_SIM_FAULT").as_deref() {
        Ok("unplugged") => Fault::Unplugged,
        Ok("dead_green") => Fault::DeadGreen,
        Ok("sensor_dead") => Fault::SensorDead,
        Ok("driver_error") => Fault::DriverError,
        _ => Fault::None,
    };
    world.borrow_mut().fault = fault;
    let switch_off_ms = std::env::var("RGB_SIM_SWITCH_OFF_AFTER_S")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(|s| s * 1000);
    eprintln!("[sim] fault: {fault:?}; wall switch off at: {switch_off_ms:?} ms");

    let tick = move |_: &mut _, now| {
        if let Some(t) = switch_off_ms {
            let mut w = world.borrow_mut();
            if now >= t && w.powered {
                w.powered = false;
                eprintln!("[sim] wall switch turned the strip off");
            }
        }
    };
    let host = Host::new(light);
    let Ok(address) = std::env::var("RGB_SIM_HTTP") else {
        return serve_stdio(host, tick);
    };
    let token = std::env::var("RGB_SIM_TOKEN").unwrap_or_default();
    assert!(!token.is_empty(), "RGB_SIM_TOKEN is required");
    let listener = std::net::TcpListener::bind(address).expect("a free address");
    let address = listener.local_addr().expect("an address");
    // For programs that asked for port 0.
    println!("http://{address}/mcp");
    let config = Config {
        path: "/mcp",
        access: Access::Token(&token),
        origins: &[],
    };
    serve_http(host, &listener, &config, tick).expect("a working listener");
}
