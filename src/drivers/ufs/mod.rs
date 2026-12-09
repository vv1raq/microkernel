//! Qualcomm UFS host controller (UFSHCI 2.x/3.x) — SM6375.
//!
//! Discovery, PHY QMP v4, HCI/UTP/SCSI (see `utp.rs`). Block operations
//! go through a 4 KiB bounce buffer; UFS is registered as a block-layer
//! backend, so EXT2 can mount the rootfs from UFS.
mod utp;

use crate::drivers::mmio::Mmio;
use crate::drivers::phy::qcom_ufs as ufs_phy;
use crate::drivers::qcom::{clock, pinctrl, regulator};
use crate::sync::SpinLock;
use core::ptr::read_volatile;

const CAP: usize = 0x00;
const VER: usize = 0x08;
const HCS: usize = 0x30;
const HCE: usize = 0x34;
const IS: usize = 0x20;
const IE: usize = 0x24;

#[derive(Clone, Copy)]
pub struct Ufs {
    pub mmio: Mmio,
    pub cap: u32,
    pub ver: u32,
    pub hcs: u32,
    pub hci: utp::UfsHci,
    pub ice: Option<Mmio>,
    pub crypto_cap: u32,
    pub cryptocap: u32,
}

static UFS: SpinLock<Option<Ufs>> = SpinLock::new(None);

impl Ufs {
    pub fn probe() -> Option<Self> {
        let d = crate::drivers::registry::find(crate::drivers::registry::DriverId::QcomUfs, 0)?;
        if d.base == 0 || d.size == 0 {
            return None;
        }
        let mmio = Mmio::map(d.base, d.size)?;
        let cap = mmio.r32(CAP);
        if cap == 0 || cap == 0xffff_ffff {
            return None;
        }

        // Rails veux: pm6125_l7 (vdda-phy), l4 (vdda-pll), l11 (vccq2),
        // l24 (vcc); reset GPIO 156 active low.
        let rails = ["pm6125_l7", "pm6125_l4", "pm6125_l11", "pm6125_l24"];
        let nrails = regulator::enable_rails(&rails);
        let clocks_ok = clock::enable_ufs();
        clock::ufs_reset_deassert();
        pinctrl::gpio_out(156, false);
        for _ in 0..10_000 {
            core::hint::spin_loop();
        }
        pinctrl::gpio_out(156, true);

        let phy_ok = crate::config::BOOT_UFS_PHY_CAL && ufs_phy::calibrate(false, false);
        let hci = utp::init(d.base, d.size);

        let ice = Mmio::map(0x0480_8000, 0x8000);
        let mut u = Ufs {
            mmio,
            cap,
            ver: mmio.r32(VER),
            hcs: mmio.r32(HCS),
            hci: hci?,
            ice,
            crypto_cap: mmio.r32(0x100),
            cryptocap: mmio.r32(0x104),
        };
        // SCSI discovery.
        if let Ok(inq) = u.hci.inquiry() {
            let vendor = core::str::from_utf8(&inq[8..16]).unwrap_or("?").trim();
            let product = core::str::from_utf8(&inq[16..32]).unwrap_or("?").trim();
            crate::kprintln!("ufs: {} {}", vendor, product);
        }
        if let Ok((lba, bs)) = u.hci.read_capacity() {
            u.hci.capacity_lba = lba;
            u.hci.block_size = bs;
        }
        crate::kprintln!(
            "ufs: {:#x} ver {:#x} cap {:#x} hcs {:#x} phy {} rails {} clk {} blocks {}",
            d.base,
            u.ver,
            u.cap,
            u.hcs,
            phy_ok,
            nrails,
            clocks_ok,
            u.hci.capacity_sectors()
        );
        if u.ice.is_some() {
            crate::kprintln!(
                "ufs: ICE present, ccap {:#x} cryptocap {:#x}",
                u.crypto_cap,
                u.cryptocap
            );
        }
        Some(u)
    }

    pub fn capacity_sectors(&self) -> u64 {
        self.hci.capacity_sectors()
    }

    /// The block layer operates on 512-byte sectors, while a UFS LUN is usually
    /// 4096. Read a whole logical block and copy the needed slice.
    pub fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        let bs = self.hci.block_size.max(512) as usize;
        if bs > 4096 {
            return Err("ufs: unsupported block size");
        }
        let abs = lba as usize * 512;
        let mut done = 0;
        while done < buf.len() {
            let pos = abs + done;
            let blk = (pos / bs) as u64;
            let boff = pos % bs;
            let take = (buf.len() - done).min(bs - boff);
            self.hci.read10(blk, bs)?;
            unsafe {
                let src = (self.hci.data_ptr() + boff) as *const u8;
                core::ptr::copy_nonoverlapping(src, buf.as_mut_ptr().add(done), take);
            }
            done += take;
        }
        Ok(())
    }

    /// For a partial block — read-modify-write, otherwise EXT2 would corrupt
    /// neighboring data in the same 4K block.
    pub fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), &'static str> {
        if !crate::config::BOOT_UFS_WRITE {
            return Err("ufs: writes disabled (config::BOOT_UFS_WRITE)");
        }
        let bs = self.hci.block_size.max(512) as usize;
        if bs > 4096 {
            return Err("ufs: unsupported block size");
        }
        let abs = lba as usize * 512;
        let mut done = 0;
        while done < buf.len() {
            let pos = abs + done;
            let blk = (pos / bs) as u64;
            let boff = pos % bs;
            let take = (buf.len() - done).min(bs - boff);
            if boff != 0 || take != bs {
                self.hci.read10(blk, bs)?;
            }
            unsafe {
                let dst = (self.hci.data_ptr() + boff) as *mut u8;
                core::ptr::copy_nonoverlapping(buf.as_ptr().add(done), dst, take);
            }
            self.hci.write10(blk, bs)?;
            done += take;
        }
        // Make the write durable before returning to EXT2.
        self.hci.flush()
    }
}

/// Try to discover and enable UFS (there is no node on QEMU).
pub fn init() -> bool {
    let Some(u) = Ufs::probe() else {
        return false;
    };
    let ok = u.capacity_sectors() != 0;
    *UFS.lock() = Some(u);
    ok
}

pub fn present() -> bool {
    UFS.lock().as_ref().map_or(false, |u| u.capacity_sectors() != 0)
}

pub fn version() -> u32 {
    UFS.lock().as_ref().map_or(0, |u| u.ver)
}

pub fn capacity_sectors() -> u64 {
    UFS.lock().as_ref().map_or(0, |u| u.capacity_sectors())
}

pub fn read_sectors(lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
    UFS.lock().as_mut().ok_or("ufs: not present")?.read_sectors(lba, buf)
}

pub fn write_sectors(lba: u64, buf: &[u8]) -> Result<(), &'static str> {
    UFS.lock().as_mut().ok_or("ufs: not present")?.write_sectors(lba, buf)
}

/// For diagnostics: raw read of a controller register.
pub fn read_reg(off: usize) -> u32 {
    UFS.lock()
        .as_ref()
        .map_or(0, |u| unsafe { read_volatile((u.mmio.base() + off) as *const u32) })
}
