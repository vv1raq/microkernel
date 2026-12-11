//! MMU: 4 KiB granule, 48-bit VA, kernel identity mapping (VA == PA), W^X.
//! RAM — Normal WB, devices — Device-nGnRnE. Free RAM regions
//! are mapped as 2 MiB blocks, the kernel image as 4 KiB pages with
//! per-section permissions (text RX, rodata R, data/bss/stack RW+XN).
//!
//! Locking: low-level functions (map_page, unmap_page, ...) are called
//! with `PT_LOCK` held; `map_device` acquires it itself.
#![allow(dead_code)]
use super::pmm;
use super::range::{align_down, align_up, Range};
use crate::arch::aarch64::cache;
use crate::config::{self, PAGE_SIZE};
use crate::emergency_println;
use crate::sync::SpinLock;
use core::arch::asm;
use core::ptr::{addr_of, read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

pub const ADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000;

pub const PTE_TABLE: u64 = 0b11;
pub const PTE_PAGE: u64 = 0b11;
pub const PTE_BLOCK: u64 = 0b01;

pub const ATTR_IDX_DEVICE: u64 = 0 << 2;
pub const ATTR_IDX_NORMAL: u64 = 1 << 2;
/// Normal Non-Cacheable (MAIR attr index 2 = `0x44`). Every store reaches the
/// point of coherency in program order, which is what a non-coherent DMA master
/// such as MDSS needs from a framebuffer.
pub const ATTR_IDX_NORMAL_NC: u64 = 2 << 2;
pub const AP_RW_EL1: u64 = 0 << 6;
pub const AP_RW_ALL: u64 = 1 << 6;
pub const AP_RO_EL1: u64 = 2 << 6;
pub const AP_RO_ALL: u64 = 3 << 6;
pub const SH_OUTER: u64 = 2 << 8;
pub const SH_INNER: u64 = 3 << 8;
pub const AF: u64 = 1 << 10;
pub const NG: u64 = 1 << 11;
pub const PXN: u64 = 1 << 53;
pub const UXN: u64 = 1 << 54;
/// Software bit: the page is owned by the address space (free on unmap/destroy).
pub const SW_OWNED: u64 = 1 << 55;

pub const ATTR_KERNEL_RW: u64 = ATTR_IDX_NORMAL | AP_RW_EL1 | SH_INNER | AF | PXN | UXN;
pub const ATTR_KERNEL_RX: u64 = ATTR_IDX_NORMAL | AP_RO_EL1 | SH_INNER | AF | UXN;
pub const ATTR_KERNEL_RO: u64 = ATTR_IDX_NORMAL | AP_RO_EL1 | SH_INNER | AF | PXN | UXN;
pub const ATTR_DEVICE: u64 = ATTR_IDX_DEVICE | AP_RW_EL1 | SH_OUTER | AF | PXN | UXN;
pub const ATTR_KERNEL_NC: u64 = ATTR_IDX_NORMAL_NC | AP_RW_EL1 | SH_OUTER | AF | PXN | UXN;


#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MapError {
    NoMemory,
    Exists,
    Conflict,
    NotMapped,
    OutOfRange,
    Misaligned,
}

pub static PT_LOCK: SpinLock<()> = SpinLock::new(());
static KERNEL_L0: AtomicUsize = AtomicUsize::new(0);
static KERNEL_L1: AtomicUsize = AtomicUsize::new(0);

extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
}

fn sym(p: *const u8) -> usize {
    p as usize
}

pub fn kernel_image() -> Range {
    Range { start: sym(addr_of!(__kernel_start)), end: sym(addr_of!(__kernel_end)) }
}

pub fn kernel_l0() -> usize {
    KERNEL_L0.load(Ordering::Acquire)
}
pub fn kernel_l1() -> usize {
    KERNEL_L1.load(Ordering::Acquire)
}

/// Kernel TTBR0 (ASID 0) — used when a thread is not bound to a process.
pub fn kernel_ttbr0() -> u64 {
    kernel_l0() as u64
}

/// Switch TTBR0 and execute isb. Kernel code/stack are identity-mapped
/// in any address space, so TTBR0 can be changed on the fly.
pub fn activate_ttbr0(value: u64) {
    unsafe { asm!("msr ttbr0_el1, {}", "isb", in(reg) value, options(nostack)) };
}

