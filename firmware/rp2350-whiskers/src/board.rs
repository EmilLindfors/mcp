use embassy_executor::Spawner;
use embassy_rp::bind_interrupts;
use embassy_rp::i2c::{self, I2c};
use embassy_rp::peripherals::I2C0;
use embassy_time::Delay;
use rp2350_usb::serve;
use rp2350_whiskers::{Latest, Mount, feel};
use whiskers::Whiskers;

/// How the sensor is mounted. See "Which way is up" in the README.
const MOUNT: Mount = Mount {
    turns: 0,
    mirrored: false,
};

bind_interrupts!(struct Irqs {
    I2C0_IRQ => i2c::InterruptHandler<I2C0>;
});

static LATEST: Latest = Latest::new();

#[embassy_executor::task]
async fn run_sensor(i2c: I2c<'static, I2C0, i2c::Async>) -> ! {
    feel(i2c, || Delay, MOUNT, &LATEST).await
}

#[embassy_executor::main]
async fn main(spawner: Spawner) {
    let p = embassy_rp::init(Default::default());

    let mut config = i2c::Config::default();
    config.frequency = 400_000;
    let i2c = I2c::new_async(p.I2C0, p.PIN_5, p.PIN_4, Irqs, config);
    spawner.spawn(run_sensor(i2c).expect("it is only started once"));

    let mut whiskers = Whiskers::new(&LATEST);
    serve(spawner, p.USB, "Whiskers", &mut whiskers).await
}
