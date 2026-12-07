//! Priority scheduler (priorities 0..7, higher is more important), global lock,
//! round-robin within a priority, priority inheritance, two-stage
//! switch: prev -> Switching, while Ready/Blocked/Zombie are set only
//! after its SP has been saved (in `finish_switch` on the next thread's stack).
#![allow(dead_code)]
use super::context::{cpu_switch, Context};
use super::smp::{self, NO_THREAD};
use crate::arch::aarch64::exceptions::TrapFrame;
use crate::config::{self, PAGE_SIZE};
use crate::mm::{mmu, pmm};
use crate::sync::irq::{irq_restore, irq_save};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};

pub type Tid = usize;
const NONE: u16 = u16::MAX;
const PRIO: usize = config::PRIORITY_LEVELS;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Free,
    Ready,
    Running,
    /// Switch selected: SP not yet saved, the thread must not enter the queues.
    Switching,
    Blocked,
    Zombie,
}

pub struct Thread {
    pub state: State,
    after: State,
    pub prio: u8,
    pub base_prio: u8,
    quantum: u32,
    ctx: Context,
    stack: usize,
    stack_pages: usize,
    /// Start of the allocated range (may include a guard page).
    stack_alloc: usize,
    stack_alloc_pages: usize,
    next: u16,
    prev: u16,
    queued: bool,
    wake_tick: u64,
    wake_pending: bool,
    idle: bool,
    /// TTBR0 to install when switching to the thread (0 — kernel).
    ttbr0: u64,
    /// Return code for join(); meaningful in the Zombie state.
    exit_code: i64,
    /// Process killed: the thread must terminate at the first opportunity.
    kill_pending: bool,
    kill_code: i64,
    /// Ticks spent in the Ready state without a CPU (aging).
    age: u8,
    /// Priority raised specifically by aging (reset on start).
    aged_boost: bool,
    pub name: [u8; 16],
}

const THREAD_INIT: Thread = Thread {
    state: State::Free,
    after: State::Free,
    prio: 0,
    base_prio: 0,
    quantum: 0,
    ctx: Context::ZERO,
    stack: 0,
    stack_pages: 0,
    stack_alloc: 0,
    stack_alloc_pages: 0,
    next: NONE,
    prev: NONE,
    queued: false,
    wake_tick: 0,
    wake_pending: false,
    idle: false,
    ttbr0: 0,
    exit_code: 0,
    kill_pending: false,
    kill_code: 0,
    age: 0,
    aged_boost: false,
    name: [0; 16],
};

// Entry to EL0 from a prepared TrapFrame (asm in vectors.S).
extern "C" {
    fn user_enter();
}

struct Sched {
    threads: [Thread; config::MAX_THREADS],
    head: [u16; PRIO],
    tail: [u16; PRIO],
    ticks: u64,
}

struct SchedCell(UnsafeCell<Sched>);
unsafe impl Sync for SchedCell {}
static SCHED: SchedCell = SchedCell(UnsafeCell::new(Sched {
    threads: [THREAD_INIT; config::MAX_THREADS],
    head: [NONE; PRIO],
    tail: [NONE; PRIO],
    ticks: 0,
}));
static SWITCHES: AtomicU64 = AtomicU64::new(0);

/// State access is allowed only while holding SCHED_LOCK.
fn sc() -> &'static mut Sched {
    unsafe { &mut *SCHED.0.get() }
}

fn enqueue(s: &mut Sched, tid: usize) {
    let p = s.threads[tid].prio as usize;
    let t = tid as u16;
    s.threads[tid].next = NONE;
    s.threads[tid].prev = s.tail[p];
    if s.tail[p] != NONE {
        let tl = s.tail[p] as usize;
        s.threads[tl].next = t;
    } else {
        s.head[p] = t;
    }
    s.tail[p] = t;
    s.threads[tid].queued = true;
    s.threads[tid].state = State::Ready;
    s.threads[tid].age = 0;
}

fn remove(s: &mut Sched, tid: usize) {
    if !s.threads[tid].queued {
        return;
    }
    let p = s.threads[tid].prio as usize;
    let (pv, nx) = (s.threads[tid].prev, s.threads[tid].next);
    if pv != NONE {
        s.threads[pv as usize].next = nx;
    } else {
        s.head[p] = nx;
    }
    if nx != NONE {
        s.threads[nx as usize].prev = pv;
    } else {
        s.tail[p] = pv;
    }
    s.threads[tid].queued = false;
}