fn kernel_attrs_for(pa: usize) -> u64 {
    let (ts, te) = (sym(addr_of!(__text_start)), sym(addr_of!(__text_end)));
    let (rs, re) = (sym(addr_of!(__rodata_start)), sym(addr_of!(__rodata_end)));
    if pa >= ts && pa < te {
        ATTR_KERNEL_RX
    } else if pa >= rs && pa < re {
        ATTR_KERNEL_RO
    } else {
        ATTR_KERNEL_RW
    }
}

#[inline]
pub fn idx(va: usize, level: usize) -> usize {
    (va >> (39 - 9 * level)) & 0x1ff
}

fn rd(t: *const u64, i: usize) -> u64 {
    unsafe { read_volatile(t.add(i)) }
}
fn wr(t: *mut u64, i: usize, v: u64) {
    unsafe { write_volatile(t.add(i), v) }
}

/// Write one page-table descriptor and publish it through the D-cache to the
/// point of coherence before continuing the page-table walk/TLB sequence.
fn wr_pte(t: *mut u64, i: usize, v: u64) {
    wr(t, i, v);
    let a = unsafe { t.add(i) } as usize;
    cache::clean_dcache_to_poc(a, a + core::mem::size_of::<u64>());
}

fn next_table(t: *mut u64, i: usize, create: bool) -> Result<*mut u64, MapError> {
    let e = rd(t, i);
    if e & 3 == 3 {
        return Ok((e & ADDR_MASK) as *mut u64);
    }
    if e != 0 {
        return Err(MapError::Conflict);
    }
    if !create {
        return Err(MapError::NotMapped);
    }
    let pa = pmm::alloc_page().ok_or(MapError::NoMemory)?;
    wr_pte(t, i, pa as u64 | PTE_TABLE);
    Ok(pa as *mut u64)
}

fn walk_to_l3(l0: usize, va: usize, create: bool) -> Result<*mut u64, MapError> {
    let t1 = next_table(l0 as *mut u64, idx(va, 0), create)?;
    let t2 = next_table(t1, idx(va, 1), create)?;
    next_table(t2, idx(va, 2), create)
}

fn dsb_ishst() {
    unsafe { asm!("dsb ishst", options(nostack)) };
}

/// Map a 4 KiB page. Call with PT_LOCK held.
pub fn map_page(l0: usize, va: usize, pa: usize, attr: u64) -> Result<(), MapError> {
    if (va | pa) & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let t3 = walk_to_l3(l0, va, true)?;
    let i = idx(va, 3);
    if rd(t3, i) != 0 {
        return Err(MapError::Exists);
    }
    wr_pte(t3, i, (pa as u64 & ADDR_MASK) | attr | PTE_PAGE);
    dsb_ishst();
    Ok(())
}

