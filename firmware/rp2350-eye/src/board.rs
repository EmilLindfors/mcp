use core::cell::RefCell;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, Waker};

use embassy_executor::Spawner;
use embassy_rp::bind_interrupts;
use embassy_rp::i2c::{self, I2c};
use embassy_rp::peripherals::I2C0;
use embassy_time::{Duration, Instant};
use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};
use rp2350_eye::{Bus, Chip};
use rp2350_usb::{now_ms, serve};
use spectral_eye::Eye;

bind_interrupts!(struct Irqs {
    I2C0_IRQ => i2c::InterruptHandler<I2C0>;
});

/// Longest message on the I2C bus takes 1 ms.
const I2C_TIMEOUT: Duration = Duration::from_millis(5);

/// The I2C bus, but it never waits forever, for example with a loose wire.
struct Impatient(I2c<'static, I2C0, i2c::Async>);

#[derive(Debug)]
struct Failed;

impl embedded_hal::i2c::Error for Failed {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

impl ErrorType for Impatient {
    type Error = Failed;
}

impl embedded_hal::i2c::I2c for Impatient {
    fn transaction(&mut self, address: u8, ops: &mut [Operation<'_>]) -> Result<(), Failed> {
        let end = Instant::now() + I2C_TIMEOUT;
        let mut transfer = pin!(embedded_hal_async::i2c::I2c::transaction(
            &mut self.0,
            address,
            ops
        ));
        let mut context = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(result) = transfer.as_mut().poll(&mut context) {
                return result.map_err(|_| Failed);
            }
            if Instant::now() > end {
                return Err(Failed);
            }
        }
    }
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());

    let mut config = i2c::Config::default();
    config.frequency = 400_000;
    let i2c = I2c::new_async(p.I2C0, p.PIN_5, p.PIN_4, Irqs, config);
    let bus = RefCell::new(Impatient(i2c));
    let mut eye = Eye::new(Chip::new(Bus(&bus), now_ms));
    serve(spawner, p.USB, "Spectral eye", &mut eye).await
}
