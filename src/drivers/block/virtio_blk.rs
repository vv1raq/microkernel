//! virtio-mmio block driver (modern + legacy transports).
//!
//! virtio 1.2 specification, split virtqueue, one request at a time.
//! The queue and bounce buffer live in physically contiguous PMM pages
//! (identity mapping, so PA == VA).
use super::{BlockDevice, MAX_SECTORS_PER_REQ, SECTOR_SIZE};
use crate::mm::{mmu, pmm};
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

// ---- virtio-mmio registers ----
const MAGIC: usize = 0x000;
const VERSION: usize = 0x004;
const DEVICE_ID: usize = 0x008;
const VENDOR_ID: usize = 0x00c;
const DEVICE_FEATURES: usize = 0x010;
const DEVICE_FEATURES_SEL: usize = 0x014;
const DRIVER_FEATURES: usize = 0x020;
const DRIVER_FEATURES_SEL: usize = 0x024;
const GUEST_PAGE_SIZE: usize = 0x028;
const QUEUE_SEL: usize = 0x030;
const QUEUE_NUM_MAX: usize = 0x034;
const QUEUE_NUM: usize = 0x038;
const QUEUE_ALIGN: usize = 0x03c;
const QUEUE_PFN: usize = 0x040;
const QUEUE_READY: usize = 0x044;
const QUEUE_NOTIFY: usize = 0x050;
const INTERRUPT_STATUS: usize = 0x060;
const INTERRUPT_ACK: usize = 0x064;
const STATUS: usize = 0x070;
const QUEUE_DESC_LOW: usize = 0x080;
const QUEUE_DESC_HIGH: usize = 0x084;
const QUEUE_DRIVER_LOW: usize = 0x090;
const QUEUE_DRIVER_HIGH: usize = 0x094;
const QUEUE_DEVICE_LOW: usize = 0x0a0;
const QUEUE_DEVICE_HIGH: usize = 0x0a4;
const CONFIG: usize = 0x100;

const MAGIC_VALUE: u32 = 0x7472_6976; // "virt"
const DEV_BLOCK: u32 = 2;

const STATUS_ACK: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;

const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

const QSIZE: usize = 8;
const DESC_OFF: usize = 0x000;
// Modern transport: arbitrary addresses from the registers.
const AVAIL_OFF: usize = 0x100;
const USED_OFF: usize = 0x200;
const HDR_OFF: usize = 0x300;
const ST_OFF: usize = 0x310;
// Legacy transport: desc | avail (right after desc) | used (on a
// QUEUE_ALIGN boundary). The queue therefore spans two pages.
const LEGACY_AVAIL_OFF: usize = 0x080;
const LEGACY_USED_OFF: usize = 0x1000;
const LEGACY_HDR_OFF: usize = 0x200;
const LEGACY_ST_OFF: usize = 0x210;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Desc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

impl Desc {
    const ZERO: Desc = Desc { addr: 0, len: 0, flags: 0, next: 0 };
}

#[repr(C)]
#[derive(Clone, Copy)]
struct BlkReq {
    ty: u32,
    reserved: u32,
    sector: u64,
}

pub struct VirtioBlk {
    base: usize,
    q: usize,
    data: usize,
    capacity: u64,
    version: u32,
    last_used: u16,
    avail_idx: u16,
}