fn best(s: &Sched) -> Option<usize> {
    for p in (0..PRIO).rev() {
        if s.head[p] != NONE {
            return Some(s.head[p] as usize);
        }
    }
    None
}

fn set_name(t: &mut Thread, name: &str) {
    t.name = [0; 16];
    for (i, b) in name.bytes().take(15).enumerate() {
        t.name[i] = b;
    }
}

// ---------- creation ----------

/// Create an idle kernel thread for `cpu`; the current kernel context becomes that thread.
/// `stack_base` is the bottom of the stack (0 for the boot stack).
pub fn init_cpu_idle(cpu: usize, stack_base: usize) {
    let d = smp::lock_irq();
    let s = sc();
    let t = &mut s.threads[cpu]; // slots [0, MAX_CPUS) are reserved for idle
    *t = THREAD_INIT;
    t.state = State::Running;
    t.idle = true;
    t.stack = stack_base;
    t.stack_pages = if stack_base != 0 { config::KERNEL_STACK_SIZE / PAGE_SIZE } else { 0 };
    t.stack_alloc = 0;
    t.stack_alloc_pages = 0;
    set_name(t, "idle");
    let c = smp::this();
    c.current = cpu;
    c.idle = cpu;
    c.prev = NO_THREAD;
    smp::unlock_irq(d);
}

/// Allocate a thread stack. With HARDEN_STACK_GUARD there is a page below the
/// stack removed from the kernel identity mapping: overflow hits a fault.
fn alloc_stack(pages: usize) -> Option<(usize, usize, usize)> {
    let extra = if config::HARDEN_STACK_GUARD { 1 } else { 0 };
    let total = pages + extra;
    let raw = pmm::alloc_contiguous(total, 1)?;
    if extra != 0 {
        if mmu::guard_kernel_page(raw).is_err() {
            // Do not leave a half-configured stack: without the guard it is still
            // safer to continue than to lose the pages.
            pmm::free_contiguous(raw, total);
            return None;
        }
    }
    Some((raw + extra * PAGE_SIZE, raw, total))
}

fn free_stack(t: &mut Thread) {
    if t.stack_alloc != 0 && t.stack_alloc_pages != 0 {
        free_stack_parts(t.stack, t.stack_alloc, t.stack_alloc_pages);
        t.stack_alloc = 0;
        t.stack_alloc_pages = 0;
    } else if t.stack != 0 && !t.idle {
        pmm::free_contiguous(t.stack, t.stack_pages);
    }
    t.stack = 0;
}

fn free_stack_parts(stack: usize, alloc: usize, alloc_pages: usize) {
    if stack != alloc {
        // Restore the guard page's identity mapping, otherwise the PMM will later
        // hand it to a process and the kernel won't be able to access it by PA.
        let _ = mmu::unguard_kernel_page(alloc);
    }
    pmm::free_contiguous(alloc, alloc_pages);
}

/// Create a kernel thread. Returns its Tid.
pub fn spawn(name: &str, entry: extern "C" fn(usize), arg: usize, prio: u8) -> Option<Tid> {
    if prio as usize >= PRIO {
        return None;
    }
    let pages = config::KERNEL_STACK_SIZE / PAGE_SIZE;
    let (stack, alloc, alloc_pages) = alloc_stack(pages)?;
    let d = smp::lock_irq();
    let s = sc();
    let slot = (config::MAX_CPUS..config::MAX_THREADS).find(|&i| s.threads[i].state == State::Free);
    match slot {
        None => {
            smp::unlock_irq(d);
            free_stack_parts(stack, alloc, alloc_pages);
            None
        }
        Some(i) => {
            let t = &mut s.threads[i];
            *t = THREAD_INIT;
            t.prio = prio;
            t.base_prio = prio;
            t.quantum = config::SCHED_QUANTUM_TICKS;
            t.stack = stack;
            t.stack_pages = pages;
            t.stack_alloc = alloc;
            t.stack_alloc_pages = alloc_pages;
            t.ctx = Context::new(entry as usize, arg, stack + config::KERNEL_STACK_SIZE);
            set_name(t, name);
            enqueue(s, i);
            smp::unlock_irq(d);
            smp::kick_others();
            Some(i)
        }
    }
}

