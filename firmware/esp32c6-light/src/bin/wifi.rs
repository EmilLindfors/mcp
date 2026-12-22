//! ESP32-C6 RGB light that serves MCP over WiFi by itself, at
//! `https://<address>/mcp`. No computer is needed. It prints its address on the
//! USB serial port.
//!
//! It isn't on the network until `board-setup` on a computer has set it up over
//! USB. Then it makes its own key and token. See the README.
//!
//! With `--features bench`, it has tools for setting up I2C sensors instead of the
//! light. With `--features ph`, it's a pH meter.
#![no_std]
#![no_main]
// For the types of the TLS tasks.
#![recursion_limit = "256"]

use core::cell::RefCell;

use embassy_executor::Spawner;
use embassy_net::{DhcpConfig, Runner, Stack, StackResources};
use embassy_sync::blocking_mutex::Mutex;
use embassy_time::{Duration, Timer};
use esp_hal::clock::CpuClock;
use esp_hal::interrupt::Priority;
use esp_hal::ram;
use esp_hal::rng::{Rng, Trng, TrngSource};
use esp_hal::sync::RawPriorityLimitedMutex;
use esp_hal::timer::timg::TimerGroup;
use esp_println::println;
use esp_radio::wifi::sta::StationConfig;
use esp_radio::wifi::{
    AuthenticationMethodConfig, Config as WifiConfig, ControllerConfig, Interface, WifiController,
};
use esp_rtos::embassy::InterruptExecutor;
#[cfg(feature = "ph")]
use esp32c6_light::flash::Sector;
use esp32c6_light::now_ms;
use mbedtls_rs::{
    Certificate, Credentials, PrivateKey, ServerSessionConfig, SessionConfig, Tls, TlsVersion, X509,
};
use mbedtls_rs_sys_esp::EspAccel;
use mcp_device::device::Device;
use mcp_embedded::Server;
use mcp_embedded::http::Config;
use mcp_embedded::net::{Connection, Service};
use static_cell::StaticCell;
use tinyrlibc as _;

esp_bootloader_esp_idf::esp_app_desc!();

/// Clients that are served at the same time. Each needs heap for TLS.
const CONNECTIONS: usize = 3;
const TLS_HEAP: usize = CONNECTIONS * 56 * 1024;

/// The network waits while the device is polled, not the other way around.
const DEVICE_PRIORITY: Priority = Priority::Priority1;

#[cfg(not(any(feature = "bench", feature = "ph")))]
type Served = esp32c6_light::Light;
#[cfg(feature = "bench")]
type Served = esp32c6_light::Bench;
#[cfg(feature = "ph")]
type Served = esp32c6_light::ph::Meter;

const HOSTNAME: &str = if cfg!(feature = "ph") {
    "ph-meter"
} else {
    "rgb-light"
};
/// One for DHCP, and for the time also DNS and UDP.
const OTHER_SOCKETS: usize = if cfg!(feature = "ph") { 3 } else { 1 };

type Shared = Mutex<RawPriorityLimitedMutex, RefCell<Server<Served>>>;
type SharedService = Service<'static, RawPriorityLimitedMutex, Served>;