impl VirtioBlk {
    #[inline]
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    #[inline]
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Check the magic/device_id and initialize the transport.
    pub fn probe(base: usize, size: usize) -> Option<Self> {
        if size < 0x100 {
            return None;
        }
        mmu::map_device(base, size).ok()?;
        let magic = unsafe { read_volatile((base + MAGIC) as *const u32) };
        if magic != MAGIC_VALUE {
            return None;
        }
        let version = unsafe { read_volatile((base + VERSION) as *const u32) };
        let device = unsafe { read_volatile((base + DEVICE_ID) as *const u32) };
        let vendor = unsafe { read_volatile((base + VENDOR_ID) as *const u32) };
        if device != DEV_BLOCK || (version != 1 && version != 2) {
            return None;
        }
        // Two pages: the legacy queue places the used ring on a 4K boundary.
        let q = pmm::alloc_contiguous(2, 1)?;
        let data = pmm::alloc_contiguous(MAX_SECTORS_PER_REQ, 1)?;
        let mut d = Self {
            base,
            q,
            data,
            capacity: 0,
            version,
            last_used: 0,
            avail_idx: 0,
        };
        let _ = vendor;
        if !d.setup() {
            pmm::free_contiguous(q, 2);
            pmm::free_contiguous(data, MAX_SECTORS_PER_REQ);
            return None;
        }
        // virtio-blk config: capacity (u64 LE) in 512-byte sectors.
        let lo = unsafe { read_volatile((base + CONFIG) as *const u32) };
        let hi = unsafe { read_volatile((base + CONFIG + 4) as *const u32) };
        d.capacity = ((hi as u64) << 32) | lo as u64;
        Some(d)
    }

    fn status(&self, v: u32) {
        self.w(STATUS, v);
    }

    fn avail(&self) -> usize {
        self.q + if self.version == 1 { LEGACY_AVAIL_OFF } else { AVAIL_OFF }
    }
    fn used(&self) -> usize {
        self.q + if self.version == 1 { LEGACY_USED_OFF } else { USED_OFF }
    }
    fn hdr(&self) -> usize {
        self.q + if self.version == 1 { LEGACY_HDR_OFF } else { HDR_OFF }
    }
    fn st(&self) -> usize {
        self.q + if self.version == 1 { LEGACY_ST_OFF } else { ST_OFF }
    }

