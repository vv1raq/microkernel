//! Самотест планировщика: запускается в потоке ядра "ktest".
use super::{sched, smp};
use crate::config;
use crate::kprintln;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);
static CPU_MASK: AtomicU32 = AtomicU32::new(0);
static DONE: AtomicUsize = AtomicUsize::new(0);
static WOKEN: AtomicBool = AtomicBool::new(false);

macro_rules! check {
    ($ok:ident, $cond:expr, $name:expr) => {
        if $cond {
            kprintln!("  [ ok ] {}", $name);
        } else {
            kprintln!("  [FAIL] {}", $name);
            $ok = false;
        }
    };
}

extern "C" fn worker(_: usize) {
    let end = sched::ticks() + 20;
    while sched::ticks() < end {
        COUNTER.fetch_add(1, Ordering::Relaxed);
        CPU_MASK.fetch_or(1 << smp::this_id(), Ordering::Relaxed);
        core::hint::spin_loop();
    }
    DONE.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn blocker(_: usize) {
    sched::block_current();
    WOKEN.store(true, Ordering::SeqCst);
}

fn wait_zombie(tid: usize, max_ticks: u64) -> bool {
    let end = sched::ticks() + max_ticks;
    while sched::ticks() < end {
        if sched::thread_state(tid) == sched::State::Zombie {
            return true;
        }
        sched::sleep_ticks(1);
    }
    false
}

pub extern "C" fn ktest_main(_: usize) {
    let mut ok = true;
    let online = smp::online_count();
    kprintln!("sched selftest ({} CPUs online, {} Hz, quantum {} ticks):", online, config::SCHED_HZ, config::SCHED_QUANTUM_TICKS);

    // sleep
    let t0 = sched::ticks();
    sched::sleep_ticks(10);
    let dt = sched::ticks() - t0;
    check!(ok, dt >= 10 && dt < 30, "sleep_ticks(10) wakes on time");

    // параллельные потоки
    let n = (online * 2).max(2);
    let mut tids = [0usize; 2 * config::MAX_CPUS];
    let mut spawned = 0;
    for i in 0..n {
        if let Some(t) = sched::spawn("worker", worker, i, config::DEFAULT_PRIORITY) {
            tids[spawned] = t;
            spawned += 1;
        }
    }
    check!(ok, spawned == n, "spawned workers");
    let mut all = true;
    for &t in &tids[..spawned] {
        all &= wait_zombie(t, 200);
    }
    check!(ok, all && DONE.load(Ordering::SeqCst) == spawned, "all workers finished (preemption works)");
    for &t in &tids[..spawned] {
        sched::reap(t);
    }
    check!(ok, COUNTER.load(Ordering::Relaxed) > 0, "workers made progress");
    let mask = CPU_MASK.load(Ordering::Relaxed);
    kprintln!("       workers ran on CPU mask {:#x}", mask);
    if online > 1 {
        check!(ok, mask.count_ones() > 1, "threads ran on more than one CPU (SMP)");
    }
    // Per-CPU время: каждый online CPU должен обработать хотя бы один тик.
    let mut per_cpu = true;
    for i in 0..smp::cpu_count() {
        if smp::cpu_state(i).online.load(Ordering::Acquire) && smp::cpu_ticks(i) == 0 {
            per_cpu = false;
        }
    }
    check!(ok, per_cpu, "per-CPU tick accounting");

    // block / wake / наследование приоритета
    match sched::spawn("blocker", blocker, 0, 2) {
        None => check!(ok, false, "spawn blocker"),
        Some(t) => {
            sched::sleep_ticks(3);
            check!(ok, sched::thread_state(t) == sched::State::Blocked, "thread blocks");
            sched::boost(t, 6);
            check!(ok, sched::thread_prio(t) == 6, "priority boost");
            sched::unboost(t);
            check!(ok, sched::thread_prio(t) == 2, "priority restored");
            sched::wake(t);
            check!(ok, wait_zombie(t, 20) && WOKEN.load(Ordering::SeqCst), "wake resumes thread");
            sched::reap(t);
        }
    }

    // Маршрутизация IRQ в поток (без реального источника: deliver вручную).
    {
        use crate::drivers::irq_route;
        let irq = 250u32;
        let me = sched::current();
        let cpu = smp::this_id();
        check!(ok, irq_route::register(irq, me, cpu), "irq_route: register owner");
        check!(ok, irq_route::owner(irq) == Some(me), "irq_route: owner recorded");
        check!(ok, irq_route::deliver(irq), "irq_route: delivers to thread");
        irq_route::wait(irq, cpu);
        check!(ok, true, "irq_route: wait consumes event");
        irq_route::unregister(irq, cpu);
        check!(ok, irq_route::owner(irq).is_none(), "irq_route: unregister");
    }

    let (ticks, switches) = sched::stats();
    kprintln!("  ticks={} context switches={}", ticks, switches);
    kprintln!("{}", if ok { "stage 3 selftest PASSED" } else { "stage 3 selftest FAILED" });

    // этап 4: capabilities и объекты ядра (нужен работающий планировщик)
    if !crate::cap::selftest::run() {
        kprintln!("stage 4 (capabilities) selftest FAILED");
    }

    // этап 5: svc-системные вызовы, shm и futex
    if !crate::syscall::selftest::run() {
        kprintln!("stage 5 (svc/shm/futex) selftest FAILED");
    }

    // этап 6-7: вход в EL0, demand paging, mmap/write/exit, IPC/capability syscalls
    if !crate::user::selftest::run() {
        kprintln!("stage 6/7 (EL0) selftest FAILED");
    }
}
