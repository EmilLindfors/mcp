//! ESP32-C6 RGB light that serves MCP over WiFi by itself, at
//! `http://<address>/mcp`. No computer is needed. It prints its address on the
//! USB serial port.
//!
//! The network and the token are built into the firmware:
//!
//! ```sh
//! WIFI_SSID=... WIFI_PASSWORD=... MCP_TOKEN=... \
//!     cargo run --release --features wifi --bin wifi
//! ```
//!
//! Requests aren't encrypted beyond what the WiFi network does. Anyone who can
//! listen on the network can read the token, so use it at home only, and never
//! open a port to it from the internet.
#![no_std]
#![no_main]

use core::cell::RefCell;

use embassy_executor::Spawner;
use embassy_net::{DhcpConfig, Runner, Stack, StackResources};
use embassy_time::{Duration, Timer};
use esp_hal::clock::CpuClock;
use esp_hal::ram;
use esp_hal::rng::Rng;
use esp_hal::timer::timg::TimerGroup;
use esp_println::println;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config as WifiConfig, ControllerConfig, Interface, WifiController,
};
use esp32c6_light::{Light, now_ms};
use mcp_device::device::Device;
use mcp_embedded::Server;
use mcp_embedded::http::{Access, Config};
use mcp_embedded::net::Connection;
use static_cell::StaticCell;

esp_bootloader_esp_idf::esp_app_desc!();

const SSID: &str = env!("WIFI_SSID");
const PASSWORD: &str = env!("WIFI_PASSWORD");
const TOKEN: &str = env!("MCP_TOKEN");
const _: () = assert!(TOKEN.len() >= 16, "MCP_TOKEN needs at least 16 characters");

const PORT: u16 = 80;
const CONFIG: Config = Config {
    path: "/mcp",
    access: Access::Token(TOKEN),
    origins: &[],
};
/// Clients that are served at the same time.
const CONNECTIONS: usize = 3;
/// For a whole request and its response.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Every task runs on the same thread, and none holds a borrow while it waits.
type Shared = &'static RefCell<Server<Light>>;

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    // For the WiFi driver. MCP itself doesn't use it.
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 36 * 1024);
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0, p.FROM_CPU_INTR0);

    let light = esp32c6_light::light(p.RMT, p.GPIO8, p.I2C0, p.GPIO6, p.GPIO7);
    static SERVER: StaticCell<RefCell<Server<Light>>> = StaticCell::new();
    // The hardware's random numbers are unpredictable while the radio is on,
    // and no client gets here without it.
    let random = |bytes: &mut [u8]| Rng::new().read(bytes);
    let server: Shared = SERVER.init(RefCell::new(Server::new(light, random)));

    let station = StationConfig::default()
        .with_ssid(SSID.try_into().expect("a valid WIFI_SSID"))
        .with_authentication(AuthenticationMethodConfig::Wpa2Personal(
            PASSWORD.try_into().expect("a valid WIFI_PASSWORD"),
        ));
    let interface = Interface::station();
    let controller = WifiController::new(
        p.WIFI,
        ControllerConfig::default().with_initial_config(WifiConfig::Station(station)),
    )
    .expect("WiFi");

    let mut dhcp = DhcpConfig::default();
    dhcp.hostname = "rgb-light".try_into().ok();
    let rng = Rng::new();
    let seed = u64::from(rng.random()) << 32 | u64::from(rng.random());
    // One more for DHCP.
    static RESOURCES: StaticCell<StackResources<{ CONNECTIONS + 1 }>> = StaticCell::new();
    let (stack, runner) = embassy_net::new(
        interface,
        embassy_net::Config::dhcpv4(dhcp),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    spawner.spawn(stay_connected(controller).expect("one task"));
    spawner.spawn(network(runner).expect("one task"));
    spawner.spawn(tell_address(stack).expect("one task"));
    for _ in 0..CONNECTIONS {
        spawner.spawn(serve(stack, server).expect("enough tasks"));
    }

    // The light goes on whatever the network does.
    loop {
        // Clients read the state, so its events aren't sent anywhere.
        while server
            .borrow_mut()
            .device_mut()
            .poll(now_ms(), &mut Discard)
            .is_some()
        {}
        Timer::after_millis(5).await;
    }
}

struct Discard;

impl core::fmt::Write for Discard {
    fn write_str(&mut self, _: &str) -> core::fmt::Result {
        Ok(())
    }
}

#[embassy_executor::task]
async fn network(mut runner: Runner<'static, Interface>) {
    runner.run().await
}

#[embassy_executor::task]
async fn stay_connected(mut controller: WifiController<'static>) {
    loop {
        match controller.connect_async().await {
            Ok(_) => {
                let _ = controller.wait_for_disconnect_async().await;
                println!("WiFi is gone");
            }
            Err(e) => println!("No WiFi: {e:?}"),
        }
        Timer::after_secs(5).await;
    }
}

#[embassy_executor::task]
async fn tell_address(stack: Stack<'static>) {
    loop {
        stack.wait_config_up().await;
        if let Some(config) = stack.config_v4() {
            println!("http://{}:{PORT}{}", config.address.address(), CONFIG.path);
        }
        stack.wait_config_down().await;
    }
}

#[embassy_executor::task(pool_size = CONNECTIONS)]
async fn serve(stack: Stack<'static>, server: Shared) {
    let mut connection = Connection::<4096, 1024>::new();
    connection
        .serve(stack, PORT, TIMEOUT, &CONFIG, server, now_ms)
        .await
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("{info}");
    esp_hal::system::software_reset()
}
