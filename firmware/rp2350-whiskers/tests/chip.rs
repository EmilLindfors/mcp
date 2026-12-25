//! The whiskers with the real driver and a fake VL53L5CX. It answers like ST's own
//! driver expects, and panics if it's used in another way. What it feels comes from
//! the simulated room.

use std::cell::Cell;
use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::i2c::{ErrorKind, ErrorType, I2c, Operation};
use mcp_device::device::{CallError, CallMeta, Device};
use mcp_device::fnv1a64;
use rp2350_whiskers::{Latest, Mount, feel};
use serde_json::Value;
use whiskers::sim::{Fault, OBJECT, Object, Room, SimSensor, World, room};
use whiskers::{Sensor, Whiskers, Zone};

/// Of `VL53L5CX_FIRMWARE` in ST's driver.
const FIRMWARE: u64 = 0x22fe_4ff8_430e_f7cb;
const UPRIGHT: Mount = Mount {
    turns: 0,
    mirrored: false,
};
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

/// The driver swaps the bytes of each 32-bit word.
fn swapped(bytes: &[u8]) -> Vec<u8> {
    assert_eq!(bytes.len() % 4, 0);
    bytes
        .chunks(4)
        .flat_map(|word| word.iter().rev().copied())
        .collect()
}

#[derive(Default)]
struct Chip {
    page: u8,
    /// Pages 9, 10 and 11.
    uploaded: [Vec<u8>; 3],
    booted: bool,
    /// Settings by their index.
    settings: HashMap<u16, Vec<u8>>,
    /// What the last command returned.
    answer: Vec<u8>,
    /// When the measurement was started, and how many frames there were.
    ranging: Option<u64>,
    count: u8,
    frame: Vec<u8>,
}

impl Chip {
    fn setting(&self, index: u16, len: usize) -> Vec<u8> {
        let mut data = self.settings.get(&index).cloned().unwrap_or_default();
        data.resize(len, 0);
        data
    }

    fn write(&mut self, reg: u16, data: &[u8], now_ms: u64) {
        if reg == 0x7FFF {
            self.page = data[0];
            return;
        }
        match self.page {
            // Restarts its processor, which runs what was uploaded.
            0 if reg == 0x0B && data == [1] => {
                let firmware = self.uploaded.concat();
                assert_eq!(fnv1a64(&firmware), FIRMWARE, "{} bytes", firmware.len());
                self.booted = true;
            }
            // Stops it.
            0 if reg == 0x0F => {
                *self = Self {
                    page: self.page,
                    ..Self::default()
                };
            }
            9..=11 => {
                let page = &mut self.uploaded[usize::from(self.page) - 9];
                assert_eq!(page.len(), usize::from(reg), "a gap in the firmware");
                page.extend(data);
            }
            2 if usize::from(reg) + data.len() == 0x3000 => {
                assert!(self.booted, "a command without firmware");
                self.command(data, now_ms);
            }
            _ => {}
        }
    }

