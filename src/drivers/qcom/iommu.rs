//! Qualcomm IOMMU/SMMU: probe ARM SMMU and qcom,qsmmu-v500.
//!
//! The display SMMU (`apps-smmu@0c600000`) is left initialized by the
//! bootloader; `qcom,skip-init` tells us not to reset it. This module finds the
//! context bank for a stream ID and can install a 4 KiB stage-1 LPAE mapping
//! into the existing page tables (3-level, 4 KiB granule, 39-bit IOVA).
use crate::arch::aarch64::cache;
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::mm::pmm;
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_volatile};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SmmuKind {
    ArmSmmu,
    QsmmuV500,
    QsmmuV2,
}

#[derive(Clone, Copy)]
pub struct Smmu {
    pub kind: SmmuKind,
    pub mmio: Mmio,
    pub idr0: u64,
    pub idr1: u64,
    pub node: &'static str,
}

const MAX: usize = 8;
static SMMUS: SpinLock<[Option<Smmu>; MAX]> = SpinLock::new([None; MAX]);
static MAP_LOCK: SpinLock<()> = SpinLock::new(());

const SID_DISPLAY: u32 = 0x820;
const IOVA_BASE: usize = 0x3000_0000;
const IOVA_LIMIT: usize = 0x4000_0000;
const LPAE_TABLE: u64 = 0x3;
const LPAE_PAGE: u64 = 0x3;
/// AF | SH inner | NS | AttrIndx=1 (Normal WB) | page.
const LPAE_ATTR: u64 = (1 << 10) | (3 << 8) | (1 << 5) | (1 << 2) | LPAE_PAGE;
const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;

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
                // ARM SMMU: IDR0 @ 0x20, IDR1 @ 0x24.
                let idr0 = mmio.r32(0x20) as u64;
                let idr1 = mmio.r32(0x24) as u64;
                found[n] = Some(Smmu { kind, mmio, idr0, idr1, node: node.name });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("iommu: {} SMMU blocks", n);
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

impl Smmu {
    fn cb_regs(&self, cb: usize) -> usize {
        let id1 = self.mmio.r32(0x24);
        let pgshift = if id1 & (1 << 31) != 0 { 16 } else { 12 };
        let numpage = 1usize << (((id1 >> 28) & 0x7) + 1);
        self.mmio.base() + ((numpage + cb) << pgshift)
    }

