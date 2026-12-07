//! Qualcomm SMMUv2 / `qcom,qsmmu-v500` core.
//!
//! Standalone implementation of the SMMUv2 programming model needed by the
//! kernel: identification, stream matching, stage-1/stage-2 context banks,
//! 4 KiB LPAE page tables for 32..48-bit address spaces, map/unmap, hardware
//! ATS translation, TLB maintenance, per-context and global fault handling,
//! and multiple independent SMMU instances.
//!
//! This is not a copy of Linux `arm-smmu.c`. It implements the register
//! layouts and page-table formats from the ARM SMMUv2 architecture and the
//! documented Qualcomm `qsmmu-v500` behaviour.
//!
//! Security note: secure context banks belong to secure firmware (TZ/EL3).
//! `attach_secure()` programs them when the CPU actually executes in secure
//! state; from non-secure EL1 it refuses instead of pretending to own them.
use crate::arch::aarch64::{cache, cpu};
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
    pub ats: bool,
    pub vmid16: bool,
    pub aarch64_4k: bool,
    pub num_smr: usize,
    pub num_cb: usize,
    /// Input address size in bits (32, 36, 40, 42, 44 or 48).
    pub ias: u8,
    /// Output/physical address size in bits.
    pub oas: u8,
    /// Number of translation levels for the 4 KiB granule (3 or 4).
    pub levels: u8,
    /// First level of the page-table walk (0 or 1).
    pub start_level: u8,
}

/// `qcom,actlr` rule: an SMR id/mask plus the ACTLR value for matching streams.
#[derive(Clone, Copy)]
pub struct ActlrRule {
    pub id: u16,
    pub mask: u16,
    pub actlr: u32,
}

const EMPTY_ACTLR: ActlrRule = ActlrRule {
    id: 0,
    mask: 0,
    actlr: 0,
};

#[derive(Clone, Copy)]
pub struct Smmu {
    pub kind: SmmuKind,
    pub index: usize,
    pub mmio: Mmio,
    pub idr0: u32,
    pub idr1: u32,
    pub idr2: u32,
    pub node: &'static str,
    pub skip_init: bool,
    pub irq: u32,
    pub irqs: [u32; MAX_IRQS],
    pub num_irqs: u8,
    pub num_global_irqs: u8,
    pub actlrs: [ActlrRule; MAX_ACTLR],
    pub num_actlrs: u8,
    pub features: Features,
}

const MAX: usize = 8;
const MAX_IRQS: usize = 80;
const MAX_ACTLR: usize = 8;
static SMMUS: SpinLock<[Option<Smmu>; MAX]> = SpinLock::new([None; MAX]);
static MAP_LOCK: SpinLock<()> = SpinLock::new(());

const SID_DISPLAY: u32 = 0x820;
const IOVA_BASE: usize = 0x3000_0000;
const IOVA_LIMIT: usize = 0x4000_0000;

// GR0
const GR0_SCR0: usize = 0x00;
const GR0_SACR: usize = 0x10;
const GR0_ID0: usize = 0x20;
const GR0_ID1: usize = 0x24;
const GR0_ID2: usize = 0x28;
const GR0_SGFSR: usize = 0x48;
const GR0_TLBIVMID: usize = 0x64;
const GR0_TLBIALLNSNH: usize = 0x68;
const GR0_TLBGSYNC: usize = 0x70;
const GR0_TLBGSTATUS: usize = 0x74;
const GR0_SMR: usize = 0x800;
const GR0_S2CR: usize = 0xc00;

// GR1
const GR1_CBAR: usize = 0x0;
const GR1_CBA2R: usize = 0x800;

// Context bank
const CB_SCTLR: usize = 0x00;
const CB_ACTLR: usize = 0x04;
const CB_RESUME: usize = 0x08;
const CB_TCR2: usize = 0x10;
const CB_TTBR0: usize = 0x20;
const CB_TCR: usize = 0x30;
const CB_S1_MAIR0: usize = 0x38;
const CB_PAR: usize = 0x50;
const CB_FSR: usize = 0x58;
const CB_FAR: usize = 0x60;
const CB_FSYNR0: usize = 0x68;
const CB_S1_TLBIVA: usize = 0x600;
const CB_S1_TLBIASID: usize = 0x610;
const CB_S1_TLBIALL: usize = 0x618;
const CB_S1_TLBIVAL: usize = 0x620;
const CB_S2_TLBIIPAS2: usize = 0x630;
const CB_S2_TLBIIPAS2L: usize = 0x638;
const CB_TLBSYNC: usize = 0x7f0;
const CB_TLBSTATUS: usize = 0x7f4;
const CB_ATS1PR: usize = 0x800;
const CB_ATSR: usize = 0x8f0;

// sCR0
const SCR0_VMID16EN: u32 = 1 << 31;
const SCR0_GFIE: u32 = 1 << 2;
const SCR0_GFRE: u32 = 1 << 1;
const SCR0_GCFGFIE: u32 = 1 << 5;
const SCR0_GCFGFRE: u32 = 1 << 4;
const SCR0_CLIENTPD: u32 = 1 << 0;
// MMU-500/qsmmu-v500 sACR bit that locks cache configuration.
const SACR_MMU500_CACHE_LOCK: u32 = 1 << 26;

// SMR/S2CR/CBAR
const SMR_VALID: u32 = 1 << 31;
const S2CR_TYPE_TRANS: u32 = 0;
const S2CR_TYPE_BYPASS: u32 = 1 << 16;
const S2CR_TYPE_FAULT: u32 = 2 << 16;
const S2CR_CBNDX: u32 = 0xff;
const CBAR_TYPE_S1_S2_BYPASS: u32 = 1 << 16;
const CBAR_TYPE_S2_TRANS: u32 = 0;

// SCTLR
const SCTLR_M: u32 = 1;
const SCTLR_AFE: u32 = 1 << 2;
const SCTLR_TRE: u32 = 1 << 1;
const SCTLR_CFCFG: u32 = 1 << 7;
const SCTLR_CFIE: u32 = 1 << 6;
const SCTLR_CFRE: u32 = 1 << 5;

// Identification
const ID1_PAGESIZE: u32 = 1 << 31;
const ID2_VMID16: u32 = 1 << 15;

// LPAE descriptors
const LPAE_TABLE: u64 = 0x3;
const LPAE_PAGE: u64 = 0x3;
const LPAE_BLOCK: u64 = 0x1;
const ADDR_MASK: u64 = 0x000f_ffff_ffff_f000;
const ATSR_ACTIVE: u32 = 1;
const PAR_FAULT: u64 = 1;
const TCR2_SEP_UPSTREAM: u32 = 0x7 << 15;
const TCR2_AS: u32 = 1 << 4;

/// Mapping permissions.
pub const PROT_READ: u32 = 1 << 0;
pub const PROT_WRITE: u32 = 1 << 1;
/// Use Device memory attributes instead of Normal WB (for MMIO).
pub const PROT_DEVICE: u32 = 1 << 2;