/// Create a thread that starts in EL0 at address `entry`.
///
/// The thread is initially NOT enqueued: the caller must bind it to a
/// process (`proc::bind`) and then call `start`, otherwise the scheduler may
/// run it before TTBR0/CSpace are bound. A TrapFrame is prepared on the kernel
/// stack: ERET restores it and enters EL0 with `user_sp`.
pub fn create_user_thread(entry: usize, user_sp: usize, arg: u64, prio: u8, ttbr0: u64) -> Option<Tid> {
    if prio as usize >= PRIO || user_sp & 0xf != 0 {
        return None;
    }
    let pages = config::KERNEL_STACK_SIZE / PAGE_SIZE;
    let (stack, alloc, alloc_pages) = alloc_stack(pages)?;
    // Place the frame with 16-byte alignment; restore_regs expects 304 bytes.
    let frame_addr = (stack + config::KERNEL_STACK_SIZE - size_of::<TrapFrame>()) & !0xf;
    let frame = frame_addr as *mut TrapFrame;
    unsafe {
        core::ptr::write_bytes(frame as *mut u8, 0, size_of::<TrapFrame>());
        (*frame).x[0] = arg;
        (*frame).sp_el0 = user_sp as u64;
        (*frame).elr = entry as u64;
        // EL0t with IRQ enabled: the timer must preempt the user,
        // otherwise `kill` cannot stop a process in a tight loop.
        // On entry to EL1 the exception itself masks DAIF.
        (*frame).spsr = 0;
    }

    let d = smp::lock_irq();
    let s = sc();
    let slot = (config::MAX_CPUS..config::MAX_THREADS).find(|&i| s.threads[i].state == State::Free);
    match slot {
        None => {
            smp::unlock_irq(d);
            free_stack_parts(stack, alloc, alloc_pages);
            None
        }
        Some(i) => {
            let t = &mut s.threads[i];
            *t = THREAD_INIT;
            t.prio = prio;
            t.base_prio = prio;
            t.quantum = config::SCHED_QUANTUM_TICKS;
            t.stack = stack;
            t.stack_pages = pages;
            t.stack_alloc = alloc;
            t.stack_alloc_pages = alloc_pages;
            t.ttbr0 = ttbr0;
            t.ctx = Context::new(user_enter as usize, frame_addr, frame_addr);
            set_name(t, "user");
            // Ready but not queued — until `start` after binding to the process.
            t.state = State::Ready;
            smp::unlock_irq(d);
            Some(i)
        }
    }
}

/// Enqueue a thread created by `create_user_thread`.
pub fn start(tid: Tid) {
    let d = smp::lock_irq();
    let s = sc();
    if tid < config::MAX_THREADS
        && s.threads[tid].state == State::Ready
        && !s.threads[tid].queued
    {
        enqueue(s, tid);
    }
    smp::unlock_irq(d);
    smp::kick_others();
}

/// Cancel a thread that has not been started yet (process binding failed).
pub fn cancel_unstarted(tid: Tid) {
    if tid >= config::MAX_THREADS {
        return;
    }
    let d = smp::lock_irq();
    let s = sc();
    let t = &mut s.threads[tid];
    if t.state == State::Ready && !t.queued {
        free_stack(t);
        *t = THREAD_INIT;
    }
    smp::unlock_irq(d);
}

/// TTBR0 stored for the thread (0 — kernel).
pub fn set_thread_ttbr0(tid: Tid, value: u64) {
    if tid >= config::MAX_THREADS {
        return;
    }
    let d = smp::lock_irq();
    sc().threads[tid].ttbr0 = value;
    smp::unlock_irq(d);
}

// ---------- switching ----------