    fn command(&mut self, data: &[u8], now_ms: u64) {
        if data == [0, 3, 0, 0] {
            assert_eq!(self.setting(0x5450, 2), [8, 8], "8x8");
            assert_eq!(self.setting(0x5458, 4)[1], 5, "frames per second");
            assert_eq!(self.setting(0xAD30, 4), [0, 1, 0, 3], "laser always on");
            assert_eq!(self.setting(0xAE64, 1), [1], "closest first");
            assert_eq!(self.setting(0xAD60, 8)[4..6], 300u16.to_le_bytes());
            // It says how long a frame will be.
            let len = self.setting(0xD968, 2);
            self.settings.insert(0x5440, [&[0; 8][..], &len].concat());
            (self.ranging, self.count) = (Some(now_ms), 0);
            return;
        }
        let (head, foot) = (&data[..4], &data[data.len() - 8..]);
        let index = u16::from_be_bytes([head[0], head[1]]);
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]) >> 4);
        match foot[4..6] {
            // Many settings at once, for example against crosstalk.
            _ if data.len() > 400 => {}
            [5, 1] => {
                assert!(self.ranging.is_none(), "{index:#x} changed while measuring");
                let data = swapped(&data[4..data.len() - 8]);
                assert_eq!(data.len(), len);
                self.settings.insert(index, data);
            }
            [0, 2] if data.len() == 12 => {
                let answer = [vec![0; 4], self.setting(index, len), vec![0; 8]].concat();
                self.answer = swapped(&answer);
            }
            // The factory's calibration, which the driver only sends back.
            _ => self.answer = vec![0; 492],
        }
    }

    fn read(&self, reg: u16, buf: &mut [u8]) {
        let word = |index: usize| reg as usize + index;
        for (i, byte) in buf.iter_mut().enumerate() {
            *byte = match (self.page, word(i)) {
                (page, 0x7FFF) => page,
                (0, 0) => 0xF0,
                (0, 1) => 0x02,
                (0, 6) => 1,
                (1, 0x21) => 0x10,
                (2, 0x2C00) if self.booted => 2,
                (2, 0x2C01) if self.booted => 3,
                (2, at @ 0x2C04..0x3000) => {
                    self.answer.get(at - 0x2C04).copied().unwrap_or_default()
                }
                (2, at @ 0..0x1000) => self.frame.get(at).copied().unwrap_or_default(),
                _ => 0,
            };
        }
    }

    /// A frame in the format of the sensor.
    fn measured(&mut self, frame: &whiskers::Frame) {
        // Zone 0 is at the top right, and its number grows to the left.
        let zones: Vec<Zone> = (0..64).map(|id| frame[id / 8 * 8 + 7 - id % 8]).collect();
        let word =
            |bytes: Vec<u8>, i: usize| u32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap());
        let enabled = word(self.setting(0xD970, 16), 0);
        let mut host = vec![0x10, 5, 5, self.count, 0, 0, 0, 0, 7, self.count];
        host.resize(16, 0);
        for i in (0..12).filter(|i| enabled >> i & 1 != 0) {
            let header = word(self.setting(0xD980, 48), i);
            let (index, size, kind) = (header >> 16, header >> 4 & 0xFFF, header & 0xF);
            host.extend(header.to_le_bytes());
            let data: Vec<u8> = match index {
                0xDB84 => zones
                    .iter()
                    .map(|z| u8::from(*z != Zone::Nothing))
                    .collect(),
                0xDF44 => zones
                    .iter()
                    .flat_map(|z| match z {
                        Zone::Mm(mm) => (*mm as i16 * 4).to_le_bytes(),
                        // It has to be ignored.
                        _ => 1000i16.to_le_bytes(),
                    })
                    .collect(),
                0xE084 => zones
                    .iter()
                    .map(|z| if *z == Zone::Unsure { 4 } else { 5 })
                    .collect(),
                _ => {
                    let factor = if (1..0xD).contains(&kind) { kind } else { 1 };
                    vec![0; (size * factor) as usize]
                }
            };
            host.extend(data);
        }
        host.extend([0; 4]);
        host.extend([7, self.count, 0, 0]);
        let len = word(self.setting(0xD968, 8), 0);
        assert_eq!(host.len(), len as usize, "length of a frame");
        self.frame = swapped(&host);
    }
}

/// The bus that it's on. Nothing answers without the chip.
struct Wire {
    chip: Chip,
    clock: Clock,
    room: Room,
    light: SimSensor,
    /// The power was off for a moment.
    blackout: Rc<Cell<bool>>,
}

impl ErrorType for Wire {
    type Error = ErrorKind;
}

impl I2c for Wire {
    async fn transaction(
        &mut self,
        address: u8,
        ops: &mut [Operation<'_>],
    ) -> Result<(), ErrorKind> {
        assert_eq!(address, 0x29);
        if self.room.borrow().fault == Fault::NoAnswer {
            wait(&self.clock, 50).await;
            self.chip = Chip::default();
            return Err(ErrorKind::Other);
        }
        if self.blackout.take() {
            self.chip = Chip::default();
        }
        let now_ms = self.clock.get() / 1000;
        if let Some(since) = self.chip.ranging
            && now_ms >= since + 200
        {
            self.chip.ranging = Some(now_ms);
            self.chip.count = (self.chip.count + 1) % 255;
            if let Some(frame) = self.light.take() {
                self.chip.measured(&frame);
            }
        }
        let mut written = vec![];
        let mut len = 1;
        for op in ops {
            match op {
                Operation::Write(bytes) => {
                    len += bytes.len();
                    written.extend_from_slice(bytes);
                }
                Operation::Read(buf) => {
                    len += 1 + buf.len();
                    let reg = u16::from_be_bytes([written[0], written[1]]);
                    self.chip.read(reg, buf);
                }
            }
        }
        // 9 bits for each byte, at 400 kHz.
        wait(&self.clock, len as u64 * 9 * 1000 / 400).await;
        if written.len() > 2 {
            let reg = u16::from_be_bytes([written[0], written[1]]);
            self.chip.write(reg, &written[2..], now_ms);
        }
        Ok(())
    }
}

struct Setup {
    room: Room,
    blackout: Rc<Cell<bool>>,
    clock: Clock,
    task: Pin<Box<dyn Future<Output = ()>>>,
    whiskers: Whiskers<&'static Latest>,
    events: Vec<Value>,
}

fn setup(mount: Mount) -> Setup {
    let (room, light) = room();
    let clock = Clock::default();
    let blackout = Rc::new(Cell::new(false));
    let latest: &'static Latest = Box::leak(Box::new(Latest::new()));
    let wire = Wire {
        chip: Chip::default(),
        clock: clock.clone(),
        room: room.clone(),
        light,
        blackout: blackout.clone(),
    };
    let time = clock.clone();
    let task = Box::pin(async move {
        feel(wire, || FakeDelay(time.clone()), mount, latest).await;
    });
    Setup {
        room,
        blackout,
        clock,
        task,
        whiskers: Whiskers::new(latest),
        events: vec![],
    }
}

impl Setup {
    fn now_ms(&self) -> u64 {
        self.clock.get() / 1000
    }

