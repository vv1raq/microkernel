//! Диспетчер IRQ: подтверждение в GIC, таймер, IPI, таблица обработчиков.
use crate::arch::aarch64::exceptions::TrapFrame;
use crate::config;
use crate::drivers::{gic, timer};
use crate::sched;
use core::sync::atomic::{AtomicUsize, Ordering};

static HANDLERS: [AtomicUsize; config::IRQ_TABLE_SIZE] = [const { AtomicUsize::new(0) }; config::IRQ_TABLE_SIZE];

/// Зарегистрировать обработчик SPI/PPI. Обработчик выполняется с замаскированными IRQ;
/// печатать из него нельзя (консольный лок не рассчитан на IRQ).
pub fn register(intid: u32, handler: fn()) {
    if (intid as usize) < HANDLERS.len() {
        HANDLERS[intid as usize].store(handler as usize, Ordering::Release);
    }
}

#[no_mangle]
pub extern "C" fn irq_dispatch(_frame: &mut TrapFrame) {
    let iar = gic::ack();
    let intid = iar & 0xff_ffff;
    if intid >= 1020 {
        return; // spurious
    }
    if intid == timer::irq() {
        timer::rearm();
        gic::eoi(iar);
        sched::tick();
    } else if intid == config::IPI_RESCHED {
        gic::eoi(iar);
        sched::preempt_check();
    } else if crate::drivers::irq_route::deliver(intid) {
        // IRQ принадлежит EL0-драйверу: уже замаскирован и поток разбужен.
        gic::eoi(iar);
    } else {
        let h = HANDLERS.get(intid as usize).map_or(0, |a| a.load(Ordering::Acquire));
        if h != 0 {
            let f: fn() = unsafe { core::mem::transmute(h) };
            f();
        }
        gic::eoi(iar);
    }
}
