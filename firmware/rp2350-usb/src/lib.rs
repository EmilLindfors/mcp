//! A device on an RP2350 board, for `mcp-gateway` on a computer. It looks like a USB
//! serial port, which carries binary frames, so nothing else may write to it.
#![no_std]
#![forbid(unsafe_code)]

use core::fmt::Write;

use embassy_executor::Spawner;
use embassy_futures::select::{Either, select};
use embassy_rp::peripherals::USB;
use embassy_rp::{Peri, bind_interrupts, usb};
use embassy_time::{Duration, Instant, Timer, with_timeout};
use embassy_usb::class::cdc_acm::{CdcAcmClass, State};
use embassy_usb::{Builder, UsbDevice};
use mcp_device::device::Device;
use mcp_device::json::SliceWriter;
use mcp_serial::DeviceLink;
use static_cell::StaticCell;

bind_interrupts!(struct Irqs {
    USBCTRL_IRQ => usb::InterruptHandler<USB>;
});

type Driver = usb::Driver<'static, USB>;
type Link = DeviceLink<2048, 256>;

/// How long a computer that doesn't read may keep the device waiting.
const USB_TIMEOUT: Duration = Duration::from_millis(50);
const PACKET: u16 = 64;

/// Time since the start.
pub fn now_ms() -> u64 {
    Instant::now().as_millis()
}

/// The chip's own number, so that a computer can tell boards apart.
fn serial_number() -> &'static str {
    static TEXT: StaticCell<[u8; 16]> = StaticCell::new();
    let mut w = SliceWriter::new(TEXT.init([0; 16]));
    let id = embassy_rp::otp::get_chipid().unwrap_or(0);
    let _ = write!(w, "{id:016x}");
    w.finish().unwrap_or("0")
}

fn usb_serial(
    usb: Driver,
    product: &'static str,
) -> (UsbDevice<'static, Driver>, CdcAcmClass<'static, Driver>) {
    static CONFIG: StaticCell<[u8; 256]> = StaticCell::new();
    static BOS: StaticCell<[u8; 256]> = StaticCell::new();
    static CONTROL: StaticCell<[u8; 64]> = StaticCell::new();
    static STATE: StaticCell<State> = StaticCell::new();

    // Raspberry Pi's numbers for a serial port on these chips.
    let mut config = embassy_usb::Config::new(0x2e8a, 0x000a);
    config.manufacturer = Some("mcp");
    config.product = Some(product);
    config.serial_number = Some(serial_number());
    config.max_power = 200; // mA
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

/// Run the device. `product` is its name on USB. Call it only once.
pub async fn serve(
    spawner: Spawner,
    usb: Peri<'static, USB>,
    product: &'static str,
    device: &mut impl Device,
) -> ! {
    let (usb, mut port) = usb_serial(usb::Driver::new(usb, Irqs), product);
    spawner.spawn(run_usb(usb).expect("it is only started once"));

    let mut link = Link::new();
    let mut out = [0; Link::OUT_LEN];
    let mut packet = [0; PACKET as usize];
    loop {
        let tick = Timer::after_millis(5);
        match select(port.read_packet(&mut packet), tick).await {
            Either::First(Ok(n)) => {
                for &byte in &packet[..n] {
                    if let Some(n) = link.push(device, byte, now_ms(), &mut out) {
                        send(&mut port, &out[..n]).await;
                    }
                }
            }
            // Without a computer, the device goes on.
            Either::First(Err(_)) => Timer::after_millis(5).await,
            Either::Second(()) => {}
        }
        if let Some(n) = link.poll(device, now_ms(), &mut out) {
            send(&mut port, &out[..n]).await;
        }
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    cortex_m::peripheral::SCB::sys_reset()
}
