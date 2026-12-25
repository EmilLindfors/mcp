use camera::Photographer;
use embassy_executor::Spawner;
use embassy_rp::gpio::{Level, Output};
use embassy_rp::peripherals::{DMA_CH0, DMA_CH1, SPI0};
use embassy_rp::spi::{self, Spi};
use embassy_rp::{bind_interrupts, dma};
use embassy_time::Delay;
use embedded_hal_bus::spi::ExclusiveDevice;
use rp2350_camera::{Link, Remote, photograph};
use rp2350_usb::serve;
use static_cell::ConstStaticCell;

bind_interrupts!(struct Irqs {
    DMA_IRQ_0 => dma::InterruptHandler<DMA_CH0>, dma::InterruptHandler<DMA_CH1>;
});

type Mega = ExclusiveDevice<Spi<'static, SPI0, spi::Async>, Output<'static>, Delay>;

static LINK: Link = Link::new();
/// Most of the chip's 512 KB. It's enough for most pictures of 1600 x 1200.
static PICTURE: ConstStaticCell<[u8; 440 * 1024]> = ConstStaticCell::new([0; 440 * 1024]);

#[embassy_executor::task]
async fn run_camera(spi: Mega, light: Output<'static>) -> ! {
    photograph(spi, || Delay, light, &LINK).await
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());

    let mut config = spi::Config::default();
    config.frequency = 8_000_000; // The most that the camera can do.
    let bus = Spi::new(
        p.SPI0, p.PIN_18, p.PIN_19, p.PIN_16, p.DMA_CH0, p.DMA_CH1, Irqs, config,
    );
    let select = Output::new(p.PIN_17, Level::High);
    let Ok(spi) = ExclusiveDevice::new(bus, select, Delay);
    // The one on the board.
    let light = Output::new(p.PIN_25, Level::Low);
    spawner.spawn(run_camera(spi, light).expect("it is only started once"));

    let mut camera = Photographer::new(Remote::new(&LINK, PICTURE.take()));
    serve(spawner, p.USB, "Camera", &mut camera).await
}
