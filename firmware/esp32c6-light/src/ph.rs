//! The pH meter, with its record in flash memory and the time from the network.

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU32, Ordering};

use embassy_net::Stack;
use embassy_net::dns::DnsQueryType;
use embassy_net::udp::{PacketMetadata, UdpSocket};
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer, with_timeout};
use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
};
use esp_hal::Blocking;
use esp_hal::i2c::master::I2c;
use esp_hal::peripherals::{FLASH, GPIO6, GPIO7, I2C0};
use esp_hal::rng::Rng;
use esp_println::println;
use esp_storage::FlashStorage;
use ph_meter::{Config, Memory, PhMeter, RECORD, sntp};

/// The meter.
pub type Meter = PhMeter<I2c<'static, Blocking>, Flash>;

const SERVER: &str = match option_env!("NTP_SERVER") {
    Some(server) => server,
    None => "pool.ntp.org",
};
const EVERY_DAYS: Option<u16> = match option_env!("CALIBRATE_EVERY_DAYS") {
    Some(days) => match u16::from_str_radix(days, 10) {
        Ok(days) => Some(days),
        Err(_) => panic!("CALIBRATE_EVERY_DAYS must be a whole number"),
    },
    None => None,
};

/// When the chip started, in seconds since 1970. Zero if that isn't known.
static STARTED: AtomicU32 = AtomicU32::new(0);

fn unix_time() -> Option<u64> {
    match STARTED.load(Ordering::Relaxed) {
        0 => None,
        started => Some(u64::from(started) + crate::now_ms() / 1000),
    }
}

/// Flash access needs this alignment. Otherwise it goes through a buffer.
#[repr(align(4))]
#[derive(Clone, Copy)]
struct Aligned([u8; RECORD]);

/// One sector of the flash memory.
struct Sector {
    flash: FlashStorage<'static>,
    address: u32,
}

impl Sector {
    fn erase(&mut self) -> bool {
        let end = self.address + FlashStorage::SECTOR_SIZE;
        let mut left = Aligned([0; RECORD]);
        self.flash.erase(self.address, end).is_ok()
            && self.flash.read_nor(self.address, &mut left.0).is_ok()
            && left.0 == [0xff; RECORD]
    }
}

static SECTOR: Mutex<CriticalSectionRawMutex, RefCell<Option<Sector>>> =
    Mutex::new(RefCell::new(None));
/// A record that isn't written yet.
static UNWRITTEN: Mutex<CriticalSectionRawMutex, Cell<Option<Aligned>>> =
    Mutex::new(Cell::new(None));
static WRITE: Signal<CriticalSectionRawMutex, ()> = Signal::new();

/// Remembers the calibration.
pub struct Flash(());

impl Flash {
    /// Uses the last sector of the `nvs` partition, which nothing else here uses.
    fn new(flash: FLASH<'static>) -> Self {
        let mut flash = FlashStorage::new(flash);
        let mut table = [0; PARTITION_TABLE_MAX_LEN];
        let nvs = PartitionType::Data(DataPartitionSubType::Nvs);
        let found = read_partition_table(&mut flash, &mut table)
            .and_then(|table| table.find_partition(nvs))
            .ok()
            .flatten()
            .filter(|p| p.len() >= FlashStorage::SECTOR_SIZE);
        match found {
            Some(p) => {
                let address = p.offset() + p.len() - FlashStorage::SECTOR_SIZE;
                SECTOR.lock(|sector| sector.replace(Some(Sector { flash, address })));
            }
            None => println!("No nvs partition, so the pH meter can't be calibrated"),
        }
        Flash(())
    }
}

impl Memory for Flash {
    fn load(&mut self) -> [u8; RECORD] {
        let mut record = Aligned([0; RECORD]);
        let read = SECTOR.lock(|sector| {
            let mut sector = sector.borrow_mut();
            let sector = sector.as_mut()?;
            sector.flash.read_nor(sector.address, &mut record.0).ok()
        });
        read.map_or([0; RECORD], |()| record.0)
    }

    fn forget(&mut self) -> bool {
        UNWRITTEN.lock(|record| record.set(None));
        SECTOR.lock(|sector| sector.borrow_mut().as_mut().is_some_and(Sector::erase))
    }

    /// Leaves it to [`keep_records`], since writing takes more stack than an
    /// interrupt should.
    fn save(&mut self, record: &[u8; RECORD]) {
        UNWRITTEN.lock(|unwritten| unwritten.set(Some(Aligned(*record))));
        WRITE.signal(());
    }
}

/// Writes new records.
#[embassy_executor::task]
pub async fn keep_records() {
    loop {
        WRITE.wait().await;
        // `forget` can't come in between, since it isn't called in an interrupt.
        let Some(record) = UNWRITTEN.lock(Cell::take) else {
            continue;
        };
        let written = SECTOR.lock(|sector| {
            let mut sector = sector.borrow_mut();
            let Some(sector) = sector.as_mut() else {
                return false;
            };
            sector.erase() && sector.flash.write_nor(sector.address, &record.0).is_ok()
        });
        if !written {
            println!("The date of the calibration isn't saved");
        }
    }
}

/// Asks for the time once a day.
#[embassy_executor::task]
pub async fn keep_time(stack: Stack<'static>) {
    loop {
        stack.wait_config_up().await;
        let wait = match with_timeout(Duration::from_secs(10), ask_time(stack)).await {
            Ok(Some(now)) => {
                let started = now.saturating_sub(crate::now_ms() / 1000);
                STARTED.store(started.try_into().unwrap_or(0), Ordering::Relaxed);
                Duration::from_secs(24 * 60 * 60)
            }
            _ => {
                println!("No time from {SERVER}");
                Duration::from_secs(60)
            }
        };
        Timer::after(wait).await;
    }
}

async fn ask_time(stack: Stack<'static>) -> Option<u64> {
    let addresses = stack.dns_query(SERVER, DnsQueryType::A).await.ok()?;
    let server = (*addresses.first()?, 123);
    let (mut rx_meta, mut tx_meta) = ([PacketMetadata::EMPTY; 1], [PacketMetadata::EMPTY; 1]);
    let (mut rx, mut tx) = ([0; 128], [0; sntp::PACKET]);
    let mut socket = UdpSocket::new(stack, &mut rx_meta, &mut rx, &mut tx_meta, &mut tx);
    socket.bind(0).ok()?;
    let rng = Rng::new();
    let nonce = u64::from(rng.random()) << 32 | u64::from(rng.random());
    socket.send_to(&sntp::request(nonce), server).await.ok()?;
    let mut reply = [0; 128];
    loop {
        let (length, _) = socket.recv_from(&mut reply).await.ok()?;
        if let Some(now) = sntp::unix_time(&reply[..length], nonce) {
            return Some(now);
        }
    }
}

/// Get the meter ready. It takes its first reading when it's polled.
pub fn meter(
    flash: FLASH<'static>,
    i2c: I2C0<'static>,
    sda: GPIO6<'static>,
    scl: GPIO7<'static>,
) -> Meter {
    let config = Config {
        unix_time,
        calibrate_every_days: EVERY_DAYS,
    };
    PhMeter::new(crate::i2c_bus(i2c, sda, scl), Flash::new(flash), config)
}
