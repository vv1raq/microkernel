//! Cache maintenance (by virtual address; the kernel runs with VA == PA).
#![allow(dead_code)]
use core::arch::asm;

fn dline() -> usize {
    let ctr: u64;
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    4usize << ((ctr >> 16) & 0xf)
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
    let l = dline();
    let mut a = start & !(l - 1);
    while a < end {
        unsafe { asm!("dc cvau, {}", in(reg) a, options(nostack)) };
        a += l;
    }
    unsafe { asm!("dsb ish", options(nostack)) };
}

/// Invalidate the I-cache for [start, end) by line (matching the D-cache line
/// granularity of `clean_dcache_to_pou`). Takes virtual addresses: valid while
/// the owning process's TTBR0_EL1 is the active translation base — which is
/// always the case when this is called from the exec-sync path.
pub fn invalidate_icache_range(start: usize, end: usize) {
    let l = dline().max(4);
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
