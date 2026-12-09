//! UFSHCI 2.x UTP/SCSI transport (JESD223, `drivers/scsi/ufs/ufshcd.c`).
//!
//! Bring-up order, as in `ufshcd_hba_enable` + `ufshcd_link_startup` +
//! `ufshcd_probe_hba`:
//!
//! 1. HCE = 0, then HCE = 1 (the HCI registers are reset by this);
//! 2. UIC DME_LINKSTARTUP (result code is in UICCMDARG2, not in UICCMD);
//! 3. program UTRLBA/UTMRLBA, then set the run/stop registers;
//! 4. NOP OUT (UTRD command type DEV_MANAGE);
//! 5. Query SET_FLAG fDeviceInit and poll READ_FLAG until it clears;
//! 6. SCSI commands (UTRD command type SCSI), retrying UNIT ATTENTION.
//!
//! One request is in flight at a time (slot 0, synchronous), and one PRDT
//! entry covers the 4 KiB bounce buffer. DMA structures are cleaned and
//! invalidated around every request, so the code is correct whether or not
//! the controller is I/O coherent.
use crate::arch::aarch64::cache;
use crate::drivers::mmio::Mmio;
use crate::drivers::timer;
use crate::mm::pmm;
use core::ptr::{read_volatile, write_volatile};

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
const REG_UTMRL_BASE_L: usize = 0x70;
const REG_UTMRL_BASE_H: usize = 0x74;
const REG_UTMRL_RUN_STOP: usize = 0x80;
const REG_UIC_CMD: usize = 0x90;
const REG_UIC_ARG1: usize = 0x94;
const REG_UIC_ARG2: usize = 0x98;
const REG_UIC_ARG3: usize = 0x9C;

const CAP_SLOTS: u32 = 0x1f;
const CAP_64AS: u32 = 1 << 24;

// HCS bits
const HCS_DP: u32 = 1 << 0; // device present
const HCS_UTRLRDY: u32 = 1 << 1;
const HCS_UTMRLRDY: u32 = 1 << 2;
const HCS_UCRDY: u32 = 1 << 3;
const LISTS_READY: u32 = HCS_UTRLRDY | HCS_UTMRLRDY | HCS_UCRDY;

const IS_UTR_COMPL: u32 = 1 << 0;
const IS_UIC_COMPL: u32 = 1 << 10;
const UIC_LINK_STARTUP: u32 = 0x16;

const OCS_MASK: u32 = 0xf;
const OCS_SUCCESS: u32 = 0;
const OCS_INVALID: u32 = 0xf;

// ---- UTRD (struct utp_transfer_req_desc) ----
const CMD_TYPE_SCSI: u32 = 0x0;
const CMD_TYPE_DEV_MANAGE: u32 = 0x2;
const REQ_DESC_INT: u32 = 0x0100_0000; // interrupt/IS.UTRCS on completion
pub const DATA_DEVICE_TO_HOST: u32 = 0x0400_0000;
pub const DATA_HOST_TO_DEVICE: u32 = 0x0200_0000;

// ---- UPIU ----
const UPIU_NOP_OUT: u8 = 0x00;
const UPIU_COMMAND: u8 = 0x01;
const UPIU_QUERY_REQ: u8 = 0x16;
const UPIU_NOP_IN: u8 = 0x20;
const UPIU_RESPONSE: u8 = 0x21;
const UPIU_QUERY_RSP: u8 = 0x36;
const FLAGS_READ: u8 = 0x40;
const FLAGS_WRITE: u8 = 0x20;

const QUERY_FUNC_READ: u8 = 0x01;
const QUERY_FUNC_WRITE: u8 = 0x81;
const QUERY_OP_READ_FLAG: u8 = 0x05;
const QUERY_OP_SET_FLAG: u8 = 0x06;
const FLAG_IDN_FDEVICEINIT: u8 = 0x01;

const SCSI_GOOD: u8 = 0x00;
const SCSI_CHECK_CONDITION: u8 = 0x02;
const SCSI_BUSY: u8 = 0x08;
const SCSI_TASK_SET_FULL: u8 = 0x28;

pub const ERR_CHECK_COND: &str = "ufs: SCSI CHECK CONDITION";

const UPIU_SIZE: usize = 512;
const UCD_SIZE: usize = 4096; // 512 cmd + 512 rsp + PRDT, one page per slot
const PRDT_OFF: usize = 1024;