/// Map a 2 MiB block.
pub fn map_block_2m(l0: usize, va: usize, pa: usize, attr: u64) -> Result<(), MapError> {
    if (va | pa) & (config::BLOCK_2M - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let t1 = next_table(l0 as *mut u64, idx(va, 0), true)?;
    let t2 = next_table(t1, idx(va, 1), true)?;
    let i = idx(va, 2);
    if rd(t2, i) != 0 {
        return Err(MapError::Exists);
    }
    wr_pte(t2, i, (pa as u64 & ADDR_MASK) | attr | PTE_BLOCK);
    dsb_ishst();
    Ok(())
}

/// Change the attributes of an already mapped page, preserving the physical address.
/// Returns the previous descriptor or `None` if the page is not mapped.
/// The caller flushes the TLB.
pub fn set_attr(l0: usize, va: usize, attr: u64) -> Option<u64> {
    let t3 = walk_to_l3(l0, va, false).ok()?;
    let i = idx(va, 3);
    let e = rd(t3, i);
    if e & 3 != 3 {
        return None;
    }
    wr_pte(t3, i, (e & ADDR_MASK) | attr | PTE_PAGE);
    dsb_ishst();
    Some(e)
}

/// Unmap a page; returns the previous descriptor.
/// The caller flushes the TLB.
pub fn unmap_page(l0: usize, va: usize) -> Option<u64> {
    let t3 = walk_to_l3(l0, va, false).ok()?;
    let i = idx(va, 3);
    let e = rd(t3, i);
    if e & 3 != 3 {
        return None;
    }
    wr_pte(t3, i, 0);
    dsb_ishst();
    Some(e)
}

/// Clean the D-cache for every page-table page reachable from the kernel L0.
/// Used before a secondary core enables the MMU/caches. Cleaning PMM ranges
/// is not possible: they may contain no-map/secure carveouts, and a non-secure
/// `dc civac` on those addresses can hang the bus.
pub fn clean_kernel_tables() {
    let l0 = kernel_l0();
    if l0 != 0 {
        clean_table_tree(l0, 0);
    }
}

fn clean_table_tree(table: usize, level: usize) {
    for i in 0..512 {
        let e = rd(table as *const u64, i);
        if e & 3 == PTE_TABLE {
            let child = (e & ADDR_MASK) as usize;
            if level < 2 {
                clean_table_tree(child, level + 1);
            }
            cache::clean_inval_dcache_range(child, child + PAGE_SIZE);
        }
    }
    cache::clean_inval_dcache_range(table, table + PAGE_SIZE);
}

/// Whether the kernel identity map already covers this physical address.
/// The kernel maps all usable RAM as Normal WB during `mm::init`.
pub fn is_kernel_mapped(va: usize) -> bool {
    let l0 = kernel_l0();
    let _g = PT_LOCK.lock();
    translate(l0, va).is_some()
}

/// VA -> (PA, descriptor); handles L1/L2 blocks and L3 pages.
/// Walk the tables and translate `va`.
///
/// Locking: this only reads descriptors. Callers must either hold `PT_LOCK`
/// (e.g. `is_kernel_mapped`) or operate on an address space whose tables are
/// stable for the duration (the caller owns its `AddressSpace`).
pub fn translate(l0: usize, va: usize) -> Option<(usize, u64)> {
    let mut t = l0 as *const u64;
    for level in 0..4 {
        let e = rd(t, idx(va, level));
        if e & 1 == 0 {
            return None;
        }
        if level == 3 {
            return if e & 3 == 3 { Some((((e & ADDR_MASK) as usize) | (va & 0xfff), e)) } else { None };
        }
        if e & 3 == 1 {
            if level == 0 {
                return None;
            }
            let mask = (1usize << (39 - 9 * level)) - 1;
            return Some((((e & ADDR_MASK) as usize & !mask) | (va & mask), e));
        }
        t = (e & ADDR_MASK) as *const u64;
    }
    None
}

// ---------- TLB ----------
pub fn tlb_flush_all() {
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
}
pub fn tlb_flush_va_global(va: usize) {
    let v = (va as u64) >> 12;
    unsafe { asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) v, options(nostack)) };
}
pub fn tlb_flush_va(va: usize, asid: u16) {
    let v = ((asid as u64) << 48) | ((va as u64) >> 12);
    unsafe { asm!("dsb ishst", "tlbi vae1is, {}", "dsb ish", "isb", in(reg) v, options(nostack)) };
}
pub fn tlb_flush_asid(asid: u16) {
    let v = (asid as u64) << 48;
    unsafe { asm!("dsb ishst", "tlbi aside1is, {}", "dsb ish", "isb", in(reg) v, options(nostack)) };
}

// ---------- Initialization ----------

