//! IRQ dispatcher: GIC acknowledgment, timer, IPI, handler table.
use crate::arch::aarch64::exceptions::TrapFrame;
use crate::config;
use crate::drivers::{gic, timer};
use crate::sched;
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

static HANDLERS: [AtomicUsize; config::IRQ_TABLE_SIZE] = [const { AtomicUsize::new(0) }; config::IRQ_TABLE_SIZE];
static CURRENT_INTID: AtomicU32 = AtomicU32::new(0);

/// INTID currently being dispatched. Handlers that share one entry point
/// (for example the SMMU global/context fault lines) use this to find out
/// which line fired.
pub fn current() -> u32 {
    CURRENT_INTID.load(Ordering::Relaxed)
}

/// Register an SPI/PPI handler. The handler runs with IRQs masked;
/// it must not print (the console lock is not IRQ-safe).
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
    CURRENT_INTID.store(intid, Ordering::Relaxed);
    if intid == timer::irq() {
        timer::rearm();
        gic::eoi(iar);
        sched::tick();
    } else if intid == config::IPI_RESCHED {
        gic::eoi(iar);
        sched::preempt_check();
    } else if crate::drivers::irq_route::deliver(intid) {
        // The IRQ belongs to an EL0 driver: already masked and the thread was woken.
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
