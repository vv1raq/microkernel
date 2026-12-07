//! Qualcomm SMMUv2 / `qcom,qsmmu-v500` core.
//!
//! This is a standalone port of the parts of Linux `arm-smmu.c` and
//! `io-pgtable-arm.c` that the kernel needs: stream matching (SMR/S2CR),
//! context banks, 4 KiB stage-1 LPAE page tables (3 levels, 39-bit IOVA),
//! map/unmap, TLB invalidation and fault status. Secure/stage-2 contexts are
//! deliberately out of scope.
use crate::arch::aarch64::cache;
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::mm::pmm;
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SmmuKind {
    ArmSmmu,
    QsmmuV500,
    QsmmuV2,
}

#[derive(Clone, Copy)]
pub struct Features {
    pub stage1: bool,
    pub stage2: bool,
    pub nested: bool,
    pub stream_match: bool,
    pub coherent_walk: bool,
    pub vmid16: bool,
    pub aarch64_4k: bool,
    pub num_smr: usize,
    pub num_cb: usize,
    pub ias: u8,
    pub oas: u8,
}

#[derive(Clone, Copy)]
pub struct Smmu {
    pub kind: SmmuKind,
    pub mmio: Mmio,
    pub idr0: u32,
    pub idr1: u32,
    pub idr2: u32,
    pub node: &'static str,
    pub skip_init: bool,
    pub irq: u32,
    pub features: Features,
}

const MAX: usize = 8;
static SMMUS: SpinLock<[Option<Smmu>; MAX]> = SpinLock::new([None; MAX]);
static MAP_LOCK: SpinLock<()> = SpinLock::new(());

const SID_DISPLAY: u32 = 0x820;
const IOVA_BASE: usize = 0x3000_0000;
const IOVA_LIMIT: usize = 0x4000_0000;

// GR0
const GR0_SMR: usize = 0x800;
const GR0_S2CR: usize = 0xc00;
const GR0_ID0: usize = 0x20;
const GR0_ID1: usize = 0x24;
const GR0_SGFSR: usize = 0x48;
const GR0_TLBIVMID: usize = 0x64;
const GR0_TLBIALLNSNH: usize = 0x68;
const GR0_TLBGSYNC: usize = 0x70;
const GR0_TLBGSTATUS: usize = 0x74;

// GR1
const GR1_CBAR: usize = 0x0;

// Context bank
const CB_SCTLR: usize = 0x00;
const CB_TTBR0: usize = 0x20;
const CB_TCR: usize = 0x30;
const CB_S1_MAIR0: usize = 0x38;
const CB_FSR: usize = 0x58;
const CB_FAR: usize = 0x60;
const CB_FSYNR0: usize = 0x68;
const CB_S1_TLBIVA: usize = 0x600;
const CB_S1_TLBIALL: usize = 0x618;
const CB_TLBSYNC: usize = 0x7f0;
const CB_TLBSTATUS: usize = 0x7f4;

const SMR_VALID: u32 = 1 << 31;
const S2CR_TYPE_TRANS: u32 = 0;
const S2CR_CBNDX: u32 = 0xff;
const CBAR_TYPE_S1_S2_BYPASS: u32 = 1 << 16;
const SCTLR_M: u32 = 1;
const SCTLR_AFE: u32 = 1 << 2;
const SCTLR_TRE: u32 = 1 << 1;
const ID1_PAGESIZE: u32 = 1 << 31;

const LPAE_TABLE: u64 = 0x3;
const LPAE_PAGE: u64 = 0x3;
const LPAE_BLOCK: u64 = 0x1;
const LPAE_ATTR_COMMON: u64 = (1 << 10) | (3 << 8) | (1 << 5) | (1 << 2);
const LPAE_ATTR: u64 = LPAE_ATTR_COMMON | LPAE_PAGE;
const LPAE_ATTR_BLOCK: u64 = LPAE_ATTR_COMMON | LPAE_BLOCK;
const LPAE_ATTR_S2: u64 = LPAE_ATTR_COMMON | (3 << 6) | LPAE_PAGE;
const LPAE_ATTR_S2_BLOCK: u64 = LPAE_ATTR_COMMON | (3 << 6) | LPAE_BLOCK;
const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;
const L1_BLOCK: usize = 1 << 30;
const L2_BLOCK: usize = 1 << 21;

