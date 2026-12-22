//! Two sectors of the `nvs` partition, which nothing else here uses. New firmware
//! leaves them as they are.
//!
//! Writing takes over 4 KB of stack, so don't do it in an interrupt.

use core::cell::RefCell;

use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use esp_bootloader_esp_idf::partitions::{
    DataPartitionSubType, PARTITION_TABLE_MAX_LEN, PartitionType, read_partition_table,
};
use esp_hal::peripherals::FLASH;
use esp_storage::FlashStorage;

static STORAGE: Mutex<CriticalSectionRawMutex, RefCell<Option<FlashStorage<'static>>>> =
    Mutex::new(RefCell::new(None));

/// Flash access needs this alignment. Otherwise it goes through a buffer.
#[repr(align(4))]
#[derive(Clone, Copy)]
pub struct Aligned<const N: usize>(pub [u8; N]);

/// One sector. The lengths must be multiples of four.
pub struct Sector {
    address: u32,
}

/// What they are for.
pub struct Sectors {
    /// The network, the token and the key.
    pub settings: Sector,
    /// The pH meter's calibration.
    pub record: Sector,
}

/// Find them. Nothing if the board has no usable `nvs` partition.
pub fn sectors(flash: FLASH<'static>) -> Option<Sectors> {
    let mut flash = FlashStorage::new(flash);
    let mut table = [0; PARTITION_TABLE_MAX_LEN];
    let nvs = PartitionType::Data(DataPartitionSubType::Nvs);
    let table = read_partition_table(&mut flash, &mut table).ok()?;
    let nvs = table.find_partition(nvs).ok()??;
    STORAGE.lock(|storage| storage.replace(Some(flash)));
    let size = FlashStorage::SECTOR_SIZE;
    (nvs.len() >= 2 * size).then(|| Sectors {
        settings: Sector {
            address: nvs.offset(),
        },
        record: Sector {
            address: nvs.offset() + nvs.len() - size,
        },
    })
}

impl Sector {
    fn with<T>(&self, f: impl FnOnce(&mut FlashStorage<'static>) -> Option<T>) -> Option<T> {
        STORAGE.lock(|storage| f(storage.borrow_mut().as_mut()?))
    }

    /// The first bytes.
    pub fn read<const N: usize>(&self) -> Option<Aligned<N>> {
        let mut bytes = Aligned([0; N]);
        self.with(|flash| flash.read_nor(self.address, &mut bytes.0).ok())?;
        Some(bytes)
    }

    /// Returns whether it worked.
    pub fn erase(&self) -> bool {
        let end = self.address + FlashStorage::SECTOR_SIZE;
        self.with(|flash| flash.erase(self.address, end).ok())
            .is_some()
    }

    /// Write to an erased sector. Returns whether it worked.
    pub fn write<const N: usize>(&self, bytes: &Aligned<N>) -> bool {
        self.with(|flash| flash.write_nor(self.address, &bytes.0).ok())
            .is_some()
            && self.read::<N>().is_some_and(|read| read.0 == bytes.0)
    }
}
