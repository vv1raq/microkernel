//! UFSHCI 2.x UTP/SCSI transport.
//!
//! The registers and structures are taken from stock `drivers/scsi/ufs/ufshci.h` and
//! `ufshcd.c`: UTRL/UTRD, Command UPIU, PRDT. A single outstanding
//! request is supported (synchronous API), and one PRDT segment is enough for the 4 KiB bounce
//! buffer. This covers EXT2/rootfs reads and writes in small blocks.
use crate::drivers::mmio::Mmio;
use crate::mm::pmm;
use crate::drivers::timer;

// ---- UFSHCI registers ----
const REG_CAP: usize = 0x00;
const REG_IS: usize = 0x20;
const REG_IE: usize = 0x24;
const REG_HCS: usize = 0x30;
const REG_HCE: usize = 0x34;
const REG_UTRL_BASE_L: usize = 0x50;
const REG_UTRL_BASE_H: usize = 0x54;
const REG_UTRL_DOORBELL: usize = 0x58;
const REG_UTRL_CLEAR: usize = 0x5C;
const REG_UTRL_RUN_STOP: usize = 0x60;
const REG_UIC_CMD: usize = 0x90;
const REG_UIC_ARG1: usize = 0x94;
const REG_UIC_ARG2: usize = 0x98;
const REG_UIC_ARG3: usize = 0x9C;

const CAP_SLOTS: u32 = 0x1f;
const HCS_READY: u32 = 0x2 | 0x4 | 0x8;
const IS_UTR_COMPL: u32 = 0x1;
const IS_UIC_COMPL: u32 = 0x400;
const UIC_RESULT_MASK: u32 = 0xff;
const UIC_LINK_STARTUP: u32 = 0x16;

const OCS_MASK: u32 = 0xf;
const OCS_SUCCESS: u32 = 0;
const OCS_INVALID: u32 = 0xf;

const UPIU_TRANSACTION_NOP_OUT: u8 = 0x00;
const UPIU_TRANSACTION_COMMAND: u8 = 0x01;
const UPIU_FLAGS_READ: u8 = 0x40;
const UPIU_FLAGS_WRITE: u8 = 0x20;
const UPIU_FLAGS_NONE: u8 = 0x00;
const UPIU_CMD_TYPE_SCSI: u32 = 0;

const DATA_DEVICE_TO_HOST: u32 = 0x0400_0000;
const DATA_HOST_TO_DEVICE: u32 = 0x0200_0000;
const UPIU_SIZE: usize = 512;
const UCD_SIZE: usize = 2048; // 512 cmd + 512 rsp + PRDT + padding
const PRDT_OFF: usize = 1024;

#[derive(Clone, Copy)]
pub struct UfsHci {
    pub mmio: Mmio,
    pub slots: usize,
    utrl: usize,
    ucd: usize,
    data: usize,
    pub ready: bool,
    pub capacity_lba: u64,
    pub block_size: u32,
}

impl UfsHci {
    fn r(&self, off: usize) -> u32 {
        self.mmio.r32(off)
    }
    fn w(&self, off: usize, v: u32) {
        self.mmio.w32(off, v)
    }

