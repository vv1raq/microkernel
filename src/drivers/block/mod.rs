//! Block layer: virtio-blk (QEMU virt) and a UFS stub (SM6375).
//!
//! The driver is synchronous: requests are serialized by a spinlock and
//! interrupts are not used (polling the used ring). This is sufficient for
//! loading a filesystem and tests; IRQs can be added later without changing the API.
pub mod virtio_blk;

use crate::fdt::Fdt;
use crate::sync::SpinLock;

pub const SECTOR_SIZE: usize = 512;
pub const MAX_SECTORS_PER_REQ: usize = 8;

/// A device that can read and write 512-byte sectors.
pub trait BlockDevice {
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), &'static str>;
    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), &'static str>;
    fn capacity_sectors(&self) -> u64;
}

static DEV: SpinLock<Option<virtio_blk::VirtioBlk>> = SpinLock::new(None);
static INITED: SpinLock<bool> = SpinLock::new(false);
/// UFS is selected as the backend (real SM6375).
static USE_UFS: SpinLock<bool> = SpinLock::new(false);
/// Offset and size of the selected GPT partition (in 512-byte sectors).
static PART_OFFSET: SpinLock<u64> = SpinLock::new(0);
static PART_SECTORS: SpinLock<u64> = SpinLock::new(0);

#[derive(Clone, Copy)]
pub struct Partition {
    pub index: u32,
    pub first_lba: u64,
    pub sectors: u64,
    pub name: [u8; 37],
}

fn pname(p: &Partition) -> &str {
    let n = p.name.iter().position(|&b| b == 0).unwrap_or(37);
    core::str::from_utf8(&p.name[..n]).unwrap_or("")
}

fn raw_read(lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    if *USE_UFS.lock() {
        return crate::drivers::ufs::read_sectors(lba, buf);
    }
    let mut g = DEV.lock();
    g.as_mut().ok_or("no block device")?.read_sectors(lba, buf)
}

fn raw_write(lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    if *USE_UFS.lock() {
        return crate::drivers::ufs::write_sectors(lba, buf);
    }
    let mut g = DEV.lock();
    g.as_mut().ok_or("no block device")?.write_sectors(lba, buf)
}

/// Parse the GPT and return a partition by name (case-insensitive).
pub fn find_partition(name: &str) -> Option<Partition> {
    let mut hdr = [0u8; 512];
    raw_read(1, &mut hdr).ok()?;
    if &hdr[0..8] != b"EFI PART" {
        return None;
    }
    let entries_lba = u64::from_le_bytes(hdr[72..80].try_into().ok()?);
    let count = u32::from_le_bytes(hdr[80..84].try_into().ok()?) as usize;
    let esz = u32::from_le_bytes(hdr[84..88].try_into().ok()?) as usize;
    if esz < 128 || esz > 512 || count == 0 || count > 256 {
        return None;
    }
    let per_sector = 512 / esz;
    let mut sector = [0u8; 512];
    let mut cur = u64::MAX;
    for i in 0..count {
        let lba = entries_lba + (i / per_sector) as u64;
        if lba != cur {
            raw_read(lba, &mut sector).ok()?;
            cur = lba;
        }
        let off = (i % per_sector) * esz;
        let e = &sector[off..off + 128];
        if e[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first = u64::from_le_bytes(e[32..40].try_into().ok()?);
        let last = u64::from_le_bytes(e[40..48].try_into().ok()?);
        let mut nm = [0u8; 37];
        for (k, c) in e[56..128].chunks_exact(2).enumerate() {
            if k == 36 {
                break;
            }
            let u = u16::from_le_bytes([c[0], c[1]]);
            if u == 0 {
                break;
            }
            nm[k] = if u < 128 { u as u8 } else { b'?' };
        }
        let p = Partition { index: i as u32 + 1, first_lba: first, sectors: last.saturating_sub(first) + 1, name: nm };
        if pname(&p).eq_ignore_ascii_case(name) {
            return Some(p);
        }
    }
    None
}

pub fn use_partition(p: Partition) {
    *PART_OFFSET.lock() = p.first_lba;
    *PART_SECTORS.lock() = p.sectors;
    crate::kprintln!(
        "block: rootfs partition {} '{}' lba {} ({} MiB)",
        p.index,
        pname(&p),
        p.first_lba,
        p.sectors * SECTOR_SIZE as u64 >> 20
    );
}

pub fn is_partition() -> bool {
    *PART_SECTORS.lock() != 0
}

/// Find the virtio-mmio block device in the registry and initialize it.
/// Called after `mm::init`: the MMIO region is mapped here.
pub fn init(fdt: Option<&Fdt>) -> bool {
    let mut g = INITED.lock();
    if *g {
        return DEV.lock().is_some();
    }
    *g = true;
    let _ = fdt;
    // The registry already contains all virtio-mmio nodes; iterate over them
    // until we find device_id = 2 (block).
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

/// Select UFS as the block device (after `ufs::init`).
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

/// Select the rootfs partition from the bootarg `root=PARTLABEL=name`
/// or find `userdata`/`rootfs`/`linux` in the GPT.
pub fn select_rootfs(bootargs: Option<&str>) {
    let mut want = None;
    if let Some(args) = bootargs {
        if let Some(pos) = args.find("root=PARTLABEL=") {
            let s = &args[pos + 15..];
            let end = s.find(' ').unwrap_or(s.len());
            want = Some(&s[..end]);
        }
    }
    let names = [want.unwrap_or(""), "rootfs", "linux", "userdata"];
    for n in names {
        if n.is_empty() {
            continue;
        }
        if let Some(p) = find_partition(n) {
            use_partition(p);
            return;
        }
    }
    if let Some(p) = find_partition("userdata") {
        use_partition(p);
    }
}

pub fn capacity_sectors() -> u64 {
    if *PART_SECTORS.lock() != 0 {
        return *PART_SECTORS.lock();
    }
    if *USE_UFS.lock() {
        crate::drivers::ufs::capacity_sectors()
    } else {
        DEV.lock().as_ref().map_or(0, |d| d.capacity_sectors())
    }
}

pub fn read(lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    let off = *PART_OFFSET.lock();
    raw_read(lba + off, buf)
}

pub fn write(lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    let off = *PART_OFFSET.lock();
    raw_write(lba + off, buf)
}

/// Quick self-test: read sector 0 and verify that the driver is alive.
/// Does not compare contents (the disk may be empty).
pub fn selftest() -> bool {
    let mut buf = [0u8; SECTOR_SIZE];
    if let Err(e) = read(0, &mut buf) {
        crate::kprintln!("block selftest: FAILED read ({})", e);
        return false;
    }
    // Write check on the last sector: save it, write a marker,
    // read it back, then restore.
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