/// Pick the next thread and switch to it. Called with SCHED_LOCK held and
/// IRQ masked; RETURNS WITH THE LOCK RELEASED.
fn switch_locked(after: State) {
    let cpu = smp::this();
    let s = sc();
    let prev = cpu.current;
    let b = best(s);
    let next = if after == State::Ready {
        match b {
            Some(n) if s.threads[prev].idle || s.threads[n].prio >= s.threads[prev].prio => n,
            _ => {
                smp::raw_unlock();
                return;
            }
        }
    } else {
        b.unwrap_or(cpu.idle)
    };
    if next == prev {
        smp::raw_unlock();
        return;
    }
    if !s.threads[next].idle {
        remove(s, next);
    }
    s.threads[prev].state = State::Switching;
    s.threads[prev].after = after;
    s.threads[next].state = State::Running;
    s.threads[next].quantum = config::SCHED_QUANTUM_TICKS;
    s.threads[next].age = 0;
    if s.threads[next].aged_boost {
        // Aging granted a temporary priority; after getting the CPU, restore
        // the base priority so inheritance/boost semantics are not broken.
        s.threads[next].prio = s.threads[next].base_prio;
        s.threads[next].aged_boost = false;
    }
    cpu.current = next;
    cpu.prev = prev;
    // Address space of the next thread. The kernel (identity) and the stacks
    // are present in every process table, so TTBR0 can be switched
    // right here, before the previous thread's stack is saved.
    let ttbr = s.threads[next].ttbr0;
    mmu::activate_ttbr0(if ttbr != 0 { ttbr } else { mmu::kernel_ttbr0() });
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    let pc = &mut s.threads[prev].ctx as *mut Context;
    let nc = &s.threads[next].ctx as *const Context;
    unsafe { cpu_switch(pc, nc) };
    // We are running as `prev` again (or as a new thread via thread_start).
    finish_switch();
}

/// Stage 2: the previous thread's SP has been saved — now its state can be published.
fn finish_switch() {
    let cpu = smp::this();
    let p = cpu.prev;
    cpu.prev = NO_THREAD;
    if p != NO_THREAD {
        let s = sc();
        let after = s.threads[p].after;
        match after {
            State::Ready => {
                if s.threads[p].idle {
                    s.threads[p].state = State::Ready;
                } else {
                    enqueue(s, p);
                }
            }
            State::Blocked => s.threads[p].state = State::Blocked,
            State::Zombie => {
                // we are already on another stack — the zombie's stack can be returned
                let t = &mut s.threads[p];
                t.state = State::Zombie;
                if !t.idle {
                    free_stack(t);
                }
            }
            _ => {}
        }
    }
    smp::raw_unlock();
    // The thread may have been killed while it was queued/blocked. Check after
    // releasing the scheduler lock so `sched_thread_exit` can take it again.
    exit_if_killed();
}

#[no_mangle]
pub extern "C" fn sched_finish_switch() {
    finish_switch();
}

#[no_mangle]
pub extern "C" fn sched_thread_exit(code: i64) -> ! {
    // tear down IPC exchanges, remove the thread from port/futex queues and drop
    // the process binding before acquiring the scheduler lock
    crate::cap::ipc::thread_exit(current());
    crate::cap::ops::thread_exit(current());
    crate::syscall::futex::thread_exit(current());
    crate::drivers::irq_route::thread_exit(current());
    crate::syscall::proc::on_thread_exit(current(), code);
    let _d = smp::lock_irq();
    let cur = smp::this().current;
    sc().threads[cur].exit_code = code;
    switch_locked(State::Zombie);
    loop {
        core::hint::spin_loop();
    }
}

pub fn exit_current(code: i64) -> ! {
    sched_thread_exit(code)
}

/// Voluntarily yield the CPU.
pub fn yield_now() {
    let d = smp::lock_irq();
    switch_locked(State::Ready);
    irq_restore(d);
}

/// Block the current thread until `wake`. If `wake` already happened, return immediately.
pub fn block_current() {
    let d = smp::lock_irq();
    let s = sc();
    let cur = smp::this().current;
    if s.threads[cur].wake_pending {
        s.threads[cur].wake_pending = false;
        smp::unlock_irq(d);
        return;
    }
    switch_locked(State::Blocked);
    irq_restore(d);
}

pub fn sleep_ticks(n: u64) {
    if n == 0 {
        return yield_now();
    }
    let d = smp::lock_irq();
    let s = sc();
    let cur = smp::this().current;
    s.threads[cur].wake_tick = s.ticks + n;
    switch_locked(State::Blocked);
    irq_restore(d);
}