    fn wait_is(&self, mask: u32, timeout_ms: u64) -> bool {
        let end = timer::counter() + timer::freq() / 1000 * timeout_ms;
        while timer::counter() < end {
            if self.r(REG_IS) & mask != 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn uic(&self, cmd: u32, arg1: u32, arg2: u32, arg3: u32) -> bool {
        self.w(REG_UIC_ARG1, arg1);
        self.w(REG_UIC_ARG2, arg2);
        self.w(REG_UIC_ARG3, arg3);
        self.w(REG_UIC_CMD, cmd & 0xff);
        if !self.wait_is(IS_UIC_COMPL, 1000) {
            return false;
        }
        let result = self.r(REG_UIC_CMD) & UIC_RESULT_MASK;
        self.w(REG_IS, IS_UIC_COMPL);
        result == 0
    }

    /// Reset the host controller and bring UTRL back up after a fatal error.
    pub fn recover(&mut self) -> bool {
        self.w(REG_HCE, 0);
        for _ in 0..100_000 {
            if self.r(REG_HCE) & 1 == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        self.w(REG_IS, 0xffff_ffff);
        self.w(REG_UTRL_BASE_L, self.utrl as u32);
        self.w(REG_UTRL_BASE_H, (self.utrl >> 32) as u32);
        self.w(REG_UTRL_CLEAR, 1);
        self.w(REG_UTRL_RUN_STOP, 1);
        self.w(REG_HCE, 1);
        let end = timer::counter() + timer::freq() / 1000 * 100;
        while timer::counter() < end {
            if self.r(REG_HCS) & HCS_READY == HCS_READY {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn setup(&mut self) -> bool {
        // Reset/disable controller.
        self.w(REG_HCE, 0);
        for _ in 0..100_000 {
            if self.r(REG_HCE) & 1 == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        self.w(REG_IS, 0xffff_ffff);
        self.w(REG_IE, 0);

        // UTRL base + run.
        self.w(REG_UTRL_BASE_L, self.utrl as u32);
        self.w(REG_UTRL_BASE_H, (self.utrl >> 32) as u32);
        self.w(REG_UTRL_CLEAR, 1);
        self.w(REG_UTRL_RUN_STOP, 1);
        self.w(REG_HCE, 1);

        let end = timer::counter() + timer::freq() / 1000 * 100;
        while timer::counter() < end {
            if self.r(REG_HCS) & HCS_READY == HCS_READY {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn put_upiu_header(buf: &mut [u8], trans: u8, flags: u8, lun: u8, tag: u8) {
        buf[0] = trans;
        buf[1] = flags;
        buf[2] = lun;
        buf[3] = tag;
        buf[4..8].fill(0);
        buf[8..12].fill(0);
    }

    fn send(&mut self, tag: usize, cmd: &[u8], data_len: usize, dir: u32, total_len: usize) -> Result<(), &'static str> {
        let slot = tag.min(self.slots - 1);
        let utrd = (self.utrl + slot * 32) as *mut u8;
        let ucd = self.ucd + slot * 4096;
        let cd = ucd as *mut u8;
        unsafe {
            core::ptr::write_bytes(cd, 0, 4096);
            core::ptr::copy_nonoverlapping(cmd.as_ptr(), cd, cmd.len().min(UPIU_SIZE));
        }
        // UTRD: dword0 direction+type, dword1/3 zero, dword2 invalid OCS.
        unsafe {
            core::ptr::write_unaligned(utrd as *mut u32, dir | (UPIU_CMD_TYPE_SCSI << 28));
            core::ptr::write_unaligned((utrd as *mut u32).add(1), 0);
            core::ptr::write_unaligned((utrd as *mut u32).add(2), OCS_INVALID);
            core::ptr::write_unaligned((utrd as *mut u32).add(3), 0);
            core::ptr::write_unaligned((utrd as *mut u32).add(4), ucd as u32);
            core::ptr::write_unaligned((utrd as *mut u32).add(5), (ucd >> 32) as u32);
            // DW6: response length (dwords), response offset (dwords)
            core::ptr::write_unaligned((utrd as *mut u16).add(12), (UPIU_SIZE / 4) as u16);
            core::ptr::write_unaligned((utrd as *mut u16).add(13), (UPIU_SIZE / 4) as u16);
            // DW7: PRDT length in entries, PRDT offset in dwords.
            let prdt_len = if total_len != 0 { 1u16 } else { 0 };
            core::ptr::write_unaligned((utrd as *mut u16).add(14), prdt_len);
            core::ptr::write_unaligned((utrd as *mut u16).add(15), (PRDT_OFF / 4) as u16);
            if total_len != 0 {
                let prd = (ucd + PRDT_OFF) as *mut u32;
                core::ptr::write_unaligned(prd, self.data as u32);
                core::ptr::write_unaligned(prd.add(1), (self.data >> 32) as u32);
                core::ptr::write_unaligned(prd.add(2), 0);
                core::ptr::write_unaligned(prd.add(3), data_len as u32);
            }
        }
        unsafe { core::arch::asm!("dsb sy", options(nostack)) };
        self.w(REG_IS, IS_UTR_COMPL);
        self.w(REG_UTRL_DOORBELL, 1 << slot);
        unsafe { core::arch::asm!("dsb sy", options(nostack)) };
        if !self.wait_is(IS_UTR_COMPL, 2000) {
            return Err("ufs: request timeout");
        }
        self.w(REG_IS, IS_UTR_COMPL);
        let ocs = unsafe { core::ptr::read_unaligned((utrd as *const u32).add(2)) } & OCS_MASK;
        if ocs != OCS_SUCCESS {
            return Err("ufs: OCS error");
        }
        // Response UPIU is at ucd + 512; byte 5 is the SCSI response code.
        let rsp = unsafe { core::ptr::read_unaligned((ucd + 512 + 5) as *const u8) };
        if rsp != 0 {
            return Err("ufs: SCSI response error");
        }
        Ok(())
    }
}

/// Controller initialization and link startup. The UFS host uses a single
/// 4 KiB bounce buffer; large requests are split into parts.
pub fn init(base: usize, size: usize) -> Option<UfsHci> {
    let mmio = Mmio::map(base, size)?;
    let cap = mmio.r32(REG_CAP);
    if cap == 0 || cap == 0xffff_ffff {
        return None;
    }
    let slots = ((cap & CAP_SLOTS) + 1) as usize;
    let utrl = pmm::alloc_page()?;
    let ucd = pmm::alloc_contiguous(slots, 1)?;
    let data = pmm::alloc_page()?;
    let mut hci = UfsHci {
        mmio,
        slots,
        utrl,
        ucd,
        data,
        ready: false,
        capacity_lba: 0,
        block_size: 512,
    };
    if !hci.setup() {
        return None;
    }
    // UIC link startup.
    if !hci.uic(UIC_LINK_STARTUP, 0, 0, 0) {
        return None;
    }
    // NOP OUT checks UTRL/UPIU.
    let mut nop = [0u8; 32];
    UfsHci::put_upiu_header(&mut nop, UPIU_TRANSACTION_NOP_OUT, UPIU_FLAGS_NONE, 0, 0);
    if hci.send(0, &nop, 0, 0, 0).is_err() {
        return None;
    }
    hci.ready = true;
    Some(hci)
}

impl UfsHci {
    fn scsi(&mut self, tag: u8, cdb: &[u8; 16], cdb_len: usize, dir: u32, data_len: usize) -> Result<(), &'static str> {
        let mut upiu = [0u8; 32];
        UfsHci::put_upiu_header(
            &mut upiu,
            UPIU_TRANSACTION_COMMAND,
            if dir == DATA_DEVICE_TO_HOST {
                UPIU_FLAGS_READ
            } else if dir == DATA_HOST_TO_DEVICE {
                UPIU_FLAGS_WRITE
            } else {
                UPIU_FLAGS_NONE
            },
            0,
            tag,
        );
        upiu[12..16].copy_from_slice(&(data_len as u32).to_be_bytes());
        upiu[16..16 + cdb_len].copy_from_slice(&cdb[..cdb_len]);
        self.send(tag as usize, &upiu, data_len, dir, data_len)
    }

    pub fn inquiry(&mut self) -> Result<[u8; 36], &'static str> {
        let mut cdb = [0u8; 16];
        cdb[0] = 0x12;
        cdb[4] = 36;
        self.scsi(0, &cdb, 6, DATA_DEVICE_TO_HOST, 36)?;
        let mut out = [0u8; 36];
        unsafe {
            core::ptr::copy_nonoverlapping(self.data as *const u8, out.as_mut_ptr(), 36);
        }
        Ok(out)
    }

    pub fn read_capacity(&mut self) -> Result<(u64, u32), &'static str> {
        let mut cdb = [0u8; 16];
        cdb[0] = 0x25;
        self.scsi(0, &cdb, 10, DATA_DEVICE_TO_HOST, 8)?;
        let mut b = [0u8; 8];
        unsafe { core::ptr::copy_nonoverlapping(self.data as *const u8, b.as_mut_ptr(), 8) };
        let lba = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as u64;
        let bs = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
        Ok((lba, bs))
    }

    pub fn read10(&mut self, lba: u64, len: usize) -> Result<(), &'static str> {
        let bs = self.block_size.max(512) as usize;
        if len == 0 || len > 4096 || len % bs != 0 {
            return Err("ufs: bad read len");
        }
        let blocks = (len / bs).min(u16::MAX as usize) as u16;
        let mut cdb = [0u8; 16];
        cdb[0] = 0x28;
        cdb[2..6].copy_from_slice(&(lba as u32).to_be_bytes());
        cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
        let mut last = "ufs: read failed";
        for attempt in 0..3 {
            match self.scsi(0, &cdb, 10, DATA_DEVICE_TO_HOST, len) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last = e;
                    if attempt < 2 && !self.recover() {
                        break;
                    }
                }
            }
        }
        Err(last)
    }

    pub fn write10(&mut self, lba: u64, len: usize) -> Result<(), &'static str> {
        let bs = self.block_size.max(512) as usize;
        if len == 0 || len > 4096 || len % bs != 0 {
            return Err("ufs: bad write len");
        }
        let blocks = (len / bs).min(u16::MAX as usize) as u16;
        let mut cdb = [0u8; 16];
        cdb[0] = 0x2a;
        cdb[2..6].copy_from_slice(&(lba as u32).to_be_bytes());
        cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
        let mut last = "ufs: write failed";
        for attempt in 0..3 {
            match self.scsi(0, &cdb, 10, DATA_HOST_TO_DEVICE, len) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last = e;
                    if attempt < 2 && !self.recover() {
                        break;
                    }
                }
            }
        }
        Err(last)
    }

    /// SCSI SYNCHRONIZE CACHE(10).
    pub fn flush(&mut self) -> Result<(), &'static str> {
        let mut cdb = [0u8; 16];
        cdb[0] = 0x35;
        self.scsi(0, &cdb, 10, 0, 0)
    }

    pub fn data_ptr(&self) -> usize {
        self.data
    }

    pub fn capacity_sectors(&self) -> u64 {
        if self.block_size == 0 {
            0
        } else {
            (self.capacity_lba + 1) * (self.block_size as u64 / 512)
        }
    }
}