    fn wait(&mut self, ms: u64) {
        for _ in 0..ms * 1000 / STEP_US {
            self.clock.set(self.clock.get() + STEP_US);
            self.room.borrow_mut().now_ms = self.now_ms();
            let _ = self
                .task
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            let mut out = String::new();
            if self.whiskers.poll(self.now_ms(), &mut out).is_some() {
                self.events.push(serde_json::from_str(&out).unwrap());
            }
        }
    }

    fn set(&mut self, change: impl FnOnce(&mut World)) {
        change(&mut self.room.borrow_mut());
    }

    fn read(&mut self, tool: &str) -> Result<Value, CallError> {
        let meta = CallMeta {
            now_ms: self.now_ms(),
            ..CallMeta::default()
        };
        let mut out = String::new();
        self.whiskers
            .call(tool, &mut std::iter::empty(), meta, &mut out)?;
        Ok(serde_json::from_str(&out).unwrap())
    }

    /// Time until it feels something.
    fn starts(&mut self) -> u64 {
        let since = self.now_ms();
        while self.read("read_state").is_err() {
            self.wait(10);
            assert!(self.now_ms() < since + 20_000, "it doesn't start");
        }
        self.now_ms() - since
    }
}

#[test]
fn it_starts_and_feels() {
    let mut s = setup(UPRIGHT);
    let took = s.starts();
    // The firmware alone needs 1.9 seconds.
    assert!((2000..4000).contains(&took), "{took} ms");
    s.wait(1000);
    let state = s.read("read_state").unwrap();
    assert_eq!(
        (&state["zones"], &state["where"]),
        (&64.into(), &"middle".into())
    );
    assert!(
        (110..=125).contains(&state["nearest_cm"].as_u64().unwrap()),
        "{state}"
    );

    // Past the end of the counter for frames.
    s.set(|w| w.object = Some(OBJECT));
    s.wait(60_000);
    assert_eq!(s.events.len(), 1, "{:?}", s.events);
    assert_eq!(s.events[0]["change"], "closer");
    assert_eq!(s.read("read_state").unwrap()["age_s"], 0);
}

#[test]
fn nothing_and_unsure_arrive() {
    let mut s = setup(UPRIGHT);
    s.set(|w| w.wall_cm = None);
    s.starts();
    let state = s.read("read_state").unwrap();
    assert_eq!(state["feels"], "nothing", "{state}");
    s.set(|w| w.wall_cm = Some(355.0));
    s.wait(1000);
    assert!(s.read("read_state").unwrap()["unsure_zones"].as_u64() > Some(20));
}

#[test]
fn directions() {
    let up = Object {
        up_cm: 15.0,
        ..OBJECT
    };
    let top_right = Object {
        right_cm: 15.0,
        size_cm: 10.0,
        ..up
    };
    for (turns, mirrored, place, corner) in [
        (0, false, "top", "top_right"),
        (1, false, "right", "bottom_right"),
        (2, false, "bottom", "bottom_left"),
        (3, false, "left", "top_left"),
        (0, true, "top", "top_left"),
        (1, true, "left", "bottom_left"),
    ] {
        let mut s = setup(Mount { turns, mirrored });
        s.set(|w| w.object = Some(up));
        s.starts();
        assert_eq!(s.read("read_state").unwrap()["where"], place, "{turns}");
        s.set(|w| w.object = Some(top_right));
        s.wait(1000);
        assert_eq!(s.read("read_state").unwrap()["where"], corner, "{turns}");
    }
}

#[test]
fn it_can_be_disconnected() {
    let mut s = setup(UPRIGHT);
    s.set(|w| w.fault = Fault::NoAnswer);
    s.wait(5000);
    assert_eq!(s.read("read_state"), Err(CallError::Transmit));
    s.set(|w| w.fault = Fault::None);
    assert!(s.starts() < 5000);

    // While the firmware is on its way, too.
    for ms in [3000, 1000, 1500] {
        s.set(|w| w.fault = Fault::NoAnswer);
        s.wait(3100);
        assert_eq!(s.read("read_state"), Err(CallError::Transmit));
        s.set(|w| w.fault = Fault::None);
        s.wait(ms);
    }
    assert!(s.starts() < 5000);
    s.wait(3000);
    assert_eq!(s.read("read_state").unwrap()["feels"], "something");
    assert_eq!(s.events, [] as [Value; 0], "nothing has moved");
}

/// Then it still answers, but it has lost its firmware.
#[test]
fn a_moment_without_power() {
    let mut s = setup(UPRIGHT);
    s.starts();
    s.wait(2000);
    s.blackout.set(true);
    s.wait(3500);
    assert_eq!(s.read("read_state"), Err(CallError::Transmit));
    assert!(s.starts() < 3000);
}
