//! The camera with a fake Arducam Mega. It answers like Arducam's own code expects,
//! and panics if it's used in another way. What it sees comes from the simulator.

use std::cell::Cell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use camera::Photographer;
use camera::sim::{DESK, Room, World, room};
use embedded_hal::digital::{ErrorType as PinError, OutputPin};
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::{ErrorType, Operation, SpiDevice};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::validate::ArgValue;
use rp2350_camera::{Link, Remote, photograph};
use serde_json::Value;

const STEP_US: u64 = 100;

type Clock = Rc<Cell<u64>>;

async fn wait(clock: &Clock, us: u64) {
    let end = clock.get() + us;
    poll_fn(|_| match clock.get() >= end {
        true => Poll::Ready(()),
        false => Poll::Pending,
    })
    .await;
}

struct FakeDelay(Clock);

impl DelayNs for FakeDelay {
    async fn delay_ns(&mut self, ns: u32) {
        wait(&self.0, u64::from(ns).div_ceil(1000)).await;
    }
}

struct Light(Rc<Cell<bool>>);

impl PinError for Light {
    type Error = Infallible;
}

impl OutputPin for Light {
    fn set_low(&mut self) -> Result<(), Infallible> {
        self.0.set(false);
        Ok(())
    }

    fn set_high(&mut self) -> Result<(), Infallible> {
        self.0.set(true);
        Ok(())
    }
}

#[derive(Default)]
struct Chip {
    registers: HashMap<u8, u8>,
    /// Until when it's busy with a register.
    busy_ms: u64,
    /// When the picture is ready.
    ready_ms: Option<u64>,
    memory: Vec<u8>,
    /// How much of it was read.
    read: usize,
}

impl Chip {
    fn write(&mut self, register: u8, value: u8, now: u64, room: &Room) {
        assert!(now >= self.busy_ms, "{register:#x} while it's busy");
        match (register, value) {
            (0x07, 0x40) => {
                *self = Self::default();
                self.busy_ms = now + 100;
            }
            (0x04, 1) => self.ready_ms = None,
            (0x04, 2) => {
                assert!(self.ready_ms.is_none(), "the last picture is still there");
                // Without its settings, it makes something else.
                let set = |register| self.registers.get(&register);
                self.memory = match (set(0x0A), set(0x20), set(0x21)) {
                    (Some(0x78), Some(1), Some(_)) => {
                        let mut jpeg = room.borrow().scene.clone().unwrap();
                        jpeg.extend([0; 5]);
                        jpeg
                    }
                    _ => vec![7; 1000],
                };
                self.read = 0;
                self.ready_ms = Some(now + 150);
            }
            (0x0A | 0x20 | 0x21, _) => {
                self.registers.insert(register, value);
                self.busy_ms = now + 20;
            }
            _ => panic!("{value:#x} to register {register:#x}"),
        }
    }

    fn register(&self, register: u8, now: u64, model: u8) -> u8 {
        let ready = self.ready_ms.is_some_and(|at| now >= at);
        match register {
            0x40 => model,
            0x44 => (if now < self.busy_ms { 1 } else { 2 }) | u8::from(ready) << 2,
            0x45..=0x47 => {
                assert!(ready);
                (self.memory.len() >> (8 * (register - 0x45))) as u8
            }
            _ => panic!("nobody needs register {register:#x}"),
        }
    }
}

/// The wires to it.
struct Wire {
    chip: Chip,
    clock: Clock,
    room: Room,
    model: u8,
    /// What it reads without the chip.
    empty: Rc<Cell<u8>>,
    /// The power was off for a moment.
    blackout: Rc<Cell<bool>>,
    resolution: Rc<Cell<u8>>,
}

impl ErrorType for Wire {
    type Error = Infallible;
}

