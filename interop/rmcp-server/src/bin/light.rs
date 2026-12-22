//! A simulated RGB light on the official Rust SDK, over stdio.
//! `RGB_SIM_FAULT` is `unplugged`, `dead_green`, `sensor_dead` or
//! `driver_error`.

use rgb_light::RgbLight;
use rgb_light::sim::{Fault, room};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let fault = match std::env::var("RGB_SIM_FAULT").as_deref() {
        Err(_) | Ok("") => Fault::None,
        Ok("unplugged") => Fault::Unplugged,
        Ok("dead_green") => Fault::DeadGreen,
        Ok("sensor_dead") => Fault::SensorDead,
        Ok("driver_error") => Fault::DriverError,
        Ok(other) => return Err(format!("unknown RGB_SIM_FAULT '{other}'").into()),
    };
    device_rmcp_server::serve_stdio(move || {
        let (world, led, sensor) = room();
        let mut light = RgbLight::new(led, sensor);
        light.calibrate(&mut || {});
        world.borrow_mut().fault = fault;
        light
    })
    .await
}