/// Build the kernel tables. `ram` — RAM to map (without no-map regions),
/// `devices` — MMIO needed immediately (for example the console).
pub fn init(ram: &[Range], devices: &[Range]) -> Result<(), MapError> {
    // 6–8 GiB of RAM on SM6375 must still fit within the identity window.
    for r in ram.iter().chain(devices.iter()) {
        if r.end > config::USER_VA_BASE || r.end <= r.start {
            return Err(MapError::OutOfRange);
        }
    }
    let _g = PT_LOCK.lock();
    // Error paths below may leave a partially built table tree allocated in
    // the PMM; boot treats a failed init as fatal (panic/exit), so no clean-up
    // is required before shutdown.
    let l0 = pmm::alloc_page().ok_or(MapError::NoMemory)?;
    let l1 = pmm::alloc_page().ok_or(MapError::NoMemory)?;
    wr_pte(l0 as *mut u64, 0, l1 as u64 | PTE_TABLE);
    // L2 tables for the shared slots are created in advance: all address spaces
    // copy these L1 entries, so later edits go only into the shared L2/L3.
    for i in 0..config::KERNEL_L1_SLOTS {
        let l2 = pmm::alloc_page().ok_or(MapError::NoMemory)?;
        wr_pte(l1 as *mut u64, i, l2 as u64 | PTE_TABLE);
    }
    KERNEL_L0.store(l0, Ordering::Release);
    KERNEL_L1.store(l1, Ordering::Release);

    let img = kernel_image();
    let ks = align_down(img.start, config::BLOCK_2M);
    let ke = align_up(img.end, config::BLOCK_2M);

    for r in ram {
        let (start, end) = (align_up(r.start, PAGE_SIZE), align_down(r.end, PAGE_SIZE));
        if end > config::USER_VA_BASE {
            return Err(MapError::OutOfRange);
        }
        let mut pa = start;
        while pa < end {
            if pa >= ks && pa < ke {
                map_page(l0, pa, pa, kernel_attrs_for(pa))?;
                pa += PAGE_SIZE;
            } else if pa % config::BLOCK_2M == 0 && pa + config::BLOCK_2M <= end {
                map_block_2m(l0, pa, pa, ATTR_KERNEL_RW)?;
                pa += config::BLOCK_2M;
            } else {
                map_page(l0, pa, pa, ATTR_KERNEL_RW)?;
                pa += PAGE_SIZE;
            }
        }
    }
    for d in devices {
        map_device_locked(l0, d.start, d.end - d.start)?;
    }
    Ok(())
}

fn map_device_locked(l0: usize, pa: usize, size: usize) -> Result<(), MapError> {
    let start = align_down(pa, PAGE_SIZE);
    let end = align_up(pa + size, PAGE_SIZE);
    if end > config::USER_VA_BASE {
        return Err(MapError::OutOfRange);
    }
    let mut a = start;
    while a < end {
        match map_page(l0, a, a, ATTR_DEVICE) {
            Ok(()) | Err(MapError::Exists) => {}
            Err(e) => return Err(e),
        }
        a += PAGE_SIZE;
    }
    Ok(())
}

/// Identity-map MMIO as Device-nGnRnE (call before driver probing).
pub fn map_device(pa: usize, size: usize) -> Result<(), MapError> {
    let _g = PT_LOCK.lock();
    map_device_locked(kernel_l0(), pa, size)
}