impl SpiDevice for Wire {
    async fn transaction(&mut self, ops: &mut [Operation<'_, u8>]) -> Result<(), Infallible> {
        let now = self.clock.get() / 1000;
        let there = self.room.borrow().scene.is_some();
        if self.blackout.take() || !there {
            self.chip = Chip::default();
        }
        let mut len = 0;
        match ops {
            _ if !there => {
                for op in ops {
                    if let Operation::Read(buf) = op {
                        buf.fill(self.empty.get());
                    }
                }
            }
            [Operation::Write([register, value])] if register & 0x80 != 0 => {
                len = 2;
                self.chip.write(register & 0x7F, *value, now, &self.room);
                if *register == 0xA1 {
                    self.resolution.set(*value);
                }
            }
            [Operation::Write(command), Operation::Read(buf)] if command[0] == 0x3C => {
                let first = usize::from(self.chip.read == 0);
                assert_eq!(command.len(), 1 + first, "the extra byte");
                assert!(buf.len() <= 255);
                len = command.len() + buf.len();
                let from = &self.chip.memory[self.chip.read..];
                buf.copy_from_slice(&from[..buf.len()]);
                self.chip.read += buf.len();
            }
            [Operation::Write([register, 0]), Operation::Read([value])] => {
                len = 3;
                *value = self.chip.register(*register, now, self.model);
            }
            _ => panic!("{ops:?}"),
        }
        // At 8 MHz.
        wait(&self.clock, len as u64).await;
        Ok(())
    }
}

struct Setup {
    room: Room,
    empty: Rc<Cell<u8>>,
    blackout: Rc<Cell<bool>>,
    resolution: Rc<Cell<u8>>,
    light: Rc<Cell<bool>>,
    clock: Clock,
    task: Pin<Box<dyn Future<Output = ()>>>,
    camera: Photographer<Remote>,
}

fn setup(model: u8) -> Setup {
    let (room, _) = room();
    let clock = Clock::default();
    let blackout = Rc::new(Cell::new(false));
    let empty = Rc::new(Cell::new(0xFF));
    let resolution = Rc::new(Cell::new(0));
    let light = Rc::new(Cell::new(false));
    let link: &'static Link = Box::leak(Box::new(Link::new()));
    let wire = Wire {
        chip: Chip::default(),
        clock: clock.clone(),
        room: room.clone(),
        model,
        empty: empty.clone(),
        blackout: blackout.clone(),
        resolution: resolution.clone(),
    };
    let time = clock.clone();
    let pin = Light(light.clone());
    let task = Box::pin(async move {
        photograph(wire, || FakeDelay(time.clone()), pin, link).await;
    });
    Setup {
        room,
        empty,
        blackout,
        resolution,
        light,
        clock,
        task,
        camera: Photographer::new(Remote::new(link, vec![0; 20_000].leak())),
    }
}

impl Setup {
    fn now_ms(&self) -> u64 {
        self.clock.get() / 1000
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms * 1000 / STEP_US {
            self.clock.set(self.clock.get() + STEP_US);
            let _ = self
                .task
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
        }
    }

    fn set(&mut self, change: impl FnOnce(&mut World)) {
        change(&mut self.room.borrow_mut());
    }

    fn call(&mut self, tool: &str, size: Option<&str>) -> Result<Value, CallError> {
        let meta = CallMeta {
            now_ms: self.now_ms(),
            ..CallMeta::default()
        };
        let mut args = size.map(|size| ("size", ArgValue::Str(size))).into_iter();
        let mut out = String::new();
        self.camera.call(tool, &mut args, meta, &mut out)?;
        Ok(serde_json::from_str(&out).unwrap())
    }

    /// Ask until there is an answer, as the gateway does. Returns how long it took.
    fn look(&mut self, size: &str) -> (Result<Value, CallError>, u64) {
        let since = self.now_ms();
        loop {
            match self.call("look", Some(size)) {
                Err(CallError::Policy(_)) => self.wait(100),
                result => {
                    assert!(!self.light.get());
                    return (result, self.now_ms() - since);
                }
            }
            assert!(self.now_ms() < since + 10_000, "the gateway gives up");
        }
    }

