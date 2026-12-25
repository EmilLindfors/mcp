//! The eye with the real driver and a fake AS7343. The fake's registers follow the
//! datasheet (DS001046), and it panics if they are used in a way that it forbids.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use embedded_hal::i2c::{ErrorKind, ErrorType, I2c, Operation};
use mcp_device::device::{CallMeta, Device};
use mcp_device::validate::ArgValue;
use rp2350_eye::{Bus, Chip};
use serde_json::{Value, json};
use spectral_eye::sim::{Fault, Light, Object, Room, SimSensor, World, room};
use spectral_eye::{Eye, Flicker, Frame, Gain, Sensor, Shot};

const ENABLE: usize = 0x80;
const PON: u8 = 1;
const SP_EN: u8 = 1 << 1;
const FDEN: u8 = 1 << 6;
const STATUS2: usize = 0x90;
const AVALID: u8 = 1 << 6;
const ASTATUS: usize = 0x94;
const CFG0: usize = 0xBF;
const REG_BANK: u8 = 1 << 4;
const CFG1: usize = 0xC6;
const LED: usize = 0xCD;
const CFG20: usize = 0xD6;
const FD_STATUS: usize = 0xE3;

/// Which channel each data register holds, as an index into the wavelengths.
const DATA: [Option<usize>; 18] = {
    let (f1, f2, fz, f3, f4, f5) = (Some(0), Some(1), Some(2), Some(3), Some(4), Some(5));
    let (fy, fxl, f6, f7, f8, nir) = (Some(6), Some(7), Some(8), Some(9), Some(10), Some(11));
    let cycle_1 = [fz, fy, fxl, nir, None, None];
    let cycle_2 = [f2, f3, f4, f6, None, None];
    let cycle_3 = [f1, f7, f8, f5, None, None];
    let mut all = [None; 18];
    let mut i = 0;
    while i < 6 {
        (all[i], all[i + 6], all[i + 12]) = (cycle_1[i], cycle_2[i], cycle_3[i]);
        i += 1;
    }
    all
};

/// 15 ms to find its zero, and three cycles.
const MEASURED_MS: u64 = 15 + 3 * 50;
/// The datasheet doesn't say how long the flicker detector takes.
const FLICKER_MS: u64 = 400;

struct FakeChip {
    light: SimSensor,
    room: Room,
    regs: [u8; 256],
    /// When the measurement under way began.
    measuring: Option<u64>,
    watching_since: u64,
}

impl FakeChip {
    fn new(room: Room, light: SimSensor) -> Self {
        let mut chip = Self {
            light,
            room,
            regs: [0; 256],
            measuring: None,
            watching_since: 0,
        };
        chip.power_up();
        chip
    }

    fn power_up(&mut self) {
        self.regs = [0; 256];
        self.regs[0x5A] = 0x81;
        self.regs[LED] = 0b100;
        self.measuring = None;
    }

    fn now(&self) -> u64 {
        self.room.borrow().now_ms
    }

    fn advance(&mut self) {
        let now = self.now();
        if self.measuring.is_some_and(|t| now >= t + MEASURED_MS) {
            self.measuring = None;
            let frame = self.light.take().unwrap().expect("ready after 150 ms");
            self.store(&frame);
        }
        if self.regs[ENABLE] & FDEN != 0 && now >= self.watching_since + FLICKER_MS {
            self.watching_since = now;
            let light = self.room.borrow().light;
            let dark = self.room.borrow().lux < 5.0;
            self.regs[FD_STATUS] |= match light {
                _ if dark => 0,
                Light::Daylight => 0b10_1100,
                Light::Incandescent | Light::Led => 0b10_1101,
            };
        }
    }

    fn shot(&self) -> Shot {
        Shot {
            lamp: self.regs[LED] & 0x80 != 0,
            gain: Gain::new(self.regs[CFG1]).expect("a gain that exists"),
        }
    }

    fn store(&mut self, frame: &Frame) {
        assert_eq!(self.regs[CFG20], 0b0110_0000, "18 channels");
        assert_eq!(self.regs[0x81], 29, "ATIME");
        assert_eq!([self.regs[0xD4], self.regs[0xD5]], 599u16.to_le_bytes());
        for (i, channel) in DATA.into_iter().enumerate() {
            let count = channel.map_or(0xAAAA, |channel| frame.counts[channel]);
            self.regs[ASTATUS + 1 + 2 * i..][..2].copy_from_slice(&count.to_le_bytes());
        }
        self.regs[ASTATUS] = u8::from(frame.saturated) << 7 | self.regs[CFG1];
        self.regs[STATUS2] |= AVALID;
    }

