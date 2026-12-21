//! Real IR frames through the `panasonic-ac` crate (host side, std).

use panasonic_ac::PanasonicAcModel;
use panasonic_ac::prelude::*;

use crate::{Command, FanSpeed as Fan, IrError, IrSink, Mode};

/// An [`IrSink`] that encodes commands with `panasonic-ac` and hands the
/// 27-byte state frame to a transmit function (GPIO, LIRC, an ESP32 over UART…).
pub struct PanasonicIr {
    ac: PanasonicAc,
}

impl PanasonicIr {
    /// `send` receives the frame bytes, the carrier frequency in Hz and a repeat count.
    ///
    /// The remote model must match the indoor unit. Check it by decoding a
    /// capture from the real remote (`panasonic-ac`'s `decode_ir` example).
    pub fn new(
        model: PanasonicAcModel,
        send: impl Fn(&[u8], u32, u16) -> panasonic_ac::Result<()> + 'static,
    ) -> panasonic_ac::Result<Self> {
        let mut ac = PanasonicAc::new(send);
        ac.set_model(model)?;
        Ok(PanasonicIr { ac })
    }

    fn apply(&mut self, cmd: &Command) -> panasonic_ac::Result<()> {
        self.ac.set_power(cmd.power)?;
        self.ac.set_mode(match cmd.mode {
            Mode::Heat => AcMode::Heat,
            Mode::Cool => AcMode::Cool,
            Mode::Dry => AcMode::Dry,
            Mode::Fan => AcMode::Fan,
            Mode::Auto => AcMode::Auto,
        })?;
        if cmd.mode != Mode::Fan {
            // Fan mode uses a fixed temperature byte inside panasonic-ac.
            self.ac.set_temp(cmd.target_c)?;
        }
        self.ac.set_fan(match cmd.fan {
            Fan::Auto => FanSpeed::Auto,
            Fan::Min => FanSpeed::Min,
            Fan::Low => FanSpeed::Low,
            Fan::Medium => FanSpeed::Medium,
            Fan::High => FanSpeed::High,
            Fan::Max => FanSpeed::Max,
        })?;
        self.ac.send()
    }
}

impl IrSink for PanasonicIr {
    fn send(&mut self, cmd: &Command) -> core::result::Result<(), IrError> {
        self.apply(cmd).map_err(|_| IrError)
    }
}