    fn setup(&mut self) -> bool {
        self.status(0);
        // Wait for the reset (0).
        for _ in 0..100_000 {
            if self.r(STATUS) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        self.status(STATUS_ACK);
        self.status(STATUS_ACK | STATUS_DRIVER);

        // Accept only the basic features (no INDIRECT/EVENT_IDX).
        // The modern transport requires VIRTIO_F_VERSION_1 (bit 32).
        self.w(DEVICE_FEATURES_SEL, 0);
        let feat_lo = self.r(DEVICE_FEATURES);
        self.w(DEVICE_FEATURES_SEL, 1);
        let feat_hi = self.r(DEVICE_FEATURES);
        let _ = feat_lo;
        self.w(DRIVER_FEATURES_SEL, 0);
        self.w(DRIVER_FEATURES, 0);
        self.w(DRIVER_FEATURES_SEL, 1);
        self.w(DRIVER_FEATURES, if self.version >= 2 && feat_hi & 1 != 0 { 1 } else { 0 });

        if self.version >= 2 {
            self.status(STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK);
            if self.r(STATUS) & STATUS_FEATURES_OK == 0 {
                self.status(0);
                return false;
            }
        }

        self.w(QUEUE_SEL, 0);
        let max = self.r(QUEUE_NUM_MAX) as usize;
        if max < QSIZE {
            self.status(0);
            return false;
        }
        self.w(QUEUE_NUM, QSIZE as u32);
        unsafe {
            core::ptr::write_bytes(self.q as *mut u8, 0, 4096);
        }
        // desc[0] header, desc[1] data, desc[2] status.
        let descs = self.q as *mut Desc;
        unsafe {
            write_volatile(descs.add(0), Desc { addr: self.hdr() as u64, len: 16, flags: VIRTQ_DESC_F_NEXT, next: 1 });
            write_volatile(descs.add(1), Desc { addr: self.data as u64, len: 0, flags: VIRTQ_DESC_F_NEXT, next: 2 });
            write_volatile(descs.add(2), Desc { addr: self.st() as u64, len: 1, flags: VIRTQ_DESC_F_WRITE, next: 0 });
        }

        if self.version >= 2 {
            self.w(QUEUE_DESC_LOW, (self.q + DESC_OFF) as u32);
            self.w(QUEUE_DESC_HIGH, ((self.q + DESC_OFF) >> 32) as u32);
            self.w(QUEUE_DRIVER_LOW, self.avail() as u32);
            self.w(QUEUE_DRIVER_HIGH, (self.avail() >> 32) as u32);
            self.w(QUEUE_DEVICE_LOW, self.used() as u32);
            self.w(QUEUE_DEVICE_HIGH, (self.used() >> 32) as u32);
            self.w(QUEUE_READY, 1);
        } else {
            self.w(GUEST_PAGE_SIZE, 4096);
            self.w(QUEUE_ALIGN, 4096);
            self.w(QUEUE_PFN, (self.q >> 12) as u32);
        }
        fence(Ordering::SeqCst);
        self.status(STATUS_ACK | STATUS_DRIVER | STATUS_DRIVER_OK);
        true
    }

    fn used_idx(&self) -> u16 {
        unsafe { read_volatile((self.used() + 2) as *const u16) }
    }

    /// One request: the buffer is already in the bounce page, len <= 4096.
    fn request(&mut self, write: bool, lba: u64, len: usize) -> Result<(), &'static str> {
        if len == 0 || len > MAX_SECTORS_PER_REQ * SECTOR_SIZE || len > 4096 {
            return Err("bad length");
        }
        let hdr = BlkReq {
            ty: if write { 1 } else { 0 },
            reserved: 0,
            sector: lba,
        };
        unsafe {
            write_volatile(self.hdr() as *mut BlkReq, hdr);
            write_volatile(self.st() as *mut u8, 0xff);
        }
        let descs = self.q as *mut Desc;
        let mut d1 = unsafe { read_volatile(descs.add(1)) };
        d1.len = len as u32;
        d1.flags = VIRTQ_DESC_F_NEXT | if write { 0 } else { VIRTQ_DESC_F_WRITE };
        unsafe { write_volatile(descs.add(1), d1) };

        let avail = self.avail() as *mut u16;
        unsafe {
            let slot = (self.avail_idx as usize) % QSIZE;
            write_volatile(avail.add(2 + slot), 0); // head descriptor = 0
            fence(Ordering::SeqCst);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            write_volatile(avail.add(1), self.avail_idx);
        }
        fence(Ordering::SeqCst);
        self.w(QUEUE_NOTIFY, 0);

        let mut spins = 0usize;
        while self.used_idx() == self.last_used {
            core::hint::spin_loop();
            spins += 1;
            if spins > 50_000_000 {
                return Err("virtio timeout");
            }
        }
        fence(Ordering::SeqCst);
        self.last_used = self.used_idx();
        // Ack interrupt status (we did not enable IRQs, but the transport may have raised it).
        let is = self.r(INTERRUPT_STATUS);
        if is != 0 {
            self.w(INTERRUPT_ACK, is);
        }
        let status = unsafe { read_volatile(self.st() as *const u8) };
        if status != 0 {
            return Err("virtio request failed");
        }
        Ok(())
    }

    fn sync(&mut self, write: bool, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        if buf.len() % SECTOR_SIZE != 0 {
            return Err("unaligned length");
        }
        let mut off = 0;
        while off < buf.len() {
            let n = (buf.len() - off).min(MAX_SECTORS_PER_REQ * SECTOR_SIZE);
            unsafe {
                let dst = core::slice::from_raw_parts_mut(self.data as *mut u8, n);
                if write {
                    dst.copy_from_slice(&buf[off..off + n]);
                }
            }
            self.request(write, lba + (off / SECTOR_SIZE) as u64, n)?;
            if !write {
                unsafe {
                    let src = core::slice::from_raw_parts(self.data as *const u8, n);
                    buf[off..off + n].copy_from_slice(src);
                }
            }
            off += n;
        }
        Ok(())
    }
}

impl BlockDevice for VirtioBlk {
    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        self.sync(false, lba, buf)
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
        let mut bounce = [0u8; MAX_SECTORS_PER_REQ * SECTOR_SIZE];
        if buf.len() > bounce.len() {
            return Err("request too large");
        }
        bounce[..buf.len()].copy_from_slice(buf);
        self.sync(true, lba, &mut bounce[..buf.len()])
    }

    fn capacity_sectors(&self) -> u64 {
        self.capacity
    }
}
