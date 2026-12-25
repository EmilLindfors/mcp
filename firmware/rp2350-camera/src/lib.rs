//! The Arducam Mega as the camera of [`camera::Photographer`].
//!
//! A picture takes up to a few seconds, so the camera has its own task. There is
//! memory for one picture, which the task and the device pass to each other. So nobody
//! can change a picture while it's being sent.
#![no_std]
#![forbid(unsafe_code)]

mod mega;

use core::cell::Cell;

use camera::{Camera, Problem, Shot, Size};
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embedded_hal::digital::OutputPin;
use embedded_hal_async::delay::DelayNs;
use embedded_hal_async::spi::SpiDevice;
use mega::Mega;

/// Longest time to start the camera. Arducam says within a second.
const START_MS: u32 = 2000;
/// Longest time to take a picture and read it.
const SHOOT_MS: u32 = 6000;
/// Time until it tries again to start a camera that doesn't answer.
const RETRY_MS: u32 = 500;
/// How often it checks that the camera is still there.
const CHECK_MS: u32 = 1000;

type Buffer = &'static mut [u8];

/// Between the task with the camera and the one with the device.
pub struct Link {
    answers: Mutex<CriticalSectionRawMutex, Cell<Option<bool>>>,
    asked: Signal<CriticalSectionRawMutex, (Size, Buffer)>,
    taken: Signal<CriticalSectionRawMutex, (Buffer, Result<usize, Problem>)>,
}

impl Link {
    /// Before the start.
    #[expect(clippy::new_without_default, reason = "it belongs in a static")]
    pub const fn new() -> Self {
        Self {
            answers: Mutex::new(Cell::new(None)),
            asked: Signal::new(),
            taken: Signal::new(),
        }
    }

    fn set_answers(&self, answers: bool) {
        self.answers.lock(|cell| cell.set(Some(answers)));
    }
}

/// The camera, for the task with the device.
pub struct Remote {
    link: &'static Link,
    /// The task has the memory if there is none here.
    photo: Option<(Buffer, Result<usize, Problem>)>,
}

impl Remote {
    /// The largest picture has to fit into `buffer`.
    pub fn new(link: &'static Link, buffer: Buffer) -> Self {
        Self {
            link,
            photo: Some((buffer, Ok(0))),
        }
    }
}

impl Camera for Remote {
    fn answers(&mut self) -> Option<bool> {
        self.link.answers.lock(Cell::get)
    }

    fn take(&mut self, size: Size) {
        if let Some((buffer, _)) = self.photo.take() {
            self.link.asked.signal((size, buffer));
        }
    }

    fn check(&mut self) -> Shot {
        if self.photo.is_none() {
            self.photo = self.link.taken.try_take();
        }
        match self.photo {
            None => Shot::Busy,
            Some((_, Ok(_))) => Shot::Ready,
            Some((_, Err(problem))) => Shot::Failed(problem),
        }
    }

    fn jpeg(&self) -> &[u8] {
        match &self.photo {
            Some((buffer, Ok(len))) => &buffer[..*len],
            _ => &[],
        }
    }
}

async fn within<D: DelayNs, T>(
    ms: u32,
    mut delay: D,
    work: impl Future<Output = Result<T, Problem>>,
) -> Result<T, Problem> {
    match select(work, delay.delay_ms(ms)).await {
        Either::First(result) => result,
        Either::Second(()) => Err(Problem::NoAnswer),
    }
}

/// Take pictures forever, when asked to. `light` is on meanwhile, so that people can
/// see it. The camera can be connected at any time, and is started again if something
/// goes wrong.
pub async fn photograph<S: SpiDevice, D: DelayNs>(
    mut spi: S,
    delay: impl Fn() -> D,
    mut light: impl OutputPin,
    link: &Link,
) -> ! {
    let _ = light.set_low();
    loop {
        match within(START_MS, delay(), Mega::start(&mut spi, delay())).await {
            Ok(mut mega) => {
                link.set_answers(true);
                let problem = serve(&mut mega, &delay, &mut light, link).await;
                // Anything else may be put right by a new start.
                if problem == Problem::NoAnswer {
                    link.set_answers(false);
                }
            }
            Err(problem) => {
                link.set_answers(false);
                if let Some((_, buffer)) = link.asked.try_take() {
                    link.taken.signal((buffer, Err(problem)));
                }
                delay().delay_ms(RETRY_MS).await;
            }
        }
    }
}

/// Returns if the camera has to be started again.
async fn serve<S: SpiDevice, D: DelayNs>(
    mega: &mut Mega<S, D>,
    delay: &impl Fn() -> D,
    light: &mut impl OutputPin,
    link: &Link,
) -> Problem {
    loop {
        match select(link.asked.wait(), delay().delay_ms(CHECK_MS)).await {
            Either::First((size, buffer)) => {
                let _ = light.set_high();
                let result = within(SHOOT_MS, delay(), mega.shoot(size, buffer)).await;
                let _ = light.set_low();
                link.taken.signal((buffer, result));
                match result {
                    Ok(_) | Err(Problem::TooLarge) => {}
                    Err(problem) => return problem,
                }
            }
            Either::Second(()) => {
                if let Err(problem) = within(CHECK_MS, delay(), mega.check()).await {
                    return problem;
                }
            }
        }
    }
}