/// Wake a thread (or remember the wakeup if it is not blocked yet).
pub fn wake(tid: Tid) {
    let d = smp::lock_irq();
    let s = sc();
    let mut kick = false;
    if tid < config::MAX_THREADS {
        match s.threads[tid].state {
            State::Blocked => {
                s.threads[tid].wake_tick = 0;
                enqueue(s, tid);
                kick = true;
            }
            State::Free | State::Zombie => {}
            _ => s.threads[tid].wake_pending = true,
        }
    }
    smp::unlock_irq(d);
    if kick {
        smp::kick_others();
    }
}

/// Mark a thread as terminating. If it is blocked — wake it; if it is
/// running on another CPU — ask for a reschedule. The actual exit
/// happens in `exit_if_killed` on that thread (tick/IPI/switch).
pub fn kill_thread(tid: Tid, code: i64) {
    if tid >= config::MAX_THREADS {
        return;
    }
    let d = smp::lock_irq();
    let s = sc();
    let t = &mut s.threads[tid];
    if t.state == State::Free || t.state == State::Zombie || t.idle {
        smp::unlock_irq(d);
        return;
    }
    t.kill_pending = true;
    t.kill_code = code;
    let blocked = t.state == State::Blocked;
    smp::unlock_irq(d);
    if blocked {
        wake(tid);
    }
    smp::kick_others();
}

/// Terminate the current thread if it has been marked killed. Called without the
/// scheduler lock (from finish_switch, tick, preempt_check).
fn exit_if_killed() {
    let d = smp::lock_irq();
    let cur = smp::this().current;
    let code = if cur < config::MAX_THREADS && sc().threads[cur].kill_pending {
        Some(sc().threads[cur].kill_code)
    } else {
        None
    };
    smp::unlock_irq(d);
    if let Some(code) = code {
        sched_thread_exit(code);
    }
}

/// Timer tick (from IRQ, after EOI).
pub fn tick() {
    exit_if_killed();
    smp::raw_lock();
    let cpu = smp::this();
    cpu.ticks.fetch_add(1, Ordering::Relaxed);
    let s = sc();
    let mut woke = false;
    if cpu.id == smp::boot_cpu() {
        s.ticks += 1;
        // The watchdog must not reset the device while the kernel is running.
        if s.ticks % crate::drivers::watchdog::qcom::KICK_PERIOD_TICKS == 0 {
            crate::drivers::watchdog::qcom::kick();
        }
        let now = s.ticks;
        for i in config::MAX_CPUS..config::MAX_THREADS {
            let t = &s.threads[i];
            if t.state == State::Blocked && t.wake_tick != 0 && t.wake_tick <= now {
                s.threads[i].wake_tick = 0;
                enqueue(s, i);
                woke = true;
            }
        }
    }
    // Aging: threads that sit in Ready for a long time get +1 priority.
    let mut boost = [0u16; config::MAX_THREADS];
    let mut nboost = 0usize;
    for i in config::MAX_CPUS..config::MAX_THREADS {
        let t = &mut s.threads[i];
        if t.state == State::Ready && t.queued {
            t.age = t.age.saturating_add(1);
            if t.age >= config::SCHED_AGING_TICKS
                && (t.prio as usize) + 1 < config::PRIORITY_LEVELS
                && !t.aged_boost
            {
                boost[nboost] = i as u16;
                nboost += 1;
            }
        }
    }
    for k in 0..nboost {
        let i = boost[k] as usize;
        remove(s, i);
        s.threads[i].prio = s.threads[i].prio.saturating_add(1);
        s.threads[i].aged_boost = true;
        enqueue(s, i);
    }

    let cur = cpu.current;
    let mut need = nboost != 0;
    if !s.threads[cur].idle {
        let t = &mut s.threads[cur];
        if t.quantum > 0 {
            t.quantum -= 1;
        }
        if t.quantum == 0 {
            t.quantum = config::SCHED_QUANTUM_TICKS;
            need = true;
        }
    }
    if preempt_needed(s, cur) {
        need = true;
    }
    if woke {
        smp::kick_others();
    }
    if need {
        switch_locked(State::Ready);
    } else {
        smp::raw_unlock();
    }
}

