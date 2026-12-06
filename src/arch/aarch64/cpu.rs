//! Мелкие обёртки над системными регистрами.
#![allow(dead_code)]
use core::arch::asm;

pub fn current_el() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, CurrentEL", out(reg) v, options(nomem, nostack, preserves_flags)) };
    (v >> 2) & 3
}

pub fn mpidr() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, mpidr_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// Номер ядра (Aff0).
pub fn cpu_id() -> usize {
    (mpidr() & 0xff) as usize
}

#[inline(always)]
pub fn read_fp() -> u64 {
    let v: u64;
    unsafe { asm!("mov {}, x29", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn halt() -> ! {
    loop {
        unsafe { asm!("msr daifset, #0xf", "wfe", options(nomem, nostack)) };
    }
}