    fn write(&mut self, reg: usize, value: u8) {
        let bank_1 = self.regs[CFG0] & REG_BANK != 0;
        assert!(
            reg == CFG0 || bank_1 == (reg < 0x80),
            "wrong bank: {reg:#x}"
        );
        let enabled = self.regs[ENABLE];
        match reg {
            ENABLE => {
                self.regs[ENABLE] = value;
                if value & SP_EN == 0 {
                    self.measuring = None;
                } else if enabled & SP_EN == 0 {
                    self.light.start(self.shot()).unwrap();
                    self.measuring = Some(self.now());
                    self.watching_since = self.now();
                }
                if enabled & FDEN == 0 {
                    self.watching_since = self.now();
                }
            }
            0x81 | 0xD4 | 0xD5 | CFG1 | CFG20 => {
                assert_eq!(enabled & SP_EN, 0, "{reg:#x} changed while measuring");
                self.regs[reg] = value;
            }
            0xE0 | 0xE2 => {
                assert_ne!(enabled & (FDEN | PON), FDEN | PON, "{reg:#x} changed");
                self.regs[reg] = value;
            }
            LED => {
                assert!(self.measuring.is_none(), "the lamp changed while measuring");
                self.regs[LED] = value;
            }
            FD_STATUS => self.regs[FD_STATUS] &= !value,
            _ => self.regs[reg] = value,
        }
    }
}

/// The bus that it's on. Nothing answers without the chip.
struct Wire {
    chip: Rc<RefCell<FakeChip>>,
    lost: bool,
}

impl ErrorType for Wire {
    type Error = ErrorKind;
}

impl I2c for Wire {
    fn transaction(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), ErrorKind> {
        assert_eq!(address, 0x39);
        let mut chip = self.chip.borrow_mut();
        if chip.room.borrow().fault == Fault::NoAnswer {
            self.lost = true;
            return Err(ErrorKind::Other);
        }
        if std::mem::take(&mut self.lost) {
            chip.power_up();
        }
        chip.advance();
        let mut reg = 0;
        for op in ops {
            match op {
                Operation::Write(bytes) => {
                    reg = usize::from(bytes[0]);
                    for &byte in &bytes[1..] {
                        chip.write(reg, byte);
                        reg += 1;
                    }
                }
                Operation::Read(bytes) => {
                    let bank_1 = chip.regs[CFG0] & REG_BANK != 0;
                    assert_eq!(bank_1, reg < 0x80, "wrong bank: {reg:#x}");
                    for byte in bytes.iter_mut() {
                        *byte = chip.regs[reg];
                        reg += 1;
                    }
                }
            }
        }
        Ok(())
    }
}

type Clock = Box<dyn Fn() -> u64>;

struct Setup {
    room: Room,
    chip: Rc<RefCell<FakeChip>>,
    clock: Rc<Cell<u64>>,
    eye: Eye<Chip<Bus<'static, Wire>, Clock>>,
}

fn setup() -> Setup {
    let (room, light) = room();
    let chip = Rc::new(RefCell::new(FakeChip::new(room.clone(), light)));
    let bus = Box::leak(Box::new(RefCell::new(Wire {
        chip: chip.clone(),
        lost: false,
    })));
    let clock = Rc::new(Cell::new(0));
    let now = clock.clone();
    let mut s = Setup {
        room,
        chip,
        clock,
        eye: Eye::new(Chip::new(Bus(bus), Box::new(move || now.get()))),
    };
    s.wait(3000);
    s
}

impl Setup {
    fn wait(&mut self, ms: u64) {
        for _ in 0..ms / 5 {
            let now = self.clock.get() + 5;
            self.clock.set(now);
            self.room.borrow_mut().now_ms = now;
            self.eye.poll(now, &mut String::new());
        }
    }

    fn set(&mut self, change: impl FnOnce(&mut World)) {
        change(&mut self.room.borrow_mut());
        self.wait(4000);
    }

    fn call(&mut self, tool: &str, point: Option<&str>) -> Value {
        let mut args = point.map(|p| ("point", ArgValue::Str(p))).into_iter();
        let meta = CallMeta {
            now_ms: self.clock.get(),
            confirmed: true,
            ..CallMeta::default()
        };
        let mut out = String::new();
        self.eye.call(tool, &mut args, meta, &mut out).unwrap();
        serde_json::from_str(&out).unwrap()
    }