#[esp_hal::main]
async fn main(spawner: Spawner) -> ! {
    let p = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    // For the WiFi driver and TLS. MCP itself doesn't use it.
    esp_alloc::heap_allocator!(#[ram(reclaimed)] size: 64 * 1024);
    esp_alloc::heap_allocator!(size: 36 * 1024 + TLS_HEAP);
    esp_rtos::start(TimerGroup::new(p.TIMG0).timer0, p.FROM_CPU_INTR0);

    let sectors =
        esp32c6_light::flash::sectors(p.FLASH).expect("an nvs partition, for the settings");
    let settings = esp32c6_light::setup::load(&sectors.settings);
    #[cfg(feature = "ph")]
    let record = {
        static RECORD: StaticCell<Sector> = StaticCell::new();
        &*RECORD.init(sectors.record)
    };

    #[cfg(not(any(feature = "bench", feature = "ph")))]
    let device = esp32c6_light::light(p.RMT, p.GPIO8, p.I2C0, p.GPIO6, p.GPIO7);
    #[cfg(feature = "bench")]
    let device = esp32c6_light::bench(p.I2C0, p.GPIO6, p.GPIO7);
    #[cfg(feature = "ph")]
    let device = esp32c6_light::ph::meter(record, p.I2C0, p.GPIO6, p.GPIO7);
    // Until this is dropped, the random numbers are fit for keys.
    let _entropy = TrngSource::new(p.RNG, p.ADC1);
    let random = |bytes: &mut [u8]| Rng::new().read(bytes);
    static SERVER: StaticCell<Shared> = StaticCell::new();
    let server: &'static Shared = SERVER.init(Mutex::const_new(
        RawPriorityLimitedMutex::new(DEVICE_PRIORITY),
        RefCell::new(Server::new(device, random)),
    ));

    // Setting up TLS keeps the processor busy for a while. The device goes on
    // meanwhile, because it runs in an interrupt.
    static EXECUTOR: StaticCell<InterruptExecutor<1>> = StaticCell::new();
    EXECUTOR
        .init(InterruptExecutor::new(p.FROM_CPU_INTR1))
        .start(DEVICE_PRIORITY)
        .spawn(run_device(server).expect("one task"));

    let mut accelerators = EspAccel::new()
        .with_sha(p.SHA)
        .with_rsa(p.RSA)
        .with_aes(p.AES)
        .with_ecc(p.ECC);
    let queues = accelerators.start();
    // SAFETY: nothing has used Mbed TLS yet, and `main` never returns, so this
    // stays in use for as long as Mbed TLS.
    let _hooks = unsafe { queues.hook() };

    static TRNG: StaticCell<Trng> = StaticCell::new();
    static TLS: StaticCell<Tls<'static>> = StaticCell::new();
    let trng = TRNG.init(Trng::try_new().expect("a source of entropy"));
    let tls: &'static Tls = TLS.init(Tls::new(trng).expect("the first"));

    let listen = esp32c6_light::setup::listen;
    let is_set_up = settings.is_some();
    spawner.spawn(listen(p.USB_DEVICE, sectors.settings, tls, is_set_up).expect("one task"));
    let Some(settings) = settings else {
        core::future::pending().await
    };

    let station = StationConfig::default()
        .with_ssid(settings.ssid.try_into().expect("checked by setup"))
        .with_authentication(AuthenticationMethodConfig::Wpa2Personal(
            settings.password.try_into().expect("checked by setup"),
        ));
    let interface = Interface::station();
    let mut controller = WifiController::new(
        p.WIFI,
        ControllerConfig::default().with_initial_config(WifiConfig::Station(station)),
    )
    .expect("WiFi");
    // In quarters of a dBm. The router may not hear the default, 5 dBm. Above
    // 16 dBm, some boards can't log in.
    if let Err(e) = controller.set_max_tx_power(60) {
        println!("Low WiFi power: {e:?}");
    }

    let mut dhcp = DhcpConfig::default();
    dhcp.hostname = HOSTNAME.try_into().ok();
    let rng = Rng::new();
    let seed = u64::from(rng.random()) << 32 | u64::from(rng.random());
    static RESOURCES: StaticCell<StackResources<{ CONNECTIONS + OTHER_SOCKETS }>> =
        StaticCell::new();
    let (stack, runner) = embassy_net::new(
        interface,
        embassy_net::Config::dhcpv4(dhcp),
        RESOURCES.init(StackResources::new()),
        seed,
    );

    static TLS_CONFIG: StaticCell<SessionConfig<'static>> = StaticCell::new();
    static SERVICE: StaticCell<SharedService> = StaticCell::new();
    let credentials = Credentials {
        certificate: Certificate::new_no_copy(settings.certificate).expect("a valid certificate"),
        private_key: PrivateKey::new(X509::DER(settings.key), None).expect("a valid key"),
    };
    let tls_config = TLS_CONFIG.init(SessionConfig::Server(ServerSessionConfig {
        min_version: TlsVersion::Tls1_3,
        ..ServerSessionConfig::new(credentials.into())
    }));
    let service = SERVICE.init(Service {
        config: Config {
            path: "/mcp",
            token: settings.token,
        },
        server,
        now_ms,
        port: 443,
        timeout: Duration::from_secs(10),
    });

    spawner.spawn(stay_connected(controller).expect("one task"));
    spawner.spawn(network(runner).expect("one task"));
    spawner.spawn(tell_address(stack).expect("one task"));
    #[cfg(feature = "ph")]
    {
        spawner.spawn(esp32c6_light::ph::keep_records(record).expect("one task"));
        spawner.spawn(esp32c6_light::ph::keep_time(stack).expect("one task"));
    }
    for _ in 0..CONNECTIONS {
        spawner.spawn(serve(stack, service, tls, tls_config).expect("enough tasks"));
    }
    core::future::pending().await
}

#[embassy_executor::task]
async fn run_device(server: &'static Shared) {
    loop {
        // Clients read the state, so its events aren't sent anywhere.
        server.lock(|server| {
            let mut server = server.borrow_mut();
            while server.device_mut().poll(now_ms(), &mut Discard).is_some() {}
        });
        Timer::after_millis(5).await;
    }
}

/// Refuses everything, so that the device stops formatting at once. That would
/// take 2 KB of stack, and in an interrupt it's the stack of any other task.
struct Discard;

impl core::fmt::Write for Discard {
    fn write_str(&mut self, _: &str) -> core::fmt::Result {
        Err(core::fmt::Error)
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
            println!("https://{}/mcp", config.address.address());
        }
        stack.wait_config_down().await;
    }
}

#[embassy_executor::task(pool_size = CONNECTIONS)]
async fn serve(
    stack: Stack<'static>,
    service: &'static SharedService,
    tls: &'static Tls<'static>,
    tls_config: &'static SessionConfig<'static>,
) {
    let mut connection = Connection::<4096, 1024>::new();
    connection.serve_tls(stack, service, tls, tls_config).await
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("{info}");
    esp_hal::system::software_reset()
}
