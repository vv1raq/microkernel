//! Cache maintenance (by virtual address; the kernel runs with VA == PA).
#![allow(dead_code)]
use core::arch::asm;

fn dline() -> usize {
    let ctr: u64;
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    4usize << ((ctr >> 16) & 0xf)
}

fn iline() -> usize {
    let ctr: u64;
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    4usize << (ctr & 0xf)
}

pub fn clean_inval_dcache_range(start: usize, end: usize) {
    let l = dline().max(4);
    let mut a = start & !(l - 1);
    while a < end {
        unsafe { asm!("dc civac, {}", in(reg) a, options(nostack)) };
        a += l;
    }
    unsafe { asm!("dsb sy", options(nostack)) };
}

pub fn clean_dcache_to_pou(start: usize, end: usize) {
    let l = dline().max(4);
    let mut a = start & !(l - 1);
    while a < end {
        unsafe { asm!("dc cvau, {}", in(reg) a, options(nostack)) };
        a += l;
    }
    unsafe { asm!("dsb ish", options(nostack)) };
}

/// Clean a cache line to the point of coherence.  Page-table descriptors and
/// other data consumed by a hardware table walker must use DC CVAC, not only
/// DC CVAU (which stops at the point of unification).
pub fn clean_dcache_to_poc(start: usize, end: usize) {
    let l = dline().max(4);
    let mut a = start & !(l - 1);
    while a < end {
        unsafe { asm!("dc cvac, {}", in(reg) a, options(nostack)) };
        a += l;
    }
    unsafe { asm!("dsb ish", options(nostack)) };
}

/// Invalidate the I-cache for [start, end) using CTR_EL0.IminLine. Takes virtual
/// addresses interpreted in the currently active TTBR0 — callers must have
/// activated the owning address space first (see `AddressSpace::sync_exec`).
pub fn invalidate_icache_range(start: usize, end: usize) {
    let l = iline().max(4);
    let mut a = start & !(l - 1);
    while a < end {
        unsafe { asm!("ic ivau, {}", in(reg) a, options(nostack)) };
        a += l;
    }
    unsafe { asm!("dsb ish", options(nostack)) };
}

pub fn invalidate_icache_all() {
    unsafe { asm!("ic ialluis", "dsb ish", "isb", options(nostack)) };
}
