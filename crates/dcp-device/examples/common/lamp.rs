//! The reference "smart lamp" from examples/lamp_manifest.yaml in the DCP repo,
//! shared by the tests, the stdio example and the footprint build.

use dcp_device::{Device, IntentDecl};
use dcp_wire::cbor::{MapReader, MapWriter};
use dcp_wire::{Status, intent_id};

pub const SET_BRIGHTNESS: u16 = intent_id("set_brightness");
pub const READ_BRIGHTNESS: u16 = intent_id("read_brightness");
pub const MOTION_DETECTED: u16 = intent_id("motion_detected");

#[derive(Default)]
pub struct Lamp {
    pub level: f64,
    pub fade_ms: f64,
    pub writes: u32,
}

impl Device for Lamp {
    const INTENTS: &'static [IntentDecl] = &[
        IntentDecl::new("set_brightness").dry_run(),
        IntentDecl::new("read_brightness"),
    ];

    fn call(&mut self, id: u16, p: MapReader<'_>, r: &mut MapWriter<'_>) -> Result<(), Status> {
        match id {
            SET_BRIGHTNESS => {
                let (level, fade) = params(p)?;
                self.level = level;
                self.fade_ms = fade;
                self.writes += 1;
                Ok(())
            }
            READ_BRIGHTNESS => {
                r.float("value", self.level).map_err(|_| Status::Busy)?;
                Ok(())
            }
            _ => Err(Status::UnknownIntent),
        }
    }

    fn dry_run(&self, id: u16, p: MapReader<'_>, r: &mut MapWriter<'_>) -> Result<(), Status> {
        match id {
            SET_BRIGHTNESS => {
                let (level, _) = params(p)?;
                r.float("from", self.level).map_err(|_| Status::Busy)?;
                r.float("to", level).map_err(|_| Status::Busy)?;
                Ok(())
            }
            _ => Err(Status::Denied),
        }
    }
}

fn params(p: MapReader<'_>) -> Result<(f64, f64), Status> {
    let mut level = None;
    let mut fade = 0.0;
    for entry in p {
        let (k, v) = entry.map_err(|_| Status::Denied)?;
        match k {
            "level" => level = v.as_f64(),
            "fade" => fade = v.as_f64().ok_or(Status::Range)?,
            _ => return Err(Status::Range),
        }
    }
    let level = level.ok_or(Status::Range)?;
    // The device range-checks what it must, even though the Bridge also does.
    if !(0.0..=100.0).contains(&level) || fade < 0.0 {
        return Err(Status::Range);
    }
    Ok((level, fade))
}
