//! IRQ masking on the current CPU.
#![allow(dead_code)]
use core::arch::asm;

/// Mask IRQs and return the previous DAIF value.
#[inline]
pub fn irq_save() -> u64 {
    let d: u64;
    unsafe { asm!("mrs {}, daif", "msr daifset, #2", out(reg) d, options(nostack)) };
    d
}

#[inline]
pub fn irq_restore(d: u64) {
    unsafe { asm!("msr daif, {}", in(reg) d, options(nostack)) };
}

#[inline]
pub fn irq_enable() {
    unsafe { asm!("msr daifclr, #2", options(nostack)) };
}

#[inline]
pub fn irq_disable() {
    unsafe { asm!("msr daifset, #2", options(nostack)) };
}
