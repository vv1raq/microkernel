//! Cache maintenance (by virtual address; the kernel runs with VA == PA).
#![allow(dead_code)]
use core::arch::asm;

fn dline() -> usize {
    let ctr: u64;
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    4usize << ((ctr >> 16) & 0xf)
}

pub fn clean_inval_dcache_range(start: usize, end: usize) {
    // Conservative step: `dc civac` operates on the containing cache line, so
    // a 4-byte stride covers every possible line size. This avoids stale
    // framebuffer lines on SoCs where CTR_EL0.DminLine looks wrong.
    let l = 4usize;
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

pub fn invalidate_icache_all() {
    unsafe { asm!("ic ialluis", "dsb ish", "isb", options(nostack)) };
}