    fn sees(&mut self, scene: &[u8]) {
        let (result, _) = self.look("normal");
        assert_eq!(result.unwrap()["width"], 640);
        assert!(self.camera.jpeg() == Some(scene));
    }

    fn state(&mut self) -> Value {
        self.call("read_state", None).unwrap()
    }
}

#[test]
fn it_starts_and_sees() {
    let mut s = setup(0x86);
    assert_eq!(s.state()["status"], "starting");
    s.sees(DESK); // It can be asked at once.
    assert_eq!(s.state()["status"], "ready");

    // The next one is faster, and new.
    let mut scene = DESK.to_vec();
    scene.splice(2..2, [0xFF, 0xFE, 0, 3, 1]);
    s.set(|w| w.scene = Some(scene.clone()));
    let (result, ms) = s.look("normal");
    assert_eq!(result.unwrap()["pictures"], 2);
    assert!(s.camera.jpeg() == Some(&scene[..]));
    assert!((150..=400).contains(&ms), "{ms}");
}

#[test]
fn resolutions() {
    for (model, codes) in [(0x82, [1, 2, 6]), (0x86, [3, 5, 10])] {
        let mut s = setup(model);
        for (size, code) in ["small", "normal", "large"].into_iter().zip(codes) {
            s.look(size).0.unwrap();
            assert_eq!(s.resolution.get(), code);
        }
    }
}

#[test]
fn the_light_shows_when_it_looks() {
    let mut s = setup(0x81);
    s.wait(3000);
    let mut lit = 0;
    let _ = s.call("look", None);
    for _ in 0..1000 {
        s.wait(1);
        lit += u32::from(s.light.get());
    }
    assert!((600..900).contains(&lit), "{lit} ms");
    s.wait(5000);
    assert!(!s.light.get());
}

#[test]
fn it_can_be_disconnected() {
    let mut s = setup(0x81);
    s.sees(DESK);
    for empty in [0xFF, 0] {
        s.empty.set(empty);
        // Long before the next picture, just before it, and in the middle of it.
        for (before, during) in [(3000, None), (0, None), (0, Some(50))] {
            if let Some(ms) = during {
                let _ = s.call("look", None);
                s.wait(ms);
            }
            s.set(|w| w.scene = None);
            s.wait(before);
            let (result, took) = s.look("normal");
            assert_eq!(result, Err(CallError::Transmit));
            // While it's busy, zeros look like a camera that needs more time.
            let limit = if during.is_some() { 7000 } else { 3000 };
            assert!(took < limit, "{took} ms with {empty}");
            let state = s.state();
            assert_eq!(state["status"], "no_answer");
            assert!(state["hint"].as_str().unwrap().contains("wires"));
            s.set(|w| w.scene = Some(DESK.to_vec()));
            s.wait(3000);
            assert_eq!(s.state()["status"], "ready");
            s.sees(DESK);
        }
    }
}

/// Then it still answers, but it has lost its settings.
#[test]
fn a_moment_without_power() {
    for ms in [0, 50] {
        let mut s = setup(0x81);
        s.sees(DESK);
        let _ = s.call("look", None);
        s.wait(ms);
        s.blackout.set(true);
        assert!(s.look("normal").0.is_err());
        s.sees(DESK);
    }
}

#[test]
fn a_picture_that_is_too_large() {
    let mut s = setup(0x81);
    let mut scene = DESK.to_vec();
    scene.splice(2..2, [&[0xFF, 0xFE, 0x20, 0][..], &[0; 0x1FFE]].concat());
    s.set(|w| w.scene = Some(scene));
    assert_eq!(s.look("large").0, Err(CallError::Transmit));
    assert!(s.state()["hint"].as_str().unwrap().contains("too large"));
    s.set(|w| w.scene = Some(DESK.to_vec()));
    s.sees(DESK);
}