static FAULT_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_FAULT: AtomicU32 = AtomicU32::new(0);
static IRQ_ARMED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
pub struct Context {
    pub sid: u32,
    pub cb: usize,
    pub asid: u16,
    pub vmid: u16,
    pub pgd: usize,
    pub owned: bool,
    pub stage2: bool,
    pub secure: bool,
}

const EMPTY_CTX: Option<Context> = None;
static CONTEXTS: SpinLock<[Option<Context>; 8]> = SpinLock::new([EMPTY_CTX; 8]);
static DISPLAY_CTX: SpinLock<Option<Context>> = SpinLock::new(None);

fn decode_features(id0: u32, id1: u32, id2: u32) -> Features {
    Features {
        stage1: id0 & (1 << 30) != 0,
        stage2: id0 & (1 << 29) != 0,
        nested: id0 & (1 << 28) != 0,
        stream_match: id0 & (1 << 27) != 0,
        coherent_walk: id0 & (1 << 26) != 0,
        vmid16: id2 & (1 << 15) != 0,
        aarch64_4k: id2 & (1 << 12) != 0,
        num_smr: (id0 & 0xff) as usize,
        num_cb: (id1 & 0xff) as usize,
        ias: (id2 & 0xf) as u8,
        oas: ((id2 >> 4) & 0xf) as u8,
    }
}

fn table_ptr(pa: usize) -> *mut u64 {
    pa as *mut u64
}

fn clean_table(pa: usize) {
    cache::clean_inval_dcache_range(pa, pa + 4096);
}

fn alloc_table() -> Option<usize> {
    let p = pmm::alloc_page()?;
    clean_table(p);
    Some(p)
}

impl Smmu {
    fn cb_page(&self, cb: usize) -> usize {
        let pgshift = if self.idr1 & ID1_PAGESIZE != 0 { 16 } else { 12 };
        let numpage = 1usize << (((self.idr1 >> 28) & 0x7) + 1);
        self.mmio.base() + ((numpage + cb) << pgshift)
    }

    fn gr1(&self) -> usize {
        let pgshift = if self.idr1 & ID1_PAGESIZE != 0 { 16 } else { 12 };
        self.mmio.base() + (1 << pgshift)
    }

    fn cbar(&self, cb: usize) -> u32 {
        unsafe { read_volatile((self.gr1() + GR1_CBAR + cb * 4) as *const u32) }
    }

    fn context_for_sid(&self, sid: u32) -> Option<usize> {
        let nsmr = (self.idr0 & 0xff) as usize;
        for i in 0..nsmr {
            let smr = self.mmio.r32(GR0_SMR + i * 4);
            if smr & SMR_VALID == 0 {
                continue;
            }
            let id = smr & 0xffff;
            let mask = (smr >> 16) & 0x7fff;
            if (sid & !mask) == (id & !mask) {
                let s2cr = self.mmio.r32(GR0_S2CR + i * 4);
                if (s2cr & 0x3_0000) >> 16 == S2CR_TYPE_TRANS {
                    return Some((s2cr & S2CR_CBNDX) as usize);
                }
            }
        }
        None
    }

    fn free_smr(&self) -> Option<usize> {
        let nsmr = (self.idr0 & 0xff) as usize;
        (0..nsmr).find(|&i| self.mmio.r32(GR0_SMR + i * 4) & SMR_VALID == 0)
    }

    fn context_used(&self, cb: usize) -> bool {
        let nsmr = (self.idr0 & 0xff) as usize;
        (0..nsmr).any(|i| {
            let s2cr = self.mmio.r32(GR0_S2CR + i * 4);
            (s2cr & 0x3_0000) >> 16 == S2CR_TYPE_TRANS && (s2cr & S2CR_CBNDX) as usize == cb
        })
    }

    /// Basic global reset. On SM6375 the bootloader owns the SMMU, so this is
    /// only used when `qcom,skip-init` is absent.
    fn reset(&self) {
        self.mmio.w32(0x00, 0); // sCR0
        self.mmio.w32(0x10, 0); // sACR
        let nsmr = (self.idr0 & 0xff) as usize;
        for i in 0..nsmr {
            self.mmio.w32(GR0_SMR + i * 4, 0);
            self.mmio.w32(GR0_S2CR + i * 4, 0x2_0000); // fault
        }
        for cb in 0..((self.idr1 & 0xff) as usize) {
            unsafe { write_volatile((self.cb_page(cb) + CB_SCTLR) as *mut u32, 0) };
        }
        self.mmio.w32(GR0_TLBIALLNSNH, 0);
        self.mmio.w32(GR0_TLBGSYNC, 0);
    }