    fn state(&mut self) -> Value {
        self.call("read_state", None)
    }

    fn look(&mut self) -> Value {
        self.call("look", None);
        self.wait(3000);
        assert_eq!(self.chip.borrow().regs[LED] & 0x80, 0, "the lamp is off");
        self.state()["look"].take()
    }

    fn calibrate(&mut self) {
        for (point, object) in [("empty", None), ("white", Some(Object::White))] {
            self.set(|w| w.object = object);
            self.call("calibrate", Some(point));
            self.wait(3000);
            let state = self.state();
            assert_eq!(state["last_calibration"]["result"], "done", "{state}");
        }
    }
}

#[test]
fn colours() {
    let mut s = setup();
    s.calibrate();
    for (object, name, expected) in Object::ALL {
        s.set(|w| (w.light, w.lux, w.object) = (Light::Incandescent, 50.0, Some(object)));
        let look = s.look();
        assert_eq!(look["seen"], "object", "{name}: {look}");
        let color = look["color"].as_str().unwrap();
        for (i, expected) in expected.into_iter().enumerate() {
            let got = u8::from_str_radix(&color[1 + 2 * i..][..2], 16).unwrap();
            let allowed = if expected < 0x20 { 90 } else { 25 };
            assert!(got.abs_diff(expected) <= allowed, "{name}: {color}");
        }
    }
    s.set(|w| w.object = None);
    assert_eq!(s.look()["seen"], "nothing");
}

#[test]
fn the_room() {
    let mut s = setup();
    for (light, name, hz) in [
        (Light::Daylight, "daylight", 0),
        (Light::Incandescent, "incandescent", 100),
        (Light::Led, "led_or_fluorescent", 100),
    ] {
        for lux in [10.0, 300.0, 50_000.0] {
            s.set(|w| (w.light, w.lux) = (light, lux));
            let state = s.state();
            assert_eq!(state["light"], name, "{state}");
            assert_eq!(state["flicker_hz"], hz, "{state}");
            let off = state["lux"].as_f64().unwrap() / lux;
            assert!((0.9..1.1).contains(&off), "{lux}: {state}");
        }
    }
    s.set(|w| w.lux = 0.0);
    let state = s.state();
    assert_eq!(state["light"], "dark");
    assert!(state.get("flicker_hz").is_none(), "{state}");
}

#[test]
fn a_dead_lamp() {
    let mut s = setup();
    s.calibrate();
    s.set(|w| (w.lux, w.object, w.fault) = (0.0, None, Fault::LampDead));
    let look = s.look();
    assert_eq!(look["self_check"], "failed", "{look}");
    assert_eq!(look["seen"], "unknown");
}

#[test]
fn it_can_be_disconnected() {
    let mut s = setup();
    s.calibrate();
    s.call("look", None);
    // While the lamp is lit.
    while s.chip.borrow().regs[LED] & 0x80 == 0 {
        s.wait(5);
    }
    s.room.borrow_mut().fault = Fault::NoAnswer;
    s.wait(1000);
    let state = s.state();
    assert_eq!(state["look"]["problem"], "no_answer", "{state}");
    s.set(|w| (w.fault, w.object) = (Fault::None, Some(Object::Blue)));
    assert_eq!(s.look()["seen"], "object");
    assert_eq!(
        s.state()["calibration"]["look"]["status"],
        json!("calibrated")
    );
}

#[test]
fn a_frame_is_never_older_than_its_shot() {
    let (room, light) = room();
    let chip = Rc::new(RefCell::new(FakeChip::new(room.clone(), light)));
    let bus = RefCell::new(Wire { chip, lost: false });
    let clock = Cell::new(0);
    let mut sensor = Chip::new(Bus(&bus), || clock.get());
    let mut measure = |lamp| {
        let gain = Gain::MIDDLE;
        sensor.start(Shot { lamp, gain }).unwrap();
        loop {
            clock.set(clock.get() + 1);
            room.borrow_mut().now_ms = clock.get();
            if let Some(frame) = sensor.take().unwrap() {
                return frame;
            }
        }
    };
    room.borrow_mut().lux = 0.0;
    room.borrow_mut().object = Some(Object::White);
    for lamp in [false, true, false, true] {
        let frame = measure(lamp);
        assert_eq!(frame.counts[6] > 100, lamp, "{frame:?}");
        assert_eq!(frame.flicker, Flicker::Unknown);
    }
}