    /// Find the context bank configured for a stream ID by the bootloader.
    fn context_for_sid(&self, sid: u32) -> Option<usize> {
        let id0 = self.mmio.r32(0x20);
        let nsmr = (id0 & 0xff) as usize;
        for i in 0..nsmr {
            let smr = self.mmio.r32(0x800 + i * 4);
            if smr & (1 << 31) == 0 {
                continue;
            }
            let id = smr & 0xffff;
            let mask = (smr >> 16) & 0x7fff;
            if (sid & !mask) != (id & !mask) {
                continue;
            }
            let s2cr = self.mmio.r32(0xc00 + i * 4);
            if (s2cr >> 16) & 0x3 == 0 {
                // S2CR_TYPE_TRANS
                return Some((s2cr & 0xff) as usize);
            }
        }
        None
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

/// Install a 4 KiB stage-1 mapping into the existing 3-level LPAE tables.
fn map_existing_lpae(cb: usize, iova: usize, pa: usize) -> bool {
    // TTBR0 is a 64-bit register in the context bank page.
    let ttbr = unsafe { read_volatile((cb + 0x20) as *const u64) };
    let l1 = (ttbr & ADDR_MASK) as *mut u64;
    if l1.is_null() {
        return false;
    }
    let (i1, i2, i3) = ((iova >> 30) & 0x1ff, (iova >> 21) & 0x1ff, (iova >> 12) & 0x1ff);
    let e1 = unsafe { read_volatile(l1.add(i1)) };
    let l2 = if e1 & 3 == LPAE_TABLE {
        (e1 & ADDR_MASK) as *mut u64
    } else if e1 == 0 {
        let Some(t) = alloc_table() else { return false };
        unsafe { write_volatile(l1.add(i1), t as u64 | LPAE_TABLE) };
        clean_table(l1 as usize);
        t as *mut u64
    } else {
        return false; // 1 GiB block or bad descriptor
    };
    let e2 = unsafe { read_volatile(l2.add(i2)) };
    let l3 = if e2 & 3 == LPAE_TABLE {
        (e2 & ADDR_MASK) as *mut u64
    } else if e2 & 3 == 1 {
        // Split a 2 MiB block into 512 pages.
        let Some(t) = alloc_table() else { return false };
        let base = e2 & ADDR_MASK;
        for k in 0..512 {
            unsafe { write_volatile((t as *mut u64).add(k), base + (k as u64) * 4096 | LPAE_ATTR) };
        }
        unsafe { write_volatile(l2.add(i2), t as u64 | LPAE_TABLE) };
        clean_table(t);
        clean_table(l2 as usize);
        t as *mut u64
    } else if e2 == 0 {
        let Some(t) = alloc_table() else { return false };
        unsafe { write_volatile(l2.add(i2), t as u64 | LPAE_TABLE) };
        clean_table(l2 as usize);
        t as *mut u64
    } else {
        return false;
    };
    let e3 = unsafe { read_volatile(l3.add(i3)) };
    if e3 != 0 {
        return false; // occupied IOVA
    }
    unsafe { write_volatile(l3.add(i3), (pa as u64 & ADDR_MASK) | LPAE_ATTR) };
    clean_table(l3 as usize);
    true
}

fn tlb_invalidate(cb: usize, iova: usize) {
    unsafe {
        write_volatile((cb + 0x600) as *mut u32, iova as u32); // CB_S1_TLBIVA
        write_volatile((cb + 0x7f0) as *mut u32, 0); // CB_TLBSYNC
        for _ in 0..100_000 {
            let st = read_volatile((cb + 0x7f4) as *const u32);
            if st & 1 == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Map one 4 KiB PMM page for the display stream (SID 0x820) and return its
/// IOVA. Returns `None` if the bootloader context is not 3-level LPAE 39-bit
/// or if no free IOVA slot is found.
pub fn map_display_buffer(pa: usize) -> Option<usize> {
    if pa & 0xfff != 0 {
        return None;
    }
    let smmu = SMMUS.lock().iter().flatten().copied().next()?;
    let _g = MAP_LOCK.lock();
    let Some(cbndx) = smmu.context_for_sid(SID_DISPLAY) else {
        crate::kprintln!("iommu: no context bank for display SID {:#x}", SID_DISPLAY);
        return None;
    };
    let cb = smmu.cb_regs(cbndx);
    let tcr = unsafe { read_volatile((cb + 0x30) as *const u32) };
    let t0sz = tcr & 0x3f;
    let tg0 = (tcr >> 14) & 0x3;
    if t0sz != 25 || tg0 != 0 {
        crate::kprintln!("iommu: display CB {} unsupported TCR {:#x}", cbndx, tcr);
        return None;
    }
    let mut iova = IOVA_BASE;
    while iova < IOVA_LIMIT {
        if map_existing_lpae(cb, iova, pa) {
            tlb_invalidate(cb, iova);
            crate::kprintln!(
                "iommu: display SID {:#x} cb {} iova {:#x} <- pa {:#x}",
                SID_DISPLAY,
                cbndx,
                iova,
                pa
            );
            return Some(iova);
        }
        iova += 4096;
    }
    None
}

pub fn display_context() -> Option<(usize, usize)> {
    let smmu = SMMUS.lock().iter().flatten().copied().next()?;
    let cb = smmu.context_for_sid(SID_DISPLAY)?;
    let base = smmu.cb_regs(cb);
    Some((cb, base))
}