/// Remap `[pa, pa + size)` as Normal Non-Cacheable 4 KiB pages.
///
/// RAM is mapped Normal WB during `mm::init`, which is correct for the CPU but
/// wrong for a framebuffer that a non-coherent DMA master (MDSS) scans: dirty
/// WB lines only reach DRAM if every clean is complete. `Device-nGnRnE` is not
/// a substitute either, because unaligned/vector stores are not allowed there
/// and fault (the panel then shows garbage). Normal NC keeps unaligned access
/// legal and publishes every store to DRAM without cache maintenance.
///
/// A 2 MiB block is split into 512 pages, preserving its original attributes;
/// missing tables are created and missing pages are identity-mapped.
pub fn remap_normal_nc(pa: usize, size: usize) -> Result<(), MapError> {
    let end_pa = pa.checked_add(size).ok_or(MapError::OutOfRange)?;
    let start = align_down(pa, PAGE_SIZE);
    let end = align_up(end_pa, PAGE_SIZE);
    if end > config::USER_VA_BASE || end <= start {
        return Err(MapError::OutOfRange);
    }
    // The cache clean at the end uses these addresses as VAs; the kernel is
    // identity-mapped for RAM, so this is only valid for physical RAM. A runtime
    // check (not only `debug_assert!`) keeps an MMIO caller from silently
    // emitting maintenance ops on device addresses.
    if !pmm::in_ram(start) {
        return Err(MapError::OutOfRange);
    }
    let _g = PT_LOCK.lock();
    let l0 = kernel_l0();
    let mut a = start;
    while a < end {
        let t1 = next_table(l0 as *mut u64, idx(a, 0), true)?;
        let t2 = next_table(t1, idx(a, 1), true)?;
        let i2 = idx(a, 2);
        let mut e2 = rd(t2, i2);
        if e2 & 1 == 0 {
            // Nothing mapped here (for example a `no-map` carveout): install an
            // empty L3 table and let the loop below create the NC pages.
            let table = pmm::alloc_page().ok_or(MapError::NoMemory)? as *mut u64;
            wr_pte(t2, i2, table as u64 | PTE_TABLE);
            dsb_ishst();
            e2 = table as u64 | PTE_TABLE;
        }
        if e2 & 3 == 1 {
            // 2 MiB block: split it into 512 pages with the same attributes so
            // the rest of the block keeps its original mapping.
            let table = pmm::alloc_page().ok_or(MapError::NoMemory)? as *mut u64;
            let block = (e2 & ADDR_MASK) as usize;
            let keep = e2 & !ADDR_MASK & !0x3;
            for k in 0..512 {
                wr_pte(
                    table,
                    k,
                    ((block + k * PAGE_SIZE) as u64 & ADDR_MASK) | keep | PTE_PAGE,
                );
            }
            wr_pte(t2, i2, table as u64 | PTE_TABLE);
            dsb_ishst();
        } else if e2 & 3 != 3 {
            return Err(MapError::NotMapped);
        }
        let l3 = (rd(t2, i2) & ADDR_MASK) as *mut u64;
        let i3 = idx(a, 3);
        let page = rd(l3, i3);
        let pa_page = if page & 3 == 3 {
            page & ADDR_MASK
        } else {
            // Not mapped yet: identity-map the page so the buffer is usable.
            a as u64 & ADDR_MASK
        };
        wr_pte(l3, i3, pa_page | ATTR_KERNEL_NC | PTE_PAGE);
        a += PAGE_SIZE;
    }
    dsb_ishst();
    tlb_flush_all();
    // Drop any dirty Normal-WB lines for these physical pages before MDSS reads
    // them as a non-coherent master.
    cache::clean_inval_dcache_range(start, end);
    Ok(())
}

/// Enable the MMU on the current CPU (also used by secondary cores).
pub fn enable_on_this_cpu(flush: bool) {
    let l0 = kernel_l0();
    if flush {
        // The kernel image is safe to clean (we execute from it), but the PMM
        // bump span can cross no-map/secure carveouts (veux hyp/xbl/cdsp).
        // A non-secure `dc civac` on those addresses can hang the bus.
        // Page tables were written with caches off, so they need no cleaning.
        crate::diag_stage_abs(19, 0x00ff_0000); // before image cache clean
        let img = kernel_image();
        cache::clean_inval_dcache_range(img.start, img.end);
    }
    crate::diag_stage_abs(16, 0x00ff_00ff); // cache clean done

    let parange: u64;
    unsafe { asm!("mrs {}, id_aa64mmfr0_el1", out(reg) parange, options(nomem, nostack)) };
    let ips = (parange & 0xf).min(5);
    let mair: u64 = (0xff << 8) | (0x44 << 16); // 0 Device-nGnRnE, 1 Normal WB, 2 Normal NC
    // T0SZ=16, IRGN0/ORGN0=WB WA, SH0=inner, TG0=4K, EPD1=1, TG1=4K, IPS
    let tcr: u64 = 16 | (1 << 8) | (1 << 10) | (3 << 12) | (1 << 23) | (2 << 30) | (ips << 32);
    // M | SA | SA0 | C | I | WXN
    let mut sctlr_set: u64 = (1 << 0) | (1 << 3) | (1 << 4) | (1 << 2) | (1 << 12) | (1 << 19);
    if config::HARDEN_PAN {
        // ID_AA64MMFR1_EL1.PAN[23:20] != 0 => FEAT_PAN. SPAN=1 makes
        // the hardware set PSTATE.PAN on entry to EL1 from EL0.
        let mmfr1: u64;
        unsafe { asm!("mrs {}, id_aa64mmfr1_el1", out(reg) mmfr1, options(nomem, nostack)) };
        if (mmfr1 >> 20) & 0xf != 0 {
            sctlr_set |= 1 << 23; // SCTLR_EL1.SPAN
        }
    }
    unsafe {
        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1, {tcr}",
            "msr ttbr0_el1, {ttbr}",
            "isb",
            "tlbi vmalle1",
            "dsb nsh",
            "isb",
            "ic iallu",
            "dsb nsh",
            "isb",
            mair = in(reg) mair,
            tcr = in(reg) tcr,
            ttbr = in(reg) l0 as u64,
            options(nostack),
        );
    }
    crate::diag_stage_abs(17, 0x00ff_8000); // TCR/TTBR/TLB/I-cache configured
    unsafe {
        asm!(
            "mrs {t}, sctlr_el1",
            "orr {t}, {t}, {set}",
            "msr sctlr_el1, {t}",
            "isb",
            set = in(reg) sctlr_set,
            t = out(reg) _,
            options(nostack),
        );
    }
    crate::diag_stage_abs(18, 0x0000_ff80); // MMU on
}

