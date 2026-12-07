//! Routing of hardware IRQs to EL0 threads.
//!
//! A device capability carries an INTID. A driver thread registers as the
//! handler (`register`): the kernel enables the IRQ in the GIC and remembers
//! the owner. When the interrupt fires, the kernel masks it in the GIC,
//! increments a counter and wakes the thread. `wait` blocks until delivery,
//! takes one event and re-enables the IRQ in the GIC (the driver has time to
//! clear the source).
//!
//! Only SPIs (INTID >= 32) are supported: they are the only ones that make
//! sense to hand out beyond the kernel. PPI/SGI stay with the kernel.
use crate::config;
use crate::drivers::gic;
use crate::sched;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

const NONE: u16 = u16::MAX;

/// IRQ owner (tid) or `NONE`.
static OWNER: [AtomicU16; config::IRQ_TABLE_SIZE] =
    [const { AtomicU16::new(NONE) }; config::IRQ_TABLE_SIZE];
/// Accumulated but not yet taken interrupts.
static PENDING: [AtomicU32; config::IRQ_TABLE_SIZE] =
    [const { AtomicU32::new(0) }; config::IRQ_TABLE_SIZE];

fn idx(intid: u32) -> Option<usize> {
    let i = intid as usize;
    if intid >= 32 && i < config::IRQ_TABLE_SIZE {
        Some(i)
    } else {
        None
    }
}

fn enable(intid: u32, cpu: usize) {
    if intid < 32 {
        gic::enable_percpu(cpu, intid, config::GIC_DEFAULT_PRIORITY);
    } else {
        let mpidr = sched::smp::cpu_mpidr(cpu);
        gic::enable_spi(intid, config::GIC_DEFAULT_PRIORITY, mpidr);
    }
}

fn disable(intid: u32, cpu: usize) {
    if intid < 32 {
        gic::disable_percpu(cpu, intid);
    } else {
        gic::disable_spi(intid);
    }
}

/// Register thread `tid` as the handler for `intid`. Returns false if the INTID
/// is not an SPI, is already taken by another thread, or is out of table range.
pub fn register(intid: u32, tid: usize, cpu: usize) -> bool {
    let Some(i) = idx(intid) else {
        return false;
    };
    let prev = OWNER[i].load(Ordering::Acquire);
    if prev != NONE && prev as usize != tid {
        return false;
    }
    OWNER[i].store(tid as u16, Ordering::Release);
    PENDING[i].store(0, Ordering::Release);
    enable(intid, cpu);
    true
}

/// Unregister and silence the IRQ.
pub fn unregister(intid: u32, cpu: usize) {
    if let Some(i) = idx(intid) {
        disable(intid, cpu);
        OWNER[i].store(NONE, Ordering::Release);
        PENDING[i].store(0, Ordering::Release);
    }
}

/// Called from `irq_dispatch`: if the IRQ has an EL0 owner, deliver the event
/// to it. Returns true if the interrupt is "user" owned.
pub fn deliver(intid: u32) -> bool {
    let Some(i) = idx(intid) else {
        return false;
    };
    let owner = OWNER[i].load(Ordering::Acquire);
    if owner == NONE {
        return false;
    }
    // Mask before handling, otherwise a level-triggered IRQ would storm.
    disable(intid, 0);
    PENDING[i].fetch_add(1, Ordering::Release);
    sched::wake(owner as usize);
    true
}

/// Wait for an event from the IRQ and re-enable it.
pub fn wait(intid: u32, cpu: usize) {
    let Some(i) = idx(intid) else {
        return;
    };
    // Enable the IRQ before waiting: after delivery the kernel masked it.
    enable(intid, cpu);
    loop {
        if PENDING[i].load(Ordering::Acquire) > 0 {
            PENDING[i].fetch_sub(1, Ordering::AcqRel);
            return;
        }
        sched::block_current();
    }
}

/// The thread has exited: drop its registrations so a reused tid is not woken.
pub fn thread_exit(tid: usize) {
    for i in 0..config::IRQ_TABLE_SIZE {
        if OWNER[i].load(Ordering::Acquire) as usize == tid {
            disable(i as u32, 0);
            OWNER[i].store(NONE, Ordering::Release);
            PENDING[i].store(0, Ordering::Release);
        }
    }
}

/// Current IRQ owner (for self-tests).
pub fn owner(intid: u32) -> Option<usize> {
    idx(intid).and_then(|i| {
        let o = OWNER[i].load(Ordering::Acquire);
        if o == NONE { None } else { Some(o as usize) }
    })
}