static FAULT_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_FAULT: AtomicU32 = AtomicU32::new(0);
static LAST_FAR: AtomicU32 = AtomicU32::new(0);
static LAST_FSYNR: AtomicU32 = AtomicU32::new(0);
static LAST_CB: AtomicU32 = AtomicU32::new(0);
static IRQ_ARMED: AtomicU32 = AtomicU32::new(0);
static NEXT_ASID: AtomicU32 = AtomicU32::new(1);
static NEXT_VMID: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Copy)]
pub struct Context {
    pub smmu: u8,
    pub sid: u32,
    pub cb: usize,
    pub asid: u16,
    pub vmid: u16,
    pub pgd: usize,
    pub owned: bool,
    pub stage2: bool,
    pub secure: bool,
    pub ias: u8,
    pub oas: u8,
    pub start_level: u8,
}

const EMPTY_CTX: Option<Context> = None;
static CONTEXTS: SpinLock<[Option<Context>; 8]> = SpinLock::new([EMPTY_CTX; 8]);
static DISPLAY_CTX: SpinLock<Option<Context>> = SpinLock::new(None);

fn id_size_to_bits(v: u32) -> u8 {
    match v {
        0 => 32,
        1 => 36,
        2 => 40,
        3 => 42,
        4 => 44,
        _ => 48,
    }
}

fn levels_for(bits: u8) -> u8 {
    if bits > 39 {
        4
    } else {
        3
    }
}

fn ps_code(bits: u8) -> u32 {
    match bits {
        0..=32 => 0,
        33..=36 => 1,
        37..=40 => 2,
        41..=42 => 3,
        43..=44 => 4,
        _ => 5,
    }
}

/// Stage-1 TCR: 4 KiB granule, inner-shareable WBWA walks, TTBR1 disabled,
/// output size matching OAS. T0SZ selects the IAS.
fn tcr_stage1(ias: u8, oas: u8) -> u64 {
    let t0sz = (64u64 - ias as u64) & 0x3f;
    let mut v = t0sz | (1 << 8) | (1 << 10) | (3 << 12) | (1 << 23);
    v |= (ps_code(oas) as u64) << 32;
    v
}

/// Stage-2 VTCR: 4 KiB granule, SL0 from the table depth, PS from OAS.
fn vtcr_stage2(ias: u8, oas: u8, levels: u8) -> u32 {
    let t0sz = (64u32 - ias as u32) & 0x3f;
    let sl0 = levels.saturating_sub(2) as u32 & 0x3;
    (1 << 31)
        | t0sz
        | (1 << 8)
        | (1 << 10)
        | (3 << 12)
        | (sl0 << 6)
        | ((ps_code(oas) as u32) << 16)
}

fn pa_mask(oas: u8) -> u64 {
    if oas >= 64 {
        !0
    } else {
        (1u64 << oas) - 1
    }
}

