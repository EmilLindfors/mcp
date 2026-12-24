use core::cell::RefCell;
use core::fmt::Write;
use core::future::Future;
use core::pin::pin;
use core::task::{Context, Poll, Waker};

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_rp::i2c::{self, I2c};
use embassy_rp::peripherals::{I2C0, USB};
use embassy_rp::{bind_interrupts, usb};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
use embassy_usb::{Builder, UsbDevice};
use embedded_hal::i2c::{ErrorKind, ErrorType, Operation};
use mcp_device::json::SliceWriter;
use mcp_serial::DeviceLink;
use rp2350_eye::{Bus, Chip};
use spectral_eye::Eye;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    I2C0_IRQ => i2c::InterruptHandler<I2C0>;
    USBCTRL_IRQ => usb::InterruptHandler<USB>;
});

type Driver = usb::Driver<'static, USB>;
type Link = DeviceLink<2048, 256>;

/// Longest message on the I2C bus takes 1 ms.
const I2C_TIMEOUT: Duration = Duration::from_millis(5);
/// How long a computer that doesn't read may keep the eye waiting.
const USB_TIMEOUT: Duration = Duration::from_millis(50);
const PACKET: u16 = 64;

fn now_ms() -> u64 {
    Instant::now().as_millis()
}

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

/// The chip's own number, so that a computer can tell boards apart.
fn serial_number() -> &'static str {
    static TEXT: StaticCell<[u8; 16]> = StaticCell::new();
    let mut w = SliceWriter::new(TEXT.init([0; 16]));
    let id = embassy_rp::otp::get_chipid().unwrap_or(0);
    let _ = write!(w, "{id:016x}");
    w.finish().unwrap_or("0")
}

fn usb_serial(usb: Driver) -> (UsbDevice<'static, Driver>, CdcAcmClass<'static, Driver>) {
    static CONFIG: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS: StaticCell<[u8; 256]> = StaticCell::new();
    static CONTROL: StaticCell<[u8; 64]> = StaticCell::new();
    static STATE: StaticCell<State> = StaticCell::new();

    // Raspberry Pi's numbers for a serial port on these chips.
    let mut config = embassy_usb::Config::new(0x2e8a, 0x000a);
    config.manufacturer = Some("mcp");
    config.product = Some("Spectral eye");
    config.serial_number = Some(serial_number());
    config.max_power = 100;
    let mut builder = Builder::new(
        usb,
        config,
        CONFIG.init([0; 256]),
        BOS.init([0; 256]),
        &mut [],
        CONTROL.init([0; 64]),
    );
    let class = CdcAcmClass::new(&mut builder, STATE.init(State::new()), PACKET);
    (builder.build(), class)
}

#[embassy_executor::task]
async fn run_usb(mut usb: UsbDevice<'static, Driver>) -> ! {
    usb.run().await
}

/// Drops the rest if nobody reads it. The gateway then reports that it got no
/// answer.
async fn send(port: &mut CdcAcmClass<'static, Driver>, bytes: &[u8]) {
    let write = async {
        for packet in bytes.chunks(usize::from(PACKET)) {
            port.write_packet(packet).await?;
        }
        // A full packet says that more will follow.
        if bytes.len().is_multiple_of(usize::from(PACKET)) {
            port.write_packet(&[]).await?;
        }
        Ok::<_, embassy_usb::driver::EndpointError>(())
    };
    let _ = with_timeout(USB_TIMEOUT, write).await;
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());

    let mut config = i2c::Config::default();
    config.frequency = 400_000;
    let i2c = I2c::new_async(p.I2C0, p.PIN_5, p.PIN_4, Irqs, config);
    let bus = RefCell::new(Impatient(i2c));
    let mut eye = Eye::new(Chip::new(Bus(&bus), now_ms));

    let (usb, mut port) = usb_serial(usb::Driver::new(p.USB, Irqs));
    spawner.spawn(run_usb(usb).expect("it is only started once"));

    let mut link = Link::new();
    let mut out = [0; Link::OUT_LEN];
    let mut packet = [0; PACKET as usize];
    loop {
        let tick = Timer::after_millis(5);
        match select(port.read_packet(&mut packet), tick).await {
            Either::First(Ok(n)) => {
                for &byte in &packet[..n] {
                    if let Some(n) = link.push(&mut eye, byte, now_ms(), &mut out) {
                        send(&mut port, &out[..n]).await;
                    }
                }
            }
            // Without a computer, the eye goes on.
            Either::First(Err(_)) => Timer::after_millis(5).await,
            Either::Second(()) => {}
        }
        if let Some(n) = link.poll(&mut eye, now_ms(), &mut out) {
            send(&mut port, &out[..n]).await;
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}