/// Make a physical page inaccessible in the kernel identity mapping —
/// a guard page under a thread stack. Splits a 2 MiB block into a table of
/// 4 KiB pages if necessary. The page itself remains allocated by the PMM
/// (otherwise it could be handed to a process and mapped again at this VA).
pub fn guard_kernel_page(pa: usize) -> Result<(), MapError> {
    if pa & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let _g = PT_LOCK.lock();
    let l0 = kernel_l0();
    let l1 = next_table(l0 as *mut u64, idx(pa, 0), false)?;
    let l2 = next_table(l1, idx(pa, 1), false)?;
    let i2 = idx(pa, 2);
    let e2 = rd(l2, i2);
    let l3 = if e2 & 3 == 3 {
        (e2 & ADDR_MASK) as *mut u64
    } else if e2 & 3 == 1 {
        // Split the 2 MiB block into 512 pages.
        let table = pmm::alloc_page().ok_or(MapError::NoMemory)? as *mut u64;
        let base = (e2 & ADDR_MASK) as usize;
        for k in 0..512 {
            wr_pte(table, k, ((base + k * PAGE_SIZE) as u64 & ADDR_MASK) | ATTR_KERNEL_RW | PTE_PAGE);
        }
        wr_pte(l2, i2, table as u64 | PTE_TABLE);
        dsb_ishst();
        table
    } else {
        return Err(MapError::NotMapped);
    };
    let i3 = idx(pa, 3);
    wr_pte(l3, i3, 0);
    dsb_ishst();
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
    Ok(())
}

/// Restore the identity mapping of a guard page before returning it to the PMM.
pub fn unguard_kernel_page(pa: usize) -> Result<(), MapError> {
    if pa & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let _g = PT_LOCK.lock();
    let l0 = kernel_l0();
    let l1 = next_table(l0 as *mut u64, idx(pa, 0), false)?;
    let l2 = next_table(l1, idx(pa, 1), false)?;
    let l3 = next_table(l2, idx(pa, 2), false)?;
    wr_pte(l3, idx(pa, 3), (pa as u64 & ADDR_MASK) | ATTR_KERNEL_RW | PTE_PAGE);
    dsb_ishst();
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
    Ok(())
}

pub fn is_enabled() -> bool {
    let s: u64;
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) s, options(nomem, nostack)) };
    s & 1 != 0
}

/// Whether SPAN is enabled (PSTATE.PAN is set on entry to EL1).
pub fn pan_enabled() -> bool {
    let s: u64;
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) s, options(nomem, nostack)) };
    s & (1 << 23) != 0
}

/// Dump the page-table walk for a VA (used by the exception handler).
pub fn dump_va(va: usize) {
    if !is_enabled() {
        emergency_println!("page tables: MMU off");
        return;
    }
    let ttbr: u64;
    unsafe { asm!("mrs {}, ttbr0_el1", out(reg) ttbr, options(nomem, nostack)) };
    emergency_println!("page walk for VA {:#x} (TTBR0 {:#x}, ASID {})", va, ttbr & ADDR_MASK, ttbr >> 48);
    let mut t = (ttbr & ADDR_MASK) as *const u64;
    for level in 0..4 {
        let e = rd(t, idx(va, level));
        emergency_println!("  L{}[{:>3}] = {:#018x}", level, idx(va, level), e);
        if e & 1 == 0 || (level == 3) || e & 3 == 1 {
            break;
        }
        t = (e & ADDR_MASK) as *const u64;
    }
}