fn preempt_needed(s: &Sched, cur: usize) -> bool {
    match best(s) {
        Some(b) => s.threads[cur].idle || s.threads[b].prio > s.threads[cur].prio,
        None => false,
    }
}

/// Reaction to a reschedule IPI (from IRQ, after EOI).
pub fn preempt_check() {
    exit_if_killed();
    smp::raw_lock();
    let cur = smp::this().current;
    if preempt_needed(sc(), cur) {
        switch_locked(State::Ready);
    } else {
        smp::raw_unlock();
    }
}

/// Kernel idle loop (the current context is already registered as idle).
pub fn run_idle() -> ! {
    loop {
        crate::sync::irq::irq_enable();
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}

// ---------- priority inheritance ----------

/// Raise a thread's effective priority (e.g. an IPC server when a client calls it).
pub fn boost(tid: Tid, prio: u8) {
    if prio as usize >= PRIO {
        return;
    }
    let d = smp::lock_irq();
    let s = sc();
    if tid < config::MAX_THREADS && prio > s.threads[tid].prio {
        let q = s.threads[tid].queued;
        remove(s, tid);
        s.threads[tid].prio = prio;
        s.threads[tid].aged_boost = false;
        if q {
            enqueue(s, tid);
        }
    }
    smp::unlock_irq(d);
    smp::kick_others();
}

/// Restore the base priority.
pub fn unboost(tid: Tid) {
    let d = smp::lock_irq();
    let s = sc();
    if tid < config::MAX_THREADS && s.threads[tid].prio != s.threads[tid].base_prio {
        let q = s.threads[tid].queued;
        remove(s, tid);
        s.threads[tid].prio = s.threads[tid].base_prio;
        s.threads[tid].aged_boost = false;
        if q {
            enqueue(s, tid);
        }
    }
    smp::unlock_irq(d);
}

// ---------- queries ----------

pub fn current() -> Tid {
    let d = irq_save();
    let t = smp::this().current;
    irq_restore(d);
    t
}

pub fn ticks() -> u64 {
    let d = smp::lock_irq();
    let t = sc().ticks;
    smp::unlock_irq(d);
    t
}

pub fn thread_state(tid: Tid) -> State {
    let d = smp::lock_irq();
    let st = if tid < config::MAX_THREADS { sc().threads[tid].state } else { State::Free };
    smp::unlock_irq(d);
    st
}

pub fn thread_prio(tid: Tid) -> u8 {
    let d = smp::lock_irq();
    let p = if tid < config::MAX_THREADS { sc().threads[tid].prio } else { 0 };
    smp::unlock_irq(d);
    p
}

/// Return code of a zombie thread.
pub fn exit_code(tid: Tid) -> Option<i64> {
    let d = smp::lock_irq();
    let r = if tid < config::MAX_THREADS && sc().threads[tid].state == State::Zombie {
        Some(sc().threads[tid].exit_code)
    } else {
        None
    };
    smp::unlock_irq(d);
    r
}

/// Wait for a thread to finish, polling its state once per tick.
pub fn join(tid: Tid, max_ticks: u64) -> Option<i64> {
    let end = ticks().saturating_add(max_ticks);
    loop {
        match thread_state(tid) {
            State::Zombie => return exit_code(tid),
            State::Free => return None,
            _ => {}
        }
        if ticks() >= end {
            return None;
        }
        sleep_ticks(1);
    }
}

/// Free the slot of a zombie thread.
pub fn reap(tid: Tid) -> bool {
    let d = smp::lock_irq();
    let s = sc();
    let ok = tid < config::MAX_THREADS && s.threads[tid].state == State::Zombie;
    if ok {
        s.threads[tid] = THREAD_INIT;
    }
    smp::unlock_irq(d);
    ok
}

/// (ticks, context switches)
pub fn stats() -> (u64, u64) {
    (ticks(), SWITCHES.load(Ordering::Relaxed))
}

/// For lock-free backtrace: whether the address lies in the current thread's stack.
pub fn stack_contains(addr: usize) -> bool {
    if !smp::percpu_ready() {
        return false;
    }
    let cur = smp::this().current;
    if cur >= config::MAX_THREADS {
        return false;
    }
    let t = &sc().threads[cur];
    t.stack != 0 && addr >= t.stack && addr < t.stack + config::KERNEL_STACK_SIZE
}
