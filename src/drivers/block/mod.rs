//! Блочный слой: virtio-blk (QEMU virt) и заготовка UFS (SM6375).
//!
//! Драйвер работает синхронно: запросы сериализуются спинлоком, прерывания
//! не используются (polling used-ring). Это достаточно для загрузки ФС и
//! тестов; позже IRQ можно добавить без изменения API.
pub mod virtio_blk;

use crate::fdt::Fdt;
use crate::sync::SpinLock;

pub const SECTOR_SIZE: usize = 512;
pub const MAX_SECTORS_PER_REQ: usize = 8;

/// Устройство, которое умеет читать/писать секторы 512 байт.
pub trait BlockDevice {
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), &'static str>;
    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), &'static str>;
    fn capacity_sectors(&self) -> u64;
}

static DEV: SpinLock<Option<virtio_blk::VirtioBlk>> = SpinLock::new(None);
static INITED: SpinLock<bool> = SpinLock::new(false);
/// UFS выбран как backend (реальный SM6375).
static USE_UFS: SpinLock<bool> = SpinLock::new(false);

/// Найти virtio-mmio block device в реестре и инициализировать его.
/// Вызывается после `mm::init`: MMIO маппится здесь.
pub fn init(fdt: Option<&Fdt>) -> bool {
    let mut g = INITED.lock();
    if *g {
        return DEV.lock().is_some();
    }
    *g = true;
    let _ = fdt;
    // Реестр уже содержит все virtio-mmio узлы; перебираем их, пока не
    // встретим device_id = 2 (block).
    let mut i = 0;
    while let Some(d) = crate::drivers::registry::find(crate::drivers::registry::DriverId::VirtioMmio, i) {
        if d.base != 0 && d.size != 0 {
            if let Some(dev) = virtio_blk::VirtioBlk::probe(d.base, d.size) {
                let cap = dev.capacity_sectors();
                crate::kprintln!(
                    "virtio-blk: {:#x} capacity {} sectors ({} MiB)",
                    d.base,
                    cap,
                    cap * SECTOR_SIZE as u64 >> 20
                );
                *DEV.lock() = Some(dev);
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Выбрать UFS как блочное устройство (после `ufs::init`).
pub fn use_ufs() {
    if crate::drivers::ufs::present() {
        *USE_UFS.lock() = true;
        crate::kprintln!(
            "block: using UFS ({} sectors)",
            crate::drivers::ufs::capacity_sectors()
        );
    }
}

pub fn present() -> bool {
    *USE_UFS.lock() || DEV.lock().is_some()
}

pub fn capacity_sectors() -> u64 {
    if *USE_UFS.lock() {
        crate::drivers::ufs::capacity_sectors()
    } else {
        DEV.lock().as_ref().map_or(0, |d| d.capacity_sectors())
    }
}

pub fn read(lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    if *USE_UFS.lock() {
        return crate::drivers::ufs::read_sectors(lba, buf);
    }
    let mut g = DEV.lock();
    g.as_mut().ok_or("no block device")?.read_sectors(lba, buf)
}

pub fn write(lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    if *USE_UFS.lock() {
        return crate::drivers::ufs::write_sectors(lba, buf);
    }
    let mut g = DEV.lock();
    g.as_mut().ok_or("no block device")?.write_sectors(lba, buf)
}

/// Быстрый самотест: прочитать сектор 0 и проверить, что драйвер жив.
/// Не сравнивает содержимое (диск может быть пустым).
pub fn selftest() -> bool {
    let mut buf = [0u8; SECTOR_SIZE];
    if let Err(e) = read(0, &mut buf) {
        crate::kprintln!("block selftest: FAILED read ({})", e);
        return false;
    }
    // Проверка записи на последнем секторе: сохранить, записать метку,
    // прочитать обратно, восстановить.
    let cap = capacity_sectors();
    if cap == 0 {
        return false;
    }
    let lba = cap - 1;
    let mut original = [0u8; SECTOR_SIZE];
    if read(lba, &mut original).is_err() {
        crate::kprintln!("block selftest: FAILED read last sector");
        return false;
    }
    let mut probe = [0u8; SECTOR_SIZE];
    probe[..8].copy_from_slice(b"MKBTEST!");
    if let Err(e) = write(lba, &probe) {
        crate::kprintln!("block selftest: FAILED write ({})", e);
        return false;
    }
    let mut back = [0u8; SECTOR_SIZE];
    let ok = read(lba, &mut back).is_ok() && &back[..8] == b"MKBTEST!";
    let _ = write(lba, &original);
    if ok {
        crate::kprintln!("block selftest: read/write ok ({} MiB)", cap * SECTOR_SIZE as u64 >> 20);
        true
    } else {
        crate::kprintln!("block selftest: FAILED write verification");
        false
    }
}