fn decode_features(id0: u32, id1: u32, id2: u32) -> Features {
    let ias = id_size_to_bits(id2 & 0xf);
    let oas = id_size_to_bits((id2 >> 4) & 0xf);
    let levels = levels_for(ias);
    Features {
        stage1: id0 & (1 << 30) != 0,
        stage2: id0 & (1 << 29) != 0,
        nested: id0 & (1 << 28) != 0,
        stream_match: id0 & (1 << 27) != 0,
        coherent_walk: id0 & (1 << 14) != 0,
        // ID0.ATOSNS: address translation operations not supported.
        ats: id0 & (1 << 26) == 0,
        vmid16: id2 & ID2_VMID16 != 0,
        aarch64_4k: id2 & (1 << 12) != 0,
        num_smr: (id0 & 0xff) as usize,
        num_cb: (id1 & 0xff) as usize,
        ias,
        oas,
        levels,
        start_level: 4 - levels,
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

fn read32(pa: usize, off: usize) -> u32 {
    unsafe { read_volatile((pa + off) as *const u32) }
}

fn write32(pa: usize, off: usize, v: u32) {
    unsafe { write_volatile((pa + off) as *mut u32, v) }
}

fn read64(pa: usize, off: usize) -> u64 {
    unsafe { read_volatile((pa + off) as *const u64) }
}

fn write64(pa: usize, off: usize, v: u64) {
    unsafe { write_volatile((pa + off) as *mut u64, v) }
}

/// Descriptor attributes for a leaf/block at `level` in stage-1 or stage-2.
///
/// Stage-1 uses AttrIndx=1, which MAIR0 maps to Normal WB. Stage-2 has no
/// MAIR: the 4-bit MemAttr field is encoded directly, so use OIWB (0xf) and
/// read/write access permissions.
fn attrs(stage2: bool, level: u8, prot: u32) -> u64 {
    let ty = if level == 3 { LPAE_PAGE } else { LPAE_BLOCK };
    if stage2 {
        // S2AP[1:0]: 0b01 read-only, 0b11 read/write.
        let mut ap = 0;
        if prot & PROT_READ != 0 {
            ap |= 1 << 6;
        }
        if prot & PROT_WRITE != 0 {
            ap |= 2 << 6;
        }
        let mem = if prot & PROT_DEVICE != 0 { 1 << 2 } else { 0xf << 2 };
        (1 << 10) | (3 << 8) | ap | mem | ty
    } else {
        // Like Linux arm-smmu, leave NS=0: the context itself carries the
        // security state, so PTEs for a non-secure context do not set it.
        let attr = if prot & PROT_DEVICE != 0 { 0 } else { 1 };
        let ro = if prot & PROT_WRITE == 0 { 1 << 7 } else { 0 };
        (1 << 10) | (3 << 8) | ro | (attr << 2) | ty
    }
}

fn lvl_shift(level: u8) -> u32 {
    12 + 9 * (3 - level as u32)
}

fn index_at(iova: usize, level: u8) -> usize {
    ((iova >> lvl_shift(level)) & 0x1ff) as usize
}

fn block_size(level: u8) -> usize {
    1usize << lvl_shift(level)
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

    fn context_for_sid(&self, sid: u32) -> Option<usize> {
        for i in 0..self.features.num_smr {
            let smr = self.mmio.r32(GR0_SMR + i * 4);
            if smr & SMR_VALID == 0 {
                continue;
            }
            let id = smr & 0xffff;
            let mask = (smr >> 16) & 0x7fff;
            if (sid & !mask) != (id & !mask) {
                continue;
            }
            let s2cr = self.mmio.r32(GR0_S2CR + i * 4);
            if (s2cr >> 16) & 0x3 == S2CR_TYPE_TRANS >> 16 {
                return Some((s2cr & S2CR_CBNDX) as usize);
            }
        }
        None
    }

    fn free_smr(&self) -> Option<usize> {
        (0..self.features.num_smr)
            .find(|&i| self.mmio.r32(GR0_SMR + i * 4) & SMR_VALID == 0)
    }

    fn actlr_for(&self, sid: u32) -> Option<u32> {
        for rule in self.actlrs.iter().take(self.num_actlrs as usize) {
            let mask = rule.mask as u32;
            if (sid & !mask) == (rule.id as u32 & !mask) {
                return Some(rule.actlr);
            }
        }
        None
    }

    fn apply_actlr(&self, cb: usize, sid: u32) {
        if let Some(v) = self.actlr_for(sid) {
            write32(self.cb_page(cb), CB_ACTLR, v);
            // Flush stale entries after changing ACTLR, as the stock driver does.
            self.tlbi_all(cb);
        }
    }

    fn context_used(&self, cb: usize) -> bool {
        (0..self.features.num_smr).any(|i| {
            let s2cr = self.mmio.r32(GR0_S2CR + i * 4);
            (s2cr >> 16) & 0x3 == S2CR_TYPE_TRANS >> 16
                && (s2cr & S2CR_CBNDX) as usize == cb
        })
    }

    /// Reset stream matching and disable all client translations. Used only
    /// when the firmware did not hand the SMMU over with `qcom,skip-init`.
    fn reset(&self) {
        self.mmio.w32(GR0_SCR0, SCR0_CLIENTPD);
        self.mmio.w32(GR0_SACR, 0);
        for i in 0..self.features.num_smr {
            self.mmio.w32(GR0_SMR + i * 4, 0);
            self.mmio.w32(GR0_S2CR + i * 4, S2CR_TYPE_FAULT);
        }
        for cb in 0..self.features.num_cb {
            write32(self.cb_page(cb), CB_SCTLR, 0);
        }
        self.mmio.w32(GR0_TLBIALLNSNH, 0);
        self.mmio.w32(GR0_TLBGSYNC, 0);
        self.wait_global_tlb();
    }

    /// Qualcomm quirk: the bootloader may leave the MMU-500 cache-lock bit set
    /// in sACR. The non-secure copy can clear it only when the secure monitor
    /// allows it; verify the readback instead of assuming success.
    fn clear_cache_lock(&self) {
        let v = self.mmio.r32(GR0_SACR);
        if v & SACR_MMU500_CACHE_LOCK == 0 {
            return;
        }
        self.mmio.w32(GR0_SACR, v & !SACR_MMU500_CACHE_LOCK);
        if self.mmio.r32(GR0_SACR) & SACR_MMU500_CACHE_LOCK != 0 {
            crate::kprintln!("iommu: {} sACR cache lock is secure-owned", self.node);
        }
    }

    fn power_on(&self) {
        if self.skip_init {
            return;
        }
        let mut cr0 = SCR0_GFIE | SCR0_GFRE | SCR0_GCFGFIE | SCR0_GCFGFRE;
        if self.features.vmid16 {
            cr0 |= SCR0_VMID16EN;
        }
        self.mmio.w32(GR0_SCR0, cr0);
    }

    fn power_off(&self) {
        if !self.skip_init {
            self.mmio.set_bits(GR0_SCR0, SCR0_CLIENTPD);
        }
    }

    fn init_context(&self, cb: usize, pgd: usize, asid: u16) {
        let p = self.cb_page(cb);
        let tcr = tcr_stage1(self.features.ias, self.features.oas);
        write32(p, CB_SCTLR, 0);
        // TCR (0x30) is 32-bit; TCR[63:32] lives in TCR2 (0x10), which also
        // carries the upstream SEP and AArch64-ASID fields.
        write32(
            p,
            CB_TCR2,
            ((tcr >> 32) as u32) | TCR2_SEP_UPSTREAM | TCR2_AS,
        );
        write32(p, CB_TCR, tcr as u32);
        write64(
            p,
            CB_TTBR0,
            (pgd as u64 & ADDR_MASK) | (((asid as u64) & 0xffff) << 48),
        );
        write32(p, CB_S1_MAIR0, 0x00 | (0xff << 8) | (0x44 << 16));
        write32(
            p,
            CB_SCTLR,
            SCTLR_M | SCTLR_AFE | SCTLR_TRE | SCTLR_CFIE | SCTLR_CFRE,
        );
        unsafe {
            write_volatile(
                (self.gr1() + GR1_CBAR + cb * 4) as *mut u32,
                CBAR_TYPE_S1_S2_BYPASS,
            );
        }
    }

    fn init_context_s2(&self, cb: usize, vttbr: usize, vmid: u16) {
        let p = self.cb_page(cb);
        let vtcr = vtcr_stage2(self.features.ias, self.features.oas, self.features.levels);
        write32(p, CB_SCTLR, 0);
        write32(p, CB_TCR, vtcr);
        write64(
            p,
            CB_TTBR0,
            (vttbr as u64 & ADDR_MASK) | (((vmid as u64) & 0xffff) << 48),
        );
        write32(
            p,
            CB_SCTLR,
            SCTLR_M | SCTLR_AFE | SCTLR_TRE | SCTLR_CFIE | SCTLR_CFRE,
        );
        if self.features.vmid16 {
            self.mmio.set_bits(GR0_SCR0, SCR0_VMID16EN);
            unsafe {
                write_volatile(
                    (self.gr1() + GR1_CBA2R + cb * 4) as *mut u32,
                    ((vmid as u32) << 16) | 1,
                );
            }
        }
        unsafe {
            write_volatile(
                (self.gr1() + GR1_CBAR + cb * 4) as *mut u32,
                CBAR_TYPE_S2_TRANS | ((vmid as u32) & 0xff),
            );
        }
    }

    fn enable_cb_fault_irq(&self, cb: usize) {
        let p = self.cb_page(cb);
        let v = read32(p, CB_SCTLR);
        write32(p, CB_SCTLR, v | SCTLR_CFIE | SCTLR_CFRE);
    }

    fn enable_global_fault_irq(&self) {
        // Preserve the bootloader configuration; only turn on reporting.
        self.mmio.set_bits(
            GR0_SCR0,
            SCR0_GFIE | SCR0_GFRE | SCR0_GCFGFIE | SCR0_GCFGFRE,
        );
    }

    fn program_stream(&self, smr: usize, sid: u32, cb: usize) {
        self.mmio
            .w32(GR0_S2CR + smr * 4, S2CR_TYPE_TRANS | (cb as u32 & S2CR_CBNDX));
        self.mmio.w32(GR0_SMR + smr * 4, SMR_VALID | (sid & 0xffff));
    }

    fn wait_global_tlb(&self) {
        for _ in 0..100_000 {
            if self.mmio.r32(GR0_TLBGSTATUS) & 1 == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    fn wait_cb_tlb(&self, p: usize) {
        for _ in 0..100_000 {
            let st = unsafe { read_volatile((p + CB_TLBSTATUS) as *const u32) };
            if st & 1 == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    fn tlbi_all(&self, cb: usize) {
        let p = self.cb_page(cb);
        unsafe {
            write_volatile((p + CB_S1_TLBIALL) as *mut u32, 0);
            write_volatile((p + CB_TLBSYNC) as *mut u32, 0);
        }
        self.wait_cb_tlb(p);
    }

    fn tlbi_asid(&self, cb: usize, asid: u16) {
        let p = self.cb_page(cb);
        unsafe {
            write_volatile((p + CB_S1_TLBIASID) as *mut u32, asid as u32);
            write_volatile((p + CB_TLBSYNC) as *mut u32, 0);
        }
        self.wait_cb_tlb(p);
    }

    fn tlbi_iova(&self, cb: usize, iova: usize) {
        let p = self.cb_page(cb);
        write32(p, CB_S1_TLBIVA, iova as u32);
        if iova >> 32 != 0 {
            write32(p, CB_S1_TLBIVAL, (iova >> 32) as u32);
        }
        write32(p, CB_TLBSYNC, 0);
        self.wait_cb_tlb(p);
    }

    fn tlbi_ipa(&self, cb: usize, ipa: usize) {
        let p = self.cb_page(cb);
        write32(p, CB_S2_TLBIIPAS2, ipa as u32);
        if ipa >> 32 != 0 {
            write32(p, CB_S2_TLBIIPAS2L, (ipa >> 32) as u32);
        }
        write32(p, CB_TLBSYNC, 0);
        self.wait_cb_tlb(p);
    }

    fn set_stall(&self, cb: usize, stall: bool) {
        let p = self.cb_page(cb);
        let v = read32(p, CB_SCTLR);
        if stall {
            write32(p, CB_SCTLR, v | SCTLR_CFCFG);
        } else {
            write32(p, CB_SCTLR, v & !SCTLR_CFCFG);
        }
    }

    /// Resume a stalled transaction. `retry = true` retries the access,
    /// `false` terminates it with a fault.
    fn resume(&self, cb: usize, retry: bool) {
        write32(self.cb_page(cb), CB_RESUME, if retry { 0 } else { 1 });
    }

    fn tlbi_vmid(&self, vmid: u16) {
        self.mmio.w32(GR0_TLBIVMID, vmid as u32);
        self.mmio.w32(GR0_TLBGSYNC, 0);
        self.wait_global_tlb();
    }

    /// Invalidate the cache for a specific context (stage-1 or stage-2).
    fn tlbi_ctx(&self, ctx: &Context) {
        if ctx.stage2 {
            self.tlbi_vmid(ctx.vmid);
        } else {
            self.tlbi_all(ctx.cb);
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

    /// Hardware address translation (Address Translation Service, ATS1PR).
    /// Stage-1 only; stage-2 uses the software walk.
    pub fn atc_translate(&self, cb: usize, iova: usize) -> Option<usize> {
        if !self.features.ats {
            return None;
        }
        let p = self.cb_page(cb);
        write64(p, CB_ATS1PR, (iova & !0xfff) as u64);
        let mut timed_out = true;
        for _ in 0..100_000 {
            let st = unsafe { read_volatile((p + CB_ATSR) as *const u32) };
            if st & ATSR_ACTIVE == 0 {
                timed_out = false;
                break;
            }
            core::hint::spin_loop();
        }
        if timed_out {
            return None;
        }
        let par = read64(p, CB_PAR);
        if par & PAR_FAULT != 0 {
            return None;
        }
        Some((par & ADDR_MASK) as usize | (iova & 0xfff))
    }
}

/// Walk from `start` to `target`, allocating or splitting tables as needed.
fn walk_to_level(pgd: usize, iova: usize, start: u8, target: u8) -> Option<usize> {
    let mut table = pgd;
    let mut lvl = start;
    while lvl < target {
        let idx = index_at(iova, lvl);
        let slot = unsafe { read_volatile(table_ptr(table).add(idx)) };
        let next = if slot & 3 == LPAE_TABLE {
            (slot & ADDR_MASK) as usize
        } else if slot & 3 == LPAE_BLOCK && lvl > 0 {
            // Split a larger block into 512 entries of the next level. Keep
            // the parent's attribute bits (MemAttr/S2AP or AttrIndx/AP/NS);
            // only the descriptor type changes.
            let t = alloc_table()?;
            let base = slot & ADDR_MASK;
            let child = lvl + 1;
            let step = block_size(child) as u64;
            let child_ty = if child == 3 { LPAE_PAGE } else { LPAE_BLOCK };
            let attr = (slot & 0xfff & !0x3) | child_ty;
            for k in 0..512 {
                unsafe {
                    write_volatile(
                        table_ptr(t).add(k),
                        base + (k as u64) * step | attr,
                    )
                };
            }
            unsafe { write_volatile(table_ptr(table).add(idx), t as u64 | LPAE_TABLE) };
            clean_table(t);
            clean_table(table);
            t
        } else if slot == 0 {
            let t = alloc_table()?;
            unsafe { write_volatile(table_ptr(table).add(idx), t as u64 | LPAE_TABLE) };
            clean_table(table);
            t
        } else {
            return None;
        };
        table = next;
        lvl += 1;
    }
    Some(table)
}

fn map_leaf(ctx: &Context, iova: usize, pa: usize, level: u8, prot: u32) -> bool {
    let Some(table) = walk_to_level(ctx.pgd, iova, ctx.start_level, level) else {
        return false;
    };
    let idx = index_at(iova, level);
    let slot = unsafe { read_volatile(table_ptr(table).add(idx)) };
    let leaf = if level == 3 {
        slot & 3 == LPAE_PAGE
    } else {
        slot & 3 == LPAE_BLOCK
    };
    // An existing leaf may be replaced: splitting a block creates leaf
    // entries for the whole range, and carving a page/block inside it must
    // overwrite the inherited entry. A table descriptor is never replaced.
    if slot != 0 && !leaf {
        return false;
    }
    let val = (pa as u64 & pa_mask(ctx.oas) & ADDR_MASK) | attrs(ctx.stage2, level, prot);
    unsafe { write_volatile(table_ptr(table).add(idx), val) };
    clean_table(table);
    true
}

fn translate(pgd: usize, iova: usize, start: u8) -> Option<usize> {
    let mut table = pgd;
    let mut lvl = start;
    while lvl <= 3 {
        let idx = index_at(iova, lvl);
        let slot = unsafe { read_volatile(table_ptr(table).add(idx)) };
        if slot == 0 {
            return None;
        }
        if lvl == 3 {
            if slot & 3 == LPAE_PAGE {
                return Some(((slot & ADDR_MASK) as usize) | (iova & 0xfff));
            }
            return None;
        }
        if slot & 3 == LPAE_BLOCK && lvl > 0 {
            return Some(((slot & ADDR_MASK) as usize) | (iova & (block_size(lvl) - 1)));
        }
        if slot & 3 == LPAE_TABLE {
            table = (slot & ADDR_MASK) as usize;
        } else {
            return None;
        }
        lvl += 1;
    }
    None
}

/// Leaf descriptor for diagnostics/selftests (block or page).
fn pte_of(pgd: usize, iova: usize, start: u8) -> Option<u64> {
    let mut table = pgd;
    let mut lvl = start;
    while lvl <= 3 {
        let slot = unsafe { read_volatile(table_ptr(table).add(index_at(iova, lvl))) };
        if slot == 0 {
            return None;
        }
        if lvl == 3 {
            return Some(slot);
        }
        if slot & 3 == LPAE_BLOCK && lvl > 0 {
            return Some(slot);
        }
        if slot & 3 == LPAE_TABLE {
            table = (slot & ADDR_MASK) as usize;
        } else {
            return None;
        }
        lvl += 1;
    }
    None
}

fn unmap_at(pgd: usize, iova: usize, start: u8) -> bool {
    let mut table = pgd;
    let mut lvl = start;
    while lvl <= 3 {
        let idx = index_at(iova, lvl);
        let slot = unsafe { read_volatile(table_ptr(table).add(idx)) };
        if slot == 0 {
            return true;
        }
        if lvl == 3 {
            if slot & 3 == LPAE_PAGE {
                unsafe { write_volatile(table_ptr(table).add(idx), 0) };
                clean_table(table);
                return true;
            }
            return false;
        }
        if slot & 3 == LPAE_BLOCK {
            if lvl == 0 {
                return false;
            }
            unsafe { write_volatile(table_ptr(table).add(idx), 0) };
            clean_table(table);
            return true;
        }
        if slot & 3 == LPAE_TABLE {
            table = (slot & ADDR_MASK) as usize;
        } else {
            return false;
        }
        lvl += 1;
    }
    false
}

fn free_tree(table: usize, level: u8) {
    if level < 3 {
        for i in 0..512 {
            let e = unsafe { read_volatile(table_ptr(table).add(i)) };
            if e & 3 == LPAE_TABLE {
                free_tree((e & ADDR_MASK) as usize, level + 1);
            }
        }
    }
    pmm::free_page(table);
}

/// Software selftest for the LPAE walker. No SMMU hardware is touched
/// (`smmu = 0xff` makes TLB maintenance a no-op), so this runs on QEMU too.
pub fn selftest() -> bool {
    let mut ok = true;
    let test_ctx = |pgd, ias, oas, start_level, stage2| Context {
        smmu: 0xff,
        sid: 0,
        cb: 0,
        asid: 1,
        vmid: 1,
        pgd,
        owned: true,
        stage2,
        secure: false,
        ias,
        oas,
        start_level,
    };

    // 39-bit, 3-level stage-1: page, 1 GiB block, split, unmap.
    let Some(pgd) = alloc_table() else {
        return false;
    };
    let ctx = test_ctx(pgd, 39, 40, 1, false);
    let Some(data) = pmm::alloc_page() else {
        pmm::free_page(pgd);
        return false;
    };
    let iova = 0x3000_0000usize;
    ok &= map(&ctx, iova, data, 4096);
    ok &= translate_iova(&ctx, iova + 0x123) == Some(data + 0x123);

    let block_iova = 0x4000_0000usize;
    let block_pa = 0x4000_0000usize;
    ok &= map(&ctx, block_iova, block_pa, block_size(1));
    ok &= translate_iova(&ctx, block_iova + 0x12345) == Some(block_pa + 0x12345);

    let Some(carve) = pmm::alloc_page() else {
        pmm::free_page(pgd);
        pmm::free_page(data);
        return false;
    };
    ok &= map(&ctx, block_iova + 0x2000, carve, 4096);
    ok &= translate_iova(&ctx, block_iova + 0x2000) == Some(carve);
    ok &= translate_iova(&ctx, block_iova + 0x3000) == Some(block_pa + 0x3000);
    ok &= unmap(&ctx, block_iova + 0x2000, 4096);
    ok &= translate_iova(&ctx, block_iova + 0x2000).is_none();
    ok &= unmap(&ctx, iova, 4096);
    ok &= unmap(&ctx, block_iova, 4096);
    // The next 2 MiB entry is still a block descriptor.
    ok &= unmap(&ctx, block_iova + block_size(2), 4096);

    // Device/read-only attributes: AttrIndx must be 0 and AP[2] set.
    let dev_iova = 0x5000_0000usize;
    ok &= map_with_prot(&ctx, dev_iova, 0x5000_0000, 4096, PROT_READ | PROT_DEVICE);
    if let Some(pte) = pte_of(pgd, dev_iova, 1) {
        ok &= (pte >> 2) & 0x7 == 0;
        ok &= pte & (1 << 7) != 0;
    } else {
        ok = false;
    }
    ok &= unmap(&ctx, dev_iova, 4096);

    // 48-bit, 4-level stage-1: force a non-zero level-0 index.
    let Some(pgd48) = alloc_table() else {
        pmm::free_page(pgd);
        pmm::free_page(data);
        pmm::free_page(carve);
        return false;
    };
    let ctx48 = test_ctx(pgd48, 48, 40, 0, false);
    let Some(d48) = pmm::alloc_page() else {
        pmm::free_page(pgd);
        pmm::free_page(pgd48);
        pmm::free_page(data);
        pmm::free_page(carve);
        return false;
    };
    let iova48 = 0x80_0000_0000usize;
    ok &= map(&ctx48, iova48, d48, 4096);
    ok &= translate_iova(&ctx48, iova48 + 0xabc) == Some(d48 + 0xabc);
    ok &= unmap(&ctx48, iova48, 4096);

    // 40-bit, 4-level stage-2.
    let Some(pgd2) = alloc_table() else {
        pmm::free_page(pgd);
        pmm::free_page(pgd48);
        pmm::free_page(data);
        pmm::free_page(carve);
        pmm::free_page(d48);
        return false;
    };
    let ctx2 = test_ctx(pgd2, 40, 40, 0, true);
    let Some(d2) = pmm::alloc_page() else {
        pmm::free_page(pgd);
        pmm::free_page(pgd48);
        pmm::free_page(pgd2);
        pmm::free_page(data);
        pmm::free_page(carve);
        pmm::free_page(d48);
        return false;
    };
    let iova2 = 0x1_0000_0000usize;
    ok &= map(&ctx2, iova2, d2, 4096);
    ok &= translate_iova(&ctx2, iova2 + 0x10) == Some(d2 + 0x10);
    ok &= unmap(&ctx2, iova2, 4096);
    // Stage-2 read-only Device: S2AP=01 and MemAttr=0x1.
    let iova2_dev = 0x2_0000_0000usize;
    ok &= map_with_prot(&ctx2, iova2_dev, d2, 4096, PROT_READ | PROT_DEVICE);
    if let Some(pte) = pte_of(pgd2, iova2_dev, 0) {
        ok &= (pte >> 6) & 0x3 == 1;
        ok &= (pte >> 2) & 0xf == 1;
    } else {
        ok = false;
    }
    ok &= unmap(&ctx2, iova2_dev, 4096);

    free_tree(pgd, 1);
    free_tree(pgd48, 0);
    free_tree(pgd2, 0);
    pmm::free_page(data);
    pmm::free_page(carve);
    pmm::free_page(d48);
    pmm::free_page(d2);
    ok
}

fn scan_free_iova(ctx: &Context, len: usize) -> Option<usize> {
    let limit = if ctx.ias >= 63 {
        usize::MAX
    } else {
        1usize << ctx.ias
    };
    let limit = limit.min(IOVA_LIMIT);
    let mut iova = IOVA_BASE;
    while iova.saturating_add(len) <= limit {
        let mut free = true;
        for off in (0..len).step_by(4096) {
            if translate(ctx.pgd, iova + off, ctx.start_level).is_some() {
                free = false;
                break;
            }
        }
        if free {
            return Some(iova);
        }
        iova += 4096;
    }
    None
}

fn alloc_asid() -> u16 {
    let v = NEXT_ASID.fetch_add(1, Ordering::Relaxed);
    ((v & 0xffff) as u16).max(1)
}

fn alloc_vmid() -> u16 {
    let v = NEXT_VMID.fetch_add(1, Ordering::Relaxed);
    ((v & 0xffff) as u16).max(1)
}

pub fn attach(sid: u32, asid: u16) -> Option<Context> {
    if let Some(c) = CONTEXTS
        .lock()
        .iter()
        .flatten()
        .copied()
        .find(|c| c.sid == sid)
    {
        return Some(c);
    }
    let list = *SMMUS.lock();
    if let Some(s) = list
        .iter()
        .flatten()
        .find(|s| s.context_for_sid(sid).is_some())
    {
        return attach_on(s.index, sid, asid, false);
    }
    let s = list.iter().flatten().next()?;
    attach_on(s.index, sid, asid, false)
}

/// Attach a stream ID to a specific SMMU instance.
pub fn attach_on(index: usize, sid: u32, asid: u16, secure: bool) -> Option<Context> {
    if let Some(c) = CONTEXTS
        .lock()
        .iter()
        .flatten()
        .copied()
        .find(|c| c.sid == sid && c.smmu as usize == index)
    {
        return Some(c);
    }
    let smmu = by_index(index)?;
    let _g = MAP_LOCK.lock();
    let asid = if asid == 0 { alloc_asid() } else { asid };

    let (cb, pgd, owned, ias, start_level) = if let Some(cb) = smmu.context_for_sid(sid) {
        let p = smmu.cb_page(cb);
        let ttbr = read64(p, CB_TTBR0);
        let pgd = (ttbr & ADDR_MASK) as usize;
        if pgd != 0 {
            let tcr = read32(p, CB_TCR);
            let tg0 = (tcr >> 14) & 0x3;
            if tg0 != 0 {
                crate::kprintln!("iommu: cb {} uses a non-4K granule; unsupported", cb);
                return None;
            }
            let t0sz = (tcr & 0x3f) as u8;
            let ias = 64u8.saturating_sub(t0sz);
            let start_level = 4 - levels_for(ias);
            smmu.enable_cb_fault_irq(cb);
            (cb, pgd, false, ias, start_level)
        } else {
            let pgd = alloc_table()?;
            smmu.init_context(cb, pgd, asid);
            (cb, pgd, true, smmu.features.ias, smmu.features.start_level)
        }
    } else {
        let smr = smmu.free_smr()?;
        let cb = (0..smmu.features.num_cb)
            .rev()
            .find(|&c| !smmu.context_used(c))?;
        let pgd = alloc_table()?;
        smmu.init_context(cb, pgd, asid);
        smmu.program_stream(smr, sid, cb);
        (cb, pgd, true, smmu.features.ias, smmu.features.start_level)
    };

    smmu.apply_actlr(cb, sid);
    let ctx = Context {
        smmu: index as u8,
        sid,
        cb,
        asid,
        vmid: 0,
        pgd,
        owned,
        stage2: false,
        secure,
        ias,
        oas: smmu.features.oas,
        start_level,
    };
    if let Some(slot) = CONTEXTS.lock().iter_mut().find(|s| s.is_none()) {
        *slot = Some(ctx);
    }
    if sid == SID_DISPLAY {
        *DISPLAY_CTX.lock() = Some(ctx);
    }
    Some(ctx)
}

/// Attach a stream ID using a stage-2 (IPA -> PA) context.
pub fn attach_stage2(sid: u32, vmid: u16) -> Option<Context> {
    let list = *SMMUS.lock();
    let index = list
        .iter()
        .flatten()
        .find(|s| s.context_for_sid(sid).is_some())
        .or_else(|| list.iter().flatten().next())
        .map(|s| s.index)?;
    attach_stage2_on(index, sid, vmid)
}

pub fn attach_stage2_on(index: usize, sid: u32, vmid: u16) -> Option<Context> {
    if let Some(c) = CONTEXTS
        .lock()
        .iter()
        .flatten()
        .copied()
        .find(|c| c.sid == sid && c.smmu as usize == index)
    {
        return Some(c);
    }
    let smmu = by_index(index)?;
    if !smmu.features.stage2 {
        crate::kprintln!("iommu: stage-2 not supported by {}", smmu.node);
        return None;
    }
    if smmu.context_for_sid(sid).is_some() {
        crate::kprintln!(
            "iommu: SID {:#x} already has a stage-1 stream; refusing a second SMR",
            sid
        );
        return None;
    }
    let vmid = if vmid == 0 { alloc_vmid() } else { vmid };
    let _g = MAP_LOCK.lock();
    let smr = smmu.free_smr()?;
    let cb = (0..smmu.features.num_cb)
        .rev()
        .find(|&c| !smmu.context_used(c))?;
    let pgd = alloc_table()?;
    smmu.init_context_s2(cb, pgd, vmid);
    smmu.program_stream(smr, sid, cb);
    if let Some(actlr) = smmu.actlr_for(sid) {
        write32(smmu.cb_page(cb), CB_ACTLR, actlr);
        smmu.tlbi_vmid(vmid);
    }
    let ctx = Context {
        smmu: index as u8,
        sid,
        cb,
        asid: 0,
        vmid,
        pgd,
        owned: true,
        stage2: true,
        secure: false,
        ias: smmu.features.ias,
        oas: smmu.features.oas,
        start_level: smmu.features.start_level,
    };
    if let Some(slot) = CONTEXTS.lock().iter_mut().find(|s| s.is_none()) {
        *slot = Some(ctx);
    }
    Some(ctx)
}

/// Secure context banks are only programmable from secure state. When the
/// kernel really runs in secure mode this attaches and programs the bank
/// through the secure register view; otherwise it refuses.
pub fn attach_secure(sid: u32, asid: u16) -> Option<Context> {
    if cpu::current_el() < 3 {
        crate::kprintln!(
            "iommu: secure SID {:#x} requires TZ/EL3; NS EL1 cannot program it",
            sid
        );
        return None;
    }
    let index = first()?.index;
    attach_on(index, sid, asid, true)
}

pub fn map(ctx: &Context, iova: usize, pa: usize, len: usize) -> bool {
    map_with_prot(ctx, iova, pa, len, PROT_READ | PROT_WRITE)
}

/// Map with explicit permissions/attributes (`PROT_READ`, `PROT_WRITE`,
/// `PROT_DEVICE`).
pub fn map_with_prot(
    ctx: &Context,
    iova: usize,
    pa: usize,
    len: usize,
    prot: u32,
) -> bool {
    if iova & 0xfff != 0 || pa & 0xfff != 0 || len == 0 || len & 0xfff != 0 {
        return false;
    }
    if prot & (PROT_READ | PROT_WRITE) == 0 {
        return false;
    }
    let Some(end) = (iova as u64).checked_add(len as u64) else {
        return false;
    };
    if end > (1u64 << ctx.ias) {
        return false;
    }
    let Some(pa_end) = (pa as u64).checked_add(len as u64) else {
        return false;
    };
    if pa_end > (1u64 << ctx.oas) {
        return false;
    }
    let _g = MAP_LOCK.lock();
    let mut off = 0usize;
    while off < len {
        let i = iova + off;
        let p = pa + off;
        let rem = len - off;
        let (lvl, step) = if rem >= block_size(1)
            && i & (block_size(1) - 1) == 0
            && p & (block_size(1) - 1) == 0
        {
            (1u8, block_size(1))
        } else if rem >= block_size(2)
            && i & (block_size(2) - 1) == 0
            && p & (block_size(2) - 1) == 0
        {
            (2u8, block_size(2))
        } else {
            (3u8, 4096usize)
        };
        if !map_leaf(ctx, i, p, lvl, prot) {
            for undo in (0..off).step_by(4096) {
                let _ = unmap_at(ctx.pgd, iova + undo, ctx.start_level);
            }
            return false;
        }
        off += step;
    }
    if let Some(smmu) = by_index(ctx.smmu as usize) {
        smmu.tlbi_ctx(ctx);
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
        ok &= unmap_at(ctx.pgd, iova + off, ctx.start_level);
    }
    if let Some(smmu) = by_index(ctx.smmu as usize) {
        smmu.tlbi_ctx(ctx);
    }
    ok
}

pub fn translate_iova(ctx: &Context, iova: usize) -> Option<usize> {
    translate(ctx.pgd, iova, ctx.start_level)
}

pub fn map_display_buffer(pa: usize) -> Option<usize> {
    let ctx = match *DISPLAY_CTX.lock() {
        Some(c) => c,
        None => attach(SID_DISPLAY, 1)?,
    };
    let iova = scan_free_iova(&ctx, 4096)?;
    if !map(&ctx, iova, pa, 4096) {
        return None;
    }
    crate::kprintln!(
        "iommu: display SID {:#x} cb {} smmu {} iova {:#x} <- pa {:#x}",
        ctx.sid,
        ctx.cb,
        ctx.smmu,
        iova,
        pa
    );
    Some(iova)
}

pub fn display_context() -> Option<(usize, usize)> {
    let c = (*DISPLAY_CTX.lock())?;
    Some((c.cb, c.pgd))
}

/// Per-stream IOMMU domain. This is the interface drivers use instead of
/// touching SMR/S2CR or page tables directly.
#[derive(Clone, Copy)]
pub struct Domain {
    ctx: Context,
}

impl Domain {
    pub fn attach(sid: u32, asid: u16) -> Option<Self> {
        attach(sid, asid).map(|ctx| Self { ctx })
    }

    pub fn attach_on(index: usize, sid: u32, asid: u16) -> Option<Self> {
        attach_on(index, sid, asid, false).map(|ctx| Self { ctx })
    }

    pub fn stage2(sid: u32, vmid: u16) -> Option<Self> {
        attach_stage2(sid, vmid).map(|ctx| Self { ctx })
    }

    pub fn stage2_on(index: usize, sid: u32, vmid: u16) -> Option<Self> {
        attach_stage2_on(index, sid, vmid).map(|ctx| Self { ctx })
    }

    pub fn map(&self, iova: usize, pa: usize, len: usize) -> bool {
        map(&self.ctx, iova, pa, len)
    }

    pub fn map_with_prot(&self, iova: usize, pa: usize, len: usize, prot: u32) -> bool {
        map_with_prot(&self.ctx, iova, pa, len, prot)
    }

    pub fn unmap(&self, iova: usize, len: usize) -> bool {
        unmap(&self.ctx, iova, len)
    }

    pub fn alloc_iova(&self, len: usize) -> Option<usize> {
        scan_free_iova(&self.ctx, len)
    }

    pub fn iova_to_phys(&self, iova: usize) -> Option<usize> {
        translate_iova(&self.ctx, iova)
    }

    /// Hardware ATS1PR translation (stage-1 only). Falls back to the software
    /// walk when the SMMU does not implement ATS or the operation times out.
    pub fn iova_to_phys_hw(&self, iova: usize) -> Option<usize> {
        let smmu = by_index(self.ctx.smmu as usize)?;
        if self.ctx.stage2 || !smmu.features.ats {
            return self.iova_to_phys(iova);
        }
        smmu.atc_translate(self.ctx.cb, iova)
            .or_else(|| self.iova_to_phys(iova))
    }

    pub fn fault(&self) -> Option<(u32, u32, u32)> {
        let smmu = by_index(self.ctx.smmu as usize)?;
        smmu.fault_status(self.ctx.cb)
    }

    pub fn invalidate_iova(&self, iova: usize) -> bool {
        let Some(smmu) = by_index(self.ctx.smmu as usize) else {
            return false;
        };
        if self.ctx.stage2 {
            smmu.tlbi_ipa(self.ctx.cb, iova);
        } else {
            smmu.tlbi_iova(self.ctx.cb, iova);
        }
        true
    }

    pub fn invalidate_asid(&self) -> bool {
        let Some(smmu) = by_index(self.ctx.smmu as usize) else {
            return false;
        };
        if self.ctx.stage2 {
            smmu.tlbi_vmid(self.ctx.vmid);
        } else {
            smmu.tlbi_asid(self.ctx.cb, self.ctx.asid);
        }
        true
    }

    /// Stall instead of terminating on a context fault.
    pub fn set_stall(&self, stall: bool) -> bool {
        let Some(smmu) = by_index(self.ctx.smmu as usize) else {
            return false;
        };
        smmu.set_stall(self.ctx.cb, stall);
        true
    }

    /// Retry or terminate the transaction currently stalled by a fault.
    pub fn resume(&self, retry: bool) -> bool {
        let Some(smmu) = by_index(self.ctx.smmu as usize) else {
            return false;
        };
        smmu.resume(self.ctx.cb, retry);
        true
    }

    pub fn context(&self) -> Context {
        self.ctx
    }
}

fn irq_at(p: &[u8], idx: usize) -> Option<u32> {
    let off = idx * 12;
    let t = u32::from_be_bytes(p.get(off..off + 4)?.try_into().ok()?);
    let n = u32::from_be_bytes(p.get(off + 4..off + 8)?.try_into().ok()?);
    Some(if t == 1 { 16 + n } else { 32 + n })
}

fn prop_u32_at(p: &[u8], idx: usize) -> Option<u32> {
    let off = idx * 4;
    Some(u32::from_be_bytes(p.get(off..off + 4)?.try_into().ok()?))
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
        } else if node.has_compatible("arm,mmu-500") {
            SmmuKind::ArmSmmu
        } else {
            // SMMUv3 is a different programming model (stream tables and
            // command queues); it must not be driven through the SMMUv2
            // register window. No SM6375 device node uses it.
            if node.has_compatible("arm,smmu-v3") {
                crate::kprintln!("iommu: SMMUv3 node {} ignored", node.name);
            }
            return true;
        };
        let Some((base, size)) = node.reg(0) else {
            return true;
        };
        if base == 0 || size == 0 {
            return true;
        }
        let Some(mmio) = Mmio::map(base as usize, size as usize) else {
            return true;
        };
        let idr0 = mmio.r32(GR0_ID0);
        let idr1 = mmio.r32(GR0_ID1);
        let idr2 = mmio.r32(GR0_ID2);
        let skip_init = node.prop("qcom,skip-init").is_some();
        let features = decode_features(idr0, idr1, idr2);

        let mut irqs = [0u32; MAX_IRQS];
        let mut num_irqs = 0usize;
        if let Some(p) = node.prop("interrupts") {
            let count = (p.len() / 12).min(MAX_IRQS);
            for (i, slot) in irqs.iter_mut().enumerate().take(count) {
                *slot = irq_at(p, i).unwrap_or(0);
            }
            num_irqs = count;
        }
        let num_global =
            (node.prop_u32("#global-interrupts").unwrap_or(0) as usize).min(num_irqs);

        let mut actlrs = [EMPTY_ACTLR; MAX_ACTLR];
        let mut num_actlrs = 0usize;
        if let Some(p) = node.prop("qcom,actlr") {
            let count = (p.len() / 12).min(MAX_ACTLR);
            for (i, rule) in actlrs.iter_mut().enumerate().take(count) {
                rule.id = prop_u32_at(p, i * 3).unwrap_or(0) as u16;
                rule.mask = prop_u32_at(p, i * 3 + 1).unwrap_or(0) as u16;
                rule.actlr = prop_u32_at(p, i * 3 + 2).unwrap_or(0);
            }
            num_actlrs = count;
        }

        let s = Smmu {
            kind,
            index: n,
            mmio,
            idr0,
            idr1,
            idr2,
            node: node.name,
            skip_init,
            irq: irqs[0],
            irqs,
            num_irqs: num_irqs as u8,
            num_global_irqs: num_global as u8,
            actlrs,
            num_actlrs: num_actlrs as u8,
            features,
        };
        if kind == SmmuKind::QsmmuV500 {
            s.clear_cache_lock();
        }
        if !skip_init {
            s.reset();
            s.power_on();
        }
        crate::kprintln!(
            "iommu: {} {} ias {} oas {} smr {} cb {} irqs {} global {}",
            s.node,
            match s.kind {
                SmmuKind::QsmmuV500 => "qsmmu-v500",
                SmmuKind::QsmmuV2 => "smmu-v2",
                SmmuKind::ArmSmmu => "arm-smmu",
            },
            features.ias,
            features.oas,
            features.num_smr,
            features.num_cb,
            s.num_irqs,
            s.num_global_irqs,
        );
        found[n] = Some(s);
        n += 1;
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

pub fn by_index(index: usize) -> Option<Smmu> {
    SMMUS.lock().get(index).copied().flatten()
}

/// Report and clear any pending display-context fault.
pub fn display_fault() -> Option<(u32, u32, u32)> {
    let ctx = (*DISPLAY_CTX.lock())?;
    let smmu = by_index(ctx.smmu as usize)?;
    smmu.fault_status(ctx.cb)
}

fn record_fault(cb: usize, fsr: u32, far: u32, fsynr: u32) {
    LAST_FAULT.store(fsr, Ordering::Relaxed);
    LAST_FAR.store(far, Ordering::Relaxed);
    LAST_FSYNR.store(fsynr, Ordering::Relaxed);
    LAST_CB.store(cb as u32, Ordering::Relaxed);
    FAULT_COUNT.fetch_add(1, Ordering::Relaxed);
}

fn fault_irq() {
    let intid = crate::arch::aarch64::irq::current();
    let Some(list) = SMMUS.try_lock() else {
        return;
    };
    for s in list.iter().flatten() {
        let n = s.num_irqs as usize;
        if n != 0 && s.irqs[..n].contains(&intid) {
            if intid == s.irq {
                if let Some(v) = s.global_fault() {
                    record_fault(usize::MAX, v, 0, 0);
                }
            } else {
                let first_ctx = s.num_global_irqs as usize;
                let cb = s.irqs[first_ctx..n]
                    .iter()
                    .position(|&x| x == intid)
                    .unwrap_or(0);
                if let Some((fsr, far, fsynr)) = s.fault_status(cb) {
                    record_fault(cb, fsr, far, fsynr);
                }
            }
        }
    }
}

/// Register all global and per-context SMMU fault lines with the GIC.
pub fn init_irqs() -> Option<u32> {
    if first().is_none() || IRQ_ARMED.swap(1, Ordering::AcqRel) != 0 {
        return None;
    }
    let mpidr = crate::sched::smp::cpu_mpidr(crate::sched::smp::boot_cpu());
    let list = *SMMUS.lock();
    let mut first_irq = None;
    for s in list.iter().flatten() {
        s.enable_global_fault_irq();
        for i in 0..s.num_irqs as usize {
            let irq = s.irqs[i];
            if irq == 0 || irq >= 1020 {
                continue;
            }
            crate::arch::aarch64::irq::register(irq, fault_irq);
            crate::drivers::gic::enable_spi(irq, crate::config::GIC_DEFAULT_PRIORITY, mpidr);
            if first_irq.is_none() {
                first_irq = Some(irq);
            }
        }
    }
    first_irq
}

pub fn fault_stats() -> (u64, u32) {
    (
        FAULT_COUNT.load(Ordering::Relaxed),
        LAST_FAULT.load(Ordering::Relaxed),
    )
}

/// (count, fsr, far, fsynr, cb) of the most recent fault.
pub fn fault_detail() -> (u64, u32, u32, u32, u32) {
    (
        FAULT_COUNT.load(Ordering::Relaxed),
        LAST_FAULT.load(Ordering::Relaxed),
        LAST_FAR.load(Ordering::Relaxed),
        LAST_FSYNR.load(Ordering::Relaxed),
        LAST_CB.load(Ordering::Relaxed),
    )
}

pub fn power_off(index: usize) {
    if let Some(s) = by_index(index) {
        s.power_off();
    }
}

pub fn power_on(index: usize) {
    if let Some(s) = by_index(index) {
        s.power_on();
    }
}
