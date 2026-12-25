//! The VL53L5CX as the sensor of [`whiskers::Whiskers`].
//!
//! The sensor needs 84 KB of firmware from ST each time it gets power, which takes
//! about two seconds. So it has its own task, and the whiskers only ever see the
//! latest frame.
#![no_std]
#![forbid(unsafe_code)]

use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::i2c::I2c;
use vl53_8x8::{RangingMode, Resolution, ResultsData, TargetOrder};
use whiskers::{Frame, SIDE, Sensor, Zone};

/// Frames per second. The laser is on all the time, so fewer would be more exact.
const RATE_HZ: u8 = 5;
/// Frames between two corrections for the sensor's temperature: a minute.
const CORRECT_EVERY: u32 = 60 * RATE_HZ as u32;
/// Longest time to start the sensor.
const START_MS: u32 = 10_000;
/// Longest time to the next frame.
const FRAME_MS: u32 = 1000;
/// Time between two looks for a new frame.
const LOOK_MS: u32 = 10;
/// Time until it tries again to start a sensor that doesn't answer.
const RETRY_MS: u32 = 1000;

/// How the sensor is mounted.
#[derive(Debug, Clone, Copy)]
pub struct Mount {
    /// Quarter turns clockwise that the map needs, so that its top is up.
    pub turns: u8,
    /// Whether left and right have to be exchanged after that.
    pub mirrored: bool,
}

/// The latest frame, for the task with the whiskers.
pub struct Latest(Signal<CriticalSectionRawMutex, Frame>);

impl Latest {
    /// Without a frame yet.
    #[expect(clippy::new_without_default, reason = "it belongs in a static")]
    pub const fn new() -> Self {
        Self(Signal::new())
    }
}

impl Sensor for &Latest {
    fn take(&mut self) -> Option<Frame> {
        self.0.try_take()
    }
}

/// What the status of a measurement means, from table 4 of ST's manual UM2884.
fn zone(status: u8, mm: i16) -> Zone {
    match status {
        // Valid, perhaps of two things at once (9) or something new (6 and 10).
        5 | 6 | 9 | 10 => Zone::Mm(mm.max(0) as u16),
        255 => Zone::Nothing,
        _ => Zone::Unsure,
    }
}

fn frame(data: &ResultsData, mount: Mount) -> Frame {
    const LAST: usize = SIDE - 1;
    core::array::from_fn(|i| {
        let (mut row, mut column) = (i / SIDE, i % SIDE);
        if mount.mirrored {
            column = LAST - column;
        }
        for _ in 0..mount.turns % 4 {
            (row, column) = (LAST - column, row);
        }
        // The lens turns the picture around, so zone 0 is at the top right.
        let zone_id = row * SIDE + LAST - column;
        zone(data.target_status[zone_id], data.distance_mm[zone_id])
    })
}

/// Something went wrong, and the sensor has to be started again.
struct Failed;

impl<E> From<vl53_8x8::Error<E>> for Failed {
    fn from(_: vl53_8x8::Error<E>) -> Self {
        Self
    }
}

async fn within<D: DelayNs, T>(
    ms: u32,
    mut delay: D,
    work: impl Future<Output = Result<T, Failed>>,
) -> Result<T, Failed> {
    match select(work, delay.delay_ms(ms)).await {
        Either::First(result) => result,
        Either::Second(()) => Err(Failed),
    }
}

/// Measure forever. The sensor can be connected at any time, and is started again if
/// it stops answering.
pub async fn feel<I: I2c, D: DelayNs>(
    mut i2c: I,
    delay: impl Fn() -> D,
    mount: Mount,
    latest: &Latest,
) -> ! {
    loop {
        let Err(Failed) = measure(&mut i2c, &delay, mount, latest).await;
        delay().delay_ms(RETRY_MS).await;
    }
}

async fn measure<I: I2c, D: DelayNs>(
    i2c: &mut I,
    delay: &impl Fn() -> D,
    mount: Mount,
    latest: &Latest,
) -> Result<core::convert::Infallible, Failed> {
    let mut sensor = vl53_8x8::Sensor::new(i2c, delay());
    let start = async {
        sensor.init().await?;
        sensor.set_resolution(Resolution::Res8x8).await?;
        sensor.set_ranging_frequency_hz(RATE_HZ).await?;
        // Its laser is on all the time then, so it reaches farther.
        sensor.set_ranging_mode(RangingMode::Continuous).await?;
        // A finger in front of a wall counts, although the wall reflects more.
        sensor.set_target_order(TargetOrder::Closest).await?;
        sensor.set_vhv_repeat_count(CORRECT_EVERY).await?;
        sensor.start_ranging().await?;
        Ok(())
    };
    within(START_MS, delay(), start).await?;
    loop {
        let next = async {
            while !sensor.check_data_ready().await? {
                delay().delay_ms(LOOK_MS).await;
            }
            Ok(sensor.get_ranging_data().await?)
        };
        let data = within(FRAME_MS, delay(), next).await?;
        latest.0.signal(frame(&data, mount));
    }
}