fn dsb() {
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

fn wait_until<F: FnMut() -> bool>(timeout_ms: u64, mut f: F) -> bool {
    let end = timer::counter() + timer::freq() / 1000 * timeout_ms;
    loop {
        if f() {
            return true;
        }
        if timer::counter() >= end {
            return false;
        }
        core::hint::spin_loop();
    }
}

fn delay_ms(ms: u64) {
    let end = timer::counter() + timer::freq() / 1000 * ms;
    while timer::counter() < end {
        core::hint::spin_loop();
    }
}

#[derive(Clone, Copy)]
pub struct UfsHci {
    pub mmio: Mmio,
    pub slots: usize,
    utrl: usize,
    utmrl: usize,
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

    /// IS is write-1-to-clear: write back what was read.
    fn clear_is(&self) {
        let v = self.r(REG_IS);
        self.w(REG_IS, v);
    }

    // ---- 1. host controller enable ----
    fn hba_enable(&self) -> bool {
        self.w(REG_HCE, 0);
        if !wait_until(10, || self.r(REG_HCE) & 1 == 0) {
            return false;
        }
        self.w(REG_IE, 0); // completion is polled
        self.w(REG_HCE, 1);
        wait_until(100, || self.r(REG_HCE) & 1 != 0)
    }

    // ---- 2. UIC ----
    /// Returns the UIC result code (ARG2[7:0], 0 = success) or `None` on timeout.
    fn uic(&self, cmd: u32, a1: u32, a2: u32, a3: u32) -> Option<u32> {
        if !wait_until(100, || self.r(REG_HCS) & HCS_UCRDY != 0) {
            return None;
        }
        self.clear_is();
        self.w(REG_UIC_ARG1, a1);
        self.w(REG_UIC_ARG2, a2);
        self.w(REG_UIC_ARG3, a3);
        self.w(REG_UIC_CMD, cmd & 0xff);
        if !wait_until(1000, || self.r(REG_IS) & IS_UIC_COMPL != 0) {
            return None;
        }
        let res = self.r(REG_UIC_ARG2) & 0xff;
        self.w(REG_IS, IS_UIC_COMPL);
        Some(res)
    }

    fn link_startup(&self) -> Result<(), &'static str> {
        let mut last = "ufs: DME_LINKSTARTUP failed";
        for _ in 0..3 {
            match self.uic(UIC_LINK_STARTUP, 0, 0, 0) {
                Some(0) => {
                    // The interconnect layer must have detected a device.
                    if self.r(REG_HCS) & HCS_DP != 0 {
                        return Ok(());
                    }
                    last = "ufs: link is up but HCS.DP=0 (no device present)";
                }
                Some(_) => last = "ufs: DME_LINKSTARTUP returned an error code",
                None => last = "ufs: DME_LINKSTARTUP timeout",
            }
        }
        Err(last)
    }

    // ---- 3. request lists ----
    fn make_operational(&self) -> bool {
        self.w(REG_UTRL_BASE_L, self.utrl as u32);
        self.w(REG_UTRL_BASE_H, (self.utrl >> 32) as u32);
        self.w(REG_UTMRL_BASE_L, self.utmrl as u32);
        self.w(REG_UTMRL_BASE_H, (self.utmrl >> 32) as u32);
        dsb();
        // With both base addresses programmed the HC reports the lists ready
        // (UTMRLRDY needs UTMRLBA too); only then are the run bits set.
        if !wait_until(100, || self.r(REG_HCS) & LISTS_READY == LISTS_READY) {
            return false;
        }
        self.w(REG_UTMRL_RUN_STOP, 1);
        self.w(REG_UTRL_RUN_STOP, 1);
        true
    }

    /// Full bring-up. Also used as the error-recovery path.
    fn bringup(&mut self) -> Result<(), &'static str> {
        if !self.hba_enable() {
            return Err("ufs: HCE did not toggle");
        }
        self.link_startup()?;
        if !self.make_operational() {
            return Err("ufs: UTRL/UTMRL not ready (HCS)");
        }
        self.nop_out()?;
        self.device_init()
    }

    pub fn recover(&mut self) -> bool {
        self.bringup().is_ok()
    }

    // ---- request execution ----
    fn rsp(&self, off: usize) -> u8 {
        unsafe { read_volatile((self.ucd + UPIU_SIZE + off) as *const u8) }
    }

    /// Build UTRD + UCD in slot 0, ring the doorbell, wait for completion.
    fn exec(
        &mut self,
        ctype: u32,
        dir: u32,
        req: &[u8],
        data_len: usize,
        timeout_ms: u64,
    ) -> Result<(), &'static str> {
        let slot = 0usize;
        let utrd = self.utrl + slot * 32;
        let ucd = self.ucd + slot * UCD_SIZE;
        unsafe {
            core::ptr::write_bytes(ucd as *mut u8, 0, UCD_SIZE);
            core::ptr::copy_nonoverlapping(req.as_ptr(), ucd as *mut u8, req.len().min(UPIU_SIZE));
            let d = utrd as *mut u32;
            write_volatile(d, dir | (ctype << 28) | REQ_DESC_INT);
            write_volatile(d.add(1), 0);
            write_volatile(d.add(2), OCS_INVALID);
            write_volatile(d.add(3), 0);
            write_volatile(d.add(4), ucd as u32);
            write_volatile(d.add(5), (ucd >> 32) as u32);
            // DW6: response UPIU length, offset (dwords); DW7: PRDT length
            // (entries), offset (dwords). Field order as in ufshci.h.
            let h = utrd as *mut u16;
            write_volatile(h.add(12), (UPIU_SIZE / 4) as u16);
            write_volatile(h.add(13), (UPIU_SIZE / 4) as u16);
            write_volatile(h.add(14), if data_len != 0 { 1 } else { 0 });
            write_volatile(h.add(15), (PRDT_OFF / 4) as u16);
            if data_len != 0 {
                let p = (ucd + PRDT_OFF) as *mut u32;
                write_volatile(p, self.data as u32);
                write_volatile(p.add(1), (self.data >> 32) as u32);
                write_volatile(p.add(2), 0);
                // PRDT size is "byte count - 1".
                write_volatile(p.add(3), (data_len - 1) as u32);
            }
        }
        cache::clean_inval_dcache_range(utrd, utrd + 32);
        cache::clean_inval_dcache_range(ucd, ucd + UCD_SIZE);
        if data_len != 0 {
            cache::clean_inval_dcache_range(self.data, self.data + 4096);
        }
        dsb();

        self.w(REG_IS, IS_UTR_COMPL);
        self.w(REG_UTRL_DOORBELL, 1 << slot);
        dsb();
        let bit = 1u32 << slot;
        if !wait_until(timeout_ms, || self.r(REG_UTRL_DOORBELL) & bit == 0) {
            // UTRLCLR: writing 0 to a bit clears that slot.
            self.w(REG_UTRL_CLEAR, !bit);
            return Err("ufs: request timeout");
        }
        self.w(REG_IS, IS_UTR_COMPL);

        cache::clean_inval_dcache_range(utrd, utrd + 32);
        cache::clean_inval_dcache_range(ucd, ucd + UCD_SIZE);
        if data_len != 0 {
            cache::clean_inval_dcache_range(self.data, self.data + 4096);
        }
        let ocs = unsafe { read_volatile((utrd as *const u32).add(2)) } & OCS_MASK;
        if ocs != OCS_SUCCESS {
            crate::kprintln!("ufs: OCS {:#x}", ocs);
            return Err("ufs: OCS error");
        }
        Ok(())
    }

    // ---- 4. NOP OUT ----
    fn nop_out(&mut self) -> Result<(), &'static str> {
        let mut req = [0u8; 32];
        req[0] = UPIU_NOP_OUT;
        let mut last = "ufs: NOP OUT failed";
        for _ in 0..10 {
            match self.exec(CMD_TYPE_DEV_MANAGE, 0, &req, 0, 100) {
                Ok(()) => {
                    if self.rsp(0) == UPIU_NOP_IN {
                        return Ok(());
                    }
                    last = "ufs: no NOP IN in the response";
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    // ---- 5. Query: flags ----
    fn query_flag(&mut self, opcode: u8, idn: u8) -> Result<bool, &'static str> {
        let mut req = [0u8; 32];
        req[0] = UPIU_QUERY_REQ;
        req[5] = if opcode == QUERY_OP_READ_FLAG { QUERY_FUNC_READ } else { QUERY_FUNC_WRITE };
        req[12] = opcode; // transaction specific fields
        req[13] = idn;
        self.exec(CMD_TYPE_DEV_MANAGE, 0, &req, 0, 1500)?;
        if self.rsp(0) != UPIU_QUERY_RSP {
            return Err("ufs: query: unexpected response type");
        }
        let code = self.rsp(6);
        if code != 0 {
            crate::kprintln!("ufs: query op {:#x} idn {:#x} rejected, code {:#x}", opcode, idn, code);
            return Err("ufs: query rejected by the device");
        }
        Ok(self.rsp(23) & 1 != 0) // value dword at +20, flag in the LSB
    }

    fn device_init(&mut self) -> Result<(), &'static str> {
        self.query_flag(QUERY_OP_SET_FLAG, FLAG_IDN_FDEVICEINIT)?;
        let end = timer::counter() + timer::freq() / 1000 * 1500;
        loop {
            if !self.query_flag(QUERY_OP_READ_FLAG, FLAG_IDN_FDEVICEINIT)? {
                return Ok(());
            }
            if timer::counter() >= end {
                return Err("ufs: fDeviceInit did not clear");
            }
            delay_ms(5);
        }
    }

    // ---- 6. SCSI ----
    fn scsi(
        &mut self,
        cdb: &[u8; 16],
        cdb_len: usize,
        dir: u32,
        data_len: usize,
    ) -> Result<(), &'static str> {
        let mut upiu = [0u8; 32];
        upiu[0] = UPIU_COMMAND;
        upiu[1] = if dir == DATA_DEVICE_TO_HOST {
            FLAGS_READ
        } else if dir == DATA_HOST_TO_DEVICE {
            FLAGS_WRITE
        } else {
            0
        };
        // LUN (byte 2) and task tag (byte 3) stay 0.
        upiu[12..16].copy_from_slice(&(data_len as u32).to_be_bytes());
        upiu[16..16 + cdb_len].copy_from_slice(&cdb[..cdb_len]);

        let mut attempt = 0;
        loop {
            self.exec(CMD_TYPE_SCSI, dir, &upiu, data_len, 2000)?;
            if self.rsp(0) != UPIU_RESPONSE {
                return Err("ufs: SCSI: unexpected response type");
            }
            // Response UPIU bytes 6/7: response code, SCSI status.
            let resp = self.rsp(6);
            let status = self.rsp(7);
            if resp == 0 && status == SCSI_GOOD {
                return Ok(());
            }
            let transient = resp == 0
                && (status == SCSI_CHECK_CONDITION
                    || status == SCSI_BUSY
                    || status == SCSI_TASK_SET_FULL);
            // The first command after a reset reports UNIT ATTENTION as
            // CHECK CONDITION; the condition is cleared once reported.
            if transient && attempt < 3 {
                attempt += 1;
                delay_ms(10);
                continue;
            }
            crate::kprintln!(
                "ufs: SCSI {:#x} failed: response {:#x} status {:#x}",
                cdb[0],
                resp,
                status
            );
            return Err(if status == SCSI_CHECK_CONDITION { ERR_CHECK_COND } else { "ufs: SCSI error" });
        }
    }

    pub fn inquiry(&mut self) -> Result<[u8; 36], &'static str> {
        let mut cdb = [0u8; 16];
        cdb[0] = 0x12;
        cdb[4] = 36;
        self.scsi(&cdb, 6, DATA_DEVICE_TO_HOST, 36)?;
        let mut out = [0u8; 36];
        unsafe {
            core::ptr::copy_nonoverlapping(self.data as *const u8, out.as_mut_ptr(), 36);
        }
        Ok(out)
    }

    /// Returns (last LBA, block size).
    pub fn read_capacity(&mut self) -> Result<(u64, u32), &'static str> {
        let mut cdb = [0u8; 16];
        cdb[0] = 0x25;
        self.scsi(&cdb, 10, DATA_DEVICE_TO_HOST, 8)?;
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
            match self.scsi(&cdb, 10, DATA_DEVICE_TO_HOST, len) {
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
            match self.scsi(&cdb, 10, DATA_HOST_TO_DEVICE, len) {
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
        self.scsi(&cdb, 10, 0, 0)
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

/// Controller initialization, link startup and device init.
pub fn init(base: usize, size: usize) -> Option<UfsHci> {
    let mmio = Mmio::map(base, size)?;
    let cap = mmio.r32(REG_CAP);
    if cap == 0 || cap == 0xffff_ffff {
        return None;
    }
    let slots = ((cap & CAP_SLOTS) + 1) as usize;
    let utrl = pmm::alloc_page()?;
    let utmrl = pmm::alloc_page()?;
    let ucd = pmm::alloc_contiguous(slots, 1)?;
    let data = pmm::alloc_page()?;

    // Without 64-bit addressing every DMA buffer must sit below 4 GiB.
    let top = utrl.max(utmrl).max(ucd + slots * UCD_SIZE).max(data + 4096);
    if cap & CAP_64AS == 0 && top > u32::MAX as usize {
        crate::kprintln!("ufs: CAP.64AS=0 but DMA buffers are above 4 GiB ({:#x})", top);
        return None;
    }
    cache::clean_inval_dcache_range(utrl, utrl + 4096);
    cache::clean_inval_dcache_range(utmrl, utmrl + 4096);

    let mut hci = UfsHci {
        mmio,
        slots,
        utrl,
        utmrl,
        ucd,
        data,
        ready: false,
        capacity_lba: 0,
        block_size: 512,
    };
    if let Err(e) = hci.bringup() {
        crate::kprintln!("ufs: bring-up failed: {} (HCS {:#x} IS {:#x})", e, hci.r(REG_HCS), hci.r(REG_IS));
        return None;
    }
    hci.ready = true;
    Some(hci)
}