    fn init_context_s2(&self, cb: usize, vttbr: usize, vmid: u16) {
        let p = self.cb_page(cb);
        unsafe {
            write_volatile((p + CB_SCTLR) as *mut u32, 0);
            // Stage-2 VTCR: 39-bit IPA, 4K granule, WBWA walks.
            let vtcr: u32 = 25 | (1 << 8) | (1 << 10) | (3 << 12);
            write_volatile((p + CB_TCR) as *mut u32, vtcr);
            write_volatile((p + CB_TTBR0) as *mut u64, (vttbr as u64 & ADDR_MASK) | ((vmid as u64) << 48));
            write_volatile((p + CB_SCTLR) as *mut u32, SCTLR_M | SCTLR_AFE | SCTLR_TRE);
        }
        // CBAR_TYPE = S2_TRANS, VMID in the low byte.
        let cbar = (vmid as u32) & 0xff;
        unsafe { write_volatile((self.gr1() + GR1_CBAR + cb * 4) as *mut u32, cbar) };
    }

    fn init_context(&self, cb: usize, pgd: usize, asid: u16) {
        let p = self.cb_page(cb);
        unsafe {
            write_volatile((p + CB_SCTLR) as *mut u32, 0);
            // 39-bit, 4K granule, WBWA walks, inner-shareable.
            let tcr: u32 = 25 | (1 << 8) | (1 << 10) | (3 << 12);
            write_volatile((p + CB_TCR) as *mut u32, tcr);
            write_volatile((p + CB_TTBR0) as *mut u64, (pgd as u64 & ADDR_MASK) | ((asid as u64) << 48));
            // attr0 = device, attr1 = normal WB.
            write_volatile((p + CB_S1_MAIR0) as *mut u32, 0x00 | (0xff << 8) | (0x44 << 16));
            write_volatile((p + CB_SCTLR) as *mut u32, SCTLR_M | SCTLR_AFE | SCTLR_TRE);
        }
        // S1 translation, S2 bypass.
        unsafe { write_volatile((self.gr1() + GR1_CBAR + cb * 4) as *mut u32, CBAR_TYPE_S1_S2_BYPASS) };
    }

    fn program_stream(&self, smr: usize, sid: u32, cb: usize) {
        self.mmio.w32(GR0_S2CR + smr * 4, S2CR_TYPE_TRANS | cb as u32);
        self.mmio.w32(GR0_SMR + smr * 4, SMR_VALID | sid);
    }

