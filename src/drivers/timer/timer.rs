//! ARM Generic Timer: физический таймер EL1 (CNTP), тик SCHED_HZ.
#![allow(dead_code)]
use crate::config;
use core::arch::asm;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

static IRQ: AtomicU32 = AtomicU32::new(config::TIMER_IRQ_DEFAULT);
static INTERVAL: AtomicU64 = AtomicU64::new(0);

pub fn set_irq(intid: u32) {
    IRQ.store(intid, Ordering::Relaxed);
}
pub fn irq() -> u32 {
    IRQ.load(Ordering::Relaxed)
}

pub fn freq() -> u64 {
    let f: u64;
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
    f
}

/// Проверить CNTFRQ_EL0. Прошивка обязана его задать; если регистр равен
/// нулю (некоторые загрузчики/эмуляторы), ставим безопасное значение 24 МГц,
/// иначе расчёты тиков и `clock_gettime` делят на ноль.
pub fn ensure_freq() -> u64 {
    let mut f = freq();
    if f == 0 {
        let fallback = 24_000_000u64;
        unsafe { asm!("msr cntfrq_el0, {}", in(reg) fallback, options(nostack)) };
        f = freq();
        crate::kprintln!("timer: CNTFRQ_EL0 was 0, using {} Hz", fallback);
    }
    f
}

#[inline]
pub fn counter() -> u64 {
    let c: u64;
    unsafe { asm!("isb", "mrs {}, cntpct_el0", out(reg) c, options(nostack)) };
    c
}

pub fn uptime_ms() -> u64 {
    counter() / (freq() / 1000).max(1)
}

/// Время с момента старта в наносекундах (по CNTPCT).
pub fn uptime_ns() -> u128 {
    let c = counter() as u128;
    let f = freq().max(1) as u128;
    c * 1_000_000_000 / f
}

/// Период одного тика планировщика в наносекундах.
pub fn tick_ns() -> u64 {
    1_000_000_000 / config::SCHED_HZ.max(1) as u64
}

/// Запустить периодический тик на текущем ядре (PPI включается в GIC отдельно).
pub fn init_cpu() {
    let interval = freq() / config::SCHED_HZ as u64;
    INTERVAL.store(interval, Ordering::Relaxed);
    unsafe {
        asm!("msr cntp_tval_el0, {}", "mov {t}, #1", "msr cntp_ctl_el0, {t}", "isb",
             in(reg) interval, t = out(reg) _, options(nostack));
    }
}

/// Перевзвести таймер (вызывается из обработчика прерывания).
#[inline]
pub fn rearm() {
    let interval = INTERVAL.load(Ordering::Relaxed);
    unsafe { asm!("msr cntp_tval_el0, {}", in(reg) interval, options(nostack)) };
}