    fn tlbi_all(&self, cb: usize) {
        let p = self.cb_page(cb);
        unsafe {
            write_volatile((p + CB_S1_TLBIALL) as *mut u32, 0);
            write_volatile((p + CB_TLBSYNC) as *mut u32, 0);
            for _ in 0..100_000 {
                if read_volatile((p + CB_TLBSTATUS) as *const u32) & 1 == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
        }
    }

    fn tlbi_iova(&self, cb: usize, iova: usize) {
        let p = self.cb_page(cb);
        unsafe {
            write_volatile((p + CB_S1_TLBIVA) as *mut u32, iova as u32);
            write_volatile((p + CB_TLBSYNC) as *mut u32, 0);
            for _ in 0..100_000 {
                if read_volatile((p + CB_TLBSTATUS) as *const u32) & 1 == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
        }
    }

    pub fn fault_status(&self, cb: usize) -> Option<(u32, u32, u32)> {
        let p = self.cb_page(cb);
        unsafe {
            let fsr = read_volatile((p + CB_FSR) as *const u32);
            if fsr == 0 {
                return None;
            }
            let far = read_volatile((p + CB_FAR) as *const u32);
            let fsynr = read_volatile((p + CB_FSYNR0) as *const u32);
            write_volatile((p + CB_FSR) as *mut u32, fsr);
            Some((fsr, far, fsynr))
        }
    }

    pub fn global_fault(&self) -> Option<u32> {
        let v = self.mmio.r32(GR0_SGFSR);
        if v != 0 {
            self.mmio.w32(GR0_SGFSR, v);
            Some(v)
        } else {
            None
        }
    }
}

fn walk_create(pgd: usize, iova: usize) -> Option<*mut u64> {
    let l1 = table_ptr(pgd);
    let (i1, i2) = ((iova >> 30) & 0x1ff, (iova >> 21) & 0x1ff);
    let e1 = unsafe { read_volatile(l1.add(i1)) };
    let l2 = if e1 & 3 == LPAE_TABLE {
        table_ptr((e1 & ADDR_MASK) as usize)
    } else if e1 & 3 == LPAE_BLOCK {
        // Split a 1 GiB block into 512 2 MiB blocks.
        let t = alloc_table()?;
        let base = e1 & ADDR_MASK;
        for k in 0..512 {
            unsafe {
                write_volatile(
                    (t as *mut u64).add(k),
                    base + (k as u64) * L2_BLOCK as u64 | LPAE_ATTR_BLOCK,
                )
            };
        }
        unsafe { write_volatile(l1.add(i1), t as u64 | LPAE_TABLE) };
        clean_table(t);
        clean_table(pgd);
        table_ptr(t)
    } else if e1 == 0 {
        let t = alloc_table()?;
        unsafe { write_volatile(l1.add(i1), t as u64 | LPAE_TABLE) };
        clean_table(pgd);
        table_ptr(t)
    } else {
        return None;
    };
    let e2 = unsafe { read_volatile(l2.add(i2)) };
    if e2 & 3 == LPAE_TABLE {
        return Some(table_ptr((e2 & ADDR_MASK) as usize));
    }
    if e2 & 3 == 1 {
        // Split a 2 MiB block into 512 pages.
        let t = alloc_table()?;
        let base = e2 & ADDR_MASK;
        for k in 0..512 {
            unsafe { write_volatile((t as *mut u64).add(k), base + (k as u64) * 4096 | LPAE_ATTR) };
        }
        unsafe { write_volatile(l2.add(i2), t as u64 | LPAE_TABLE) };
        clean_table(t);
        clean_table(l2 as usize);
        return Some(table_ptr(t));
    }
    if e2 == 0 {
        let t = alloc_table()?;
        unsafe { write_volatile(l2.add(i2), t as u64 | LPAE_TABLE) };
        clean_table(l2 as usize);
        return Some(table_ptr(t));
    }
    None
}

fn map_page_attr(pgd: usize, iova: usize, pa: usize, attr: u64) -> bool {
    let Some(l3) = walk_create(pgd, iova) else {
        return false;
    };
    let i3 = (iova >> 12) & 0x1ff;
    let e = unsafe { read_volatile(l3.add(i3)) };
    if e != 0 {
        return false;
    }
    unsafe { write_volatile(l3.add(i3), (pa as u64 & ADDR_MASK) | attr) };
    clean_table(l3 as usize);
    true
}

fn map_page(pgd: usize, iova: usize, pa: usize) -> bool {
    map_page_attr(pgd, iova, pa, LPAE_ATTR)
}

fn map_block_attr(pgd: usize, iova: usize, pa: usize, level: usize, attr: u64) -> bool {
    if level == 1 {
        let l1 = table_ptr(pgd);
        let i1 = (iova >> 30) & 0x1ff;
        if unsafe { read_volatile(l1.add(i1)) } != 0 {
            return false;
        }
        unsafe { write_volatile(l1.add(i1), (pa as u64 & ADDR_MASK) | attr) };
        clean_table(pgd);
        return true;
    }
    let l1 = table_ptr(pgd);
    let i1 = (iova >> 30) & 0x1ff;
    let e1 = unsafe { read_volatile(l1.add(i1)) };
    let l2 = if e1 & 3 == LPAE_TABLE {
        table_ptr((e1 & ADDR_MASK) as usize)
    } else if e1 == 0 {
        let Some(t) = alloc_table() else { return false };
        unsafe { write_volatile(l1.add(i1), t as u64 | LPAE_TABLE) };
        clean_table(pgd);
        table_ptr(t)
    } else {
        return false;
    };
    let i2 = (iova >> 21) & 0x1ff;
    if unsafe { read_volatile(l2.add(i2)) } != 0 {
        return false;
    }
    unsafe { write_volatile(l2.add(i2), (pa as u64 & ADDR_MASK) | attr) };
    clean_table(l2 as usize);
    true
}

fn map_block(pgd: usize, iova: usize, pa: usize, level: usize) -> bool {
    map_block_attr(pgd, iova, pa, level, LPAE_ATTR_BLOCK)
}

fn unmap_page(pgd: usize, iova: usize) -> bool {
    let l1 = table_ptr(pgd);
    let (i1, i2, i3) = ((iova >> 30) & 0x1ff, (iova >> 21) & 0x1ff, (iova >> 12) & 0x1ff);
    let e1 = unsafe { read_volatile(l1.add(i1)) };
    if e1 & 3 != LPAE_TABLE {
        return false;
    }
    let l2 = table_ptr((e1 & ADDR_MASK) as usize);
    let e2 = unsafe { read_volatile(l2.add(i2)) };
    if e2 & 3 != LPAE_TABLE {
        return false;
    }
    let l3 = table_ptr((e2 & ADDR_MASK) as usize);
    let e3 = unsafe { read_volatile(l3.add(i3)) };
    if e3 == 0 {
        return false;
    }
    unsafe { write_volatile(l3.add(i3), 0) };
    clean_table(l3 as usize);
    true
}

fn translate(pgd: usize, iova: usize) -> Option<usize> {
    let l1 = table_ptr(pgd);
    let e1 = unsafe { read_volatile(l1.add((iova >> 30) & 0x1ff)) };
    if e1 & 3 != LPAE_TABLE {
        return None;
    }
    let l2 = table_ptr((e1 & ADDR_MASK) as usize);
    let e2 = unsafe { read_volatile(l2.add((iova >> 21) & 0x1ff)) };
    if e2 & 3 == 1 {
        return Some(((e2 & ADDR_MASK) as usize) | (iova & 0x1f_ffff));
    }
    if e2 & 3 != LPAE_TABLE {
        return None;
    }
    let l3 = table_ptr((e2 & ADDR_MASK) as usize);
    let e3 = unsafe { read_volatile(l3.add((iova >> 12) & 0x1ff)) };
    if e3 & 3 != LPAE_PAGE {
        return None;
    }
    Some((((e3 & ADDR_MASK) as usize) | (iova & 0xfff)) as usize)
}

/// Attach a stream ID to a fresh stage-1 context, or reuse the bootloader's
/// existing SMR mapping. Returns the context descriptor.
pub fn attach(sid: u32, asid: u16) -> Option<Context> {
    if let Some(c) = CONTEXTS.lock().iter().flatten().copied().find(|c| c.sid == sid) {
        return Some(c);
    }
    let smmu = SMMUS.lock().iter().flatten().copied().next()?;
    let _g = MAP_LOCK.lock();

    let (smr, cb, pgd, owned) = if let Some(cb) = smmu.context_for_sid(sid) {
        let p = smmu.cb_page(cb);
        let ttbr = unsafe { read_volatile((p + CB_TTBR0) as *const u64) };
        let pgd = (ttbr & ADDR_MASK) as usize;
        if pgd == 0 {
            let pgd = alloc_table()?;
            smmu.init_context(cb, pgd, asid);
            (usize::MAX, cb, pgd, true)
        } else {
            (usize::MAX, cb, pgd, false)
        }
    } else {
        let smr = smmu.free_smr()?;
        let numcb = (smmu.idr1 & 0xff) as usize;
        let cb = (0..numcb).rev().find(|&c| !smmu.context_used(c))?;
        let pgd = alloc_table()?;
        smmu.init_context(cb, pgd, asid);
        smmu.program_stream(smr, sid, cb);
        (smr, cb, pgd, true)
    };
    let _ = smr;
    let ctx = Context { sid, cb, asid, vmid: 0, pgd, owned, stage2: false, secure: false };
    if let Some(slot) = CONTEXTS.lock().iter_mut().find(|s| s.is_none()) {
        *slot = Some(ctx);
    }
    if sid == SID_DISPLAY {
        *DISPLAY_CTX.lock() = Some(ctx);
    }
    Some(ctx)
}

/// Attach a stream ID using a stage-2 (IPA -> PA) context. The IPA is the
/// address the device sees; call `map()` with `ctx.stage2 == true`.
pub fn attach_stage2(sid: u32, vmid: u16) -> Option<Context> {
    if CONTEXTS.lock().iter().flatten().any(|c| c.sid == sid) {
        return None;
    }
    let smmu = SMMUS.lock().iter().flatten().copied().next()?;
    if !smmu.features.stage2 {
        crate::kprintln!("iommu: stage-2 not supported by this SMMU");
        return None;
    }
    let _g = MAP_LOCK.lock();
    let smr = smmu.free_smr()?;
    let cb = (0..smmu.features.num_cb)
        .rev()
        .find(|&c| !smmu.context_used(c))?;
    let pgd = alloc_table()?;
    smmu.init_context_s2(cb, pgd, vmid);
    smmu.program_stream(smr, sid, cb);
    let ctx = Context { sid, cb, asid: 0, vmid, pgd, owned: true, stage2: true, secure: false };
    if let Some(slot) = CONTEXTS.lock().iter_mut().find(|s| s.is_none()) {
        *slot = Some(ctx);
    }
    Some(ctx)
}

/// Secure context banks are programmed by the secure monitor/TZ. Non-secure
/// EL1 cannot write them safely, so this returns an explicit diagnostic
/// instead of touching secure SMMU state.
pub fn attach_secure(_sid: u32, _asid: u16) -> Option<Context> {
    crate::kprintln!("iommu: secure context requires TZ/EL3; not programmed from NS EL1");
    None
}

fn unmap_any(pgd: usize, iova: usize) -> bool {
    let l1 = table_ptr(pgd);
    let (i1, i2, i3) = ((iova >> 30) & 0x1ff, (iova >> 21) & 0x1ff, (iova >> 12) & 0x1ff);
    let e1 = unsafe { read_volatile(l1.add(i1)) };
    if e1 & 3 == LPAE_BLOCK {
        unsafe { write_volatile(l1.add(i1), 0) };
        clean_table(pgd);
        return true;
    }
    if e1 & 3 != LPAE_TABLE {
        return false;
    }
    let l2 = table_ptr((e1 & ADDR_MASK) as usize);
    let e2 = unsafe { read_volatile(l2.add(i2)) };
    if e2 & 3 == LPAE_BLOCK {
        unsafe { write_volatile(l2.add(i2), 0) };
        clean_table(l2 as usize);
        return true;
    }
    if e2 & 3 != LPAE_TABLE {
        return false;
    }
    let l3 = table_ptr((e2 & ADDR_MASK) as usize);
    let e3 = unsafe { read_volatile(l3.add(i3)) };
    if e3 == 0 {
        return false;
    }
    unsafe { write_volatile(l3.add(i3), 0) };
    clean_table(l3 as usize);
    true
}

pub fn map(ctx: &Context, iova: usize, pa: usize, len: usize) -> bool {
    if iova & 0xfff != 0 || pa & 0xfff != 0 || len == 0 || len & 0xfff != 0 {
        return false;
    }
    let _g = MAP_LOCK.lock();
    let mut off = 0usize;
    while off < len {
        let (i, p) = (iova + off, pa + off);
        let rem = len - off;
        let (page_attr, block_attr) = if ctx.stage2 {
            (LPAE_ATTR_S2, LPAE_ATTR_S2_BLOCK)
        } else {
            (LPAE_ATTR, LPAE_ATTR_BLOCK)
        };
        let ok = if i & (L1_BLOCK - 1) == 0 && p & (L1_BLOCK - 1) == 0 && rem >= L1_BLOCK {
            map_block_attr(ctx.pgd, i, p, 1, block_attr)
        } else if i & (L2_BLOCK - 1) == 0 && p & (L2_BLOCK - 1) == 0 && rem >= L2_BLOCK {
            map_block_attr(ctx.pgd, i, p, 2, block_attr)
        } else {
            map_page_attr(ctx.pgd, i, p, page_attr)
        };
        if !ok {
            for undo in (0..off).step_by(4096) {
                let _ = unmap_any(ctx.pgd, iova + undo);
            }
            return false;
        }
        off += if i & (L1_BLOCK - 1) == 0 && p & (L1_BLOCK - 1) == 0 && rem >= L1_BLOCK {
            L1_BLOCK
        } else if i & (L2_BLOCK - 1) == 0 && p & (L2_BLOCK - 1) == 0 && rem >= L2_BLOCK {
            L2_BLOCK
        } else {
            4096
        };
    }
    if let Some(smmu) = SMMUS.lock().iter().flatten().copied().next() {
        smmu.tlbi_all(ctx.cb);
    }
    true
}

pub fn unmap(ctx: &Context, iova: usize, len: usize) -> bool {
    if iova & 0xfff != 0 || len == 0 || len & 0xfff != 0 {
        return false;
    }
    let _g = MAP_LOCK.lock();
    let mut ok = true;
    for off in (0..len).step_by(4096) {
        ok &= unmap_any(ctx.pgd, iova + off);
    }
    if let Some(smmu) = SMMUS.lock().iter().flatten().copied().next() {
        smmu.tlbi_all(ctx.cb);
    }
    ok
}

pub fn translate_iova(ctx: &Context, iova: usize) -> Option<usize> {
    translate(ctx.pgd, iova)
}

fn scan_free_iova(pgd: usize) -> Option<usize> {
    let mut iova = IOVA_BASE;
    while iova < IOVA_LIMIT {
        if translate(pgd, iova).is_none() {
            return Some(iova);
        }
        iova += 4096;
    }
    None
}

/// Map a display buffer. If no 39-bit LPAE context is available, returns None.
pub fn map_display_buffer(pa: usize) -> Option<usize> {
    let ctx = *DISPLAY_CTX.lock();
    let ctx = match ctx {
        Some(c) => c,
        None => attach(SID_DISPLAY, 1)?,
    };
    let iova = scan_free_iova(ctx.pgd)?;
    if !map(&ctx, iova, pa, 4096) {
        return None;
    }
    crate::kprintln!(
        "iommu: display SID {:#x} cb {} iova {:#x} <- pa {:#x}",
        ctx.sid,
        ctx.cb,
        iova,
        pa
    );
    Some(iova)
}

pub fn display_context() -> Option<(usize, usize)> {
    let c = (*DISPLAY_CTX.lock())?;
    Some((c.cb, c.pgd))
}

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let kind = if node.has_compatible("qcom,qsmmu-v500") {
            SmmuKind::QsmmuV500
        } else if node.has_compatible("qcom,smmu-v2") {
            SmmuKind::QsmmuV2
        } else if node.has_compatible("arm,smmu-v3") || node.has_compatible("arm,mmu-500") {
            SmmuKind::ArmSmmu
        } else {
            return true;
        };
        if let Some((base, size)) = node.reg(0) {
            if base == 0 || size == 0 {
                return true;
            }
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                let idr0 = mmio.r32(GR0_ID0);
                let idr1 = mmio.r32(GR0_ID1);
                let idr2 = mmio.r32(0x28);
                let skip_init = node.prop("qcom,skip-init").is_some();
                let irq = node.prop("interrupts").and_then(Fdt::interrupts_first).unwrap_or(0);
                let features = decode_features(idr0, idr1, idr2);
                let s = Smmu { kind, mmio, idr0, idr1, idr2, node: node.name, skip_init, irq, features };
                if !skip_init {
                    s.reset();
                }
                found[n] = Some(s);
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("iommu: {} SMMU blocks (SMMUv2/qsmmu-v500)", n);
    }
    *SMMUS.lock() = found;
    n
}

pub fn count() -> usize {
    SMMUS.lock().iter().filter(|s| s.is_some()).count()
}

pub fn first() -> Option<Smmu> {
    SMMUS.lock().iter().flatten().copied().next()
}

/// Report and clear any pending display-context fault.
pub fn display_fault() -> Option<(u32, u32, u32)> {
    let ctx = (*DISPLAY_CTX.lock())?;
    let smmu = SMMUS.lock().iter().flatten().copied().next()?;
    smmu.fault_status(ctx.cb)
}

fn fault_irq() {
    let Some(smmu) = first() else {
        return;
    };
    let mut last = smmu.global_fault().unwrap_or(0);
    let ncb = smmu.features.num_cb.min(16);
    for cb in 0..ncb {
        if let Some((fsr, _far, _fsynr)) = smmu.fault_status(cb) {
            last = fsr;
        }
    }
    if last != 0 {
        LAST_FAULT.store(last, Ordering::Relaxed);
        FAULT_COUNT.fetch_add(1, Ordering::Relaxed);
    }
}

/// Register the global SMMU fault IRQ with the GIC. Call after GIC init.
pub fn init_irqs() -> Option<u32> {
    let s = first()?;
    if s.irq == 0 || IRQ_ARMED.swap(1, Ordering::AcqRel) != 0 {
        return None;
    }
    crate::arch::aarch64::irq::register(s.irq, fault_irq);
    crate::drivers::gic::enable_spi(
        s.irq,
        crate::config::GIC_DEFAULT_PRIORITY,
        crate::sched::smp::cpu_mpidr(crate::sched::smp::boot_cpu()),
    );
    Some(s.irq)
}

pub fn fault_stats() -> (u64, u32) {
    (FAULT_COUNT.load(Ordering::Relaxed), LAST_FAULT.load(Ordering::Relaxed))
}
