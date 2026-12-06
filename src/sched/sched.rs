//! Приоритетный планировщик (приоритеты 0..7, больше — важнее), глобальный лок,
//! round-robin внутри приоритета, наследование приоритета, двухэтапное
//! переключение: prev -> Switching, а Ready/Blocked/Zombie выставляются уже
//! после сохранения его SP (в `finish_switch` на стеке следующего потока).
#![allow(dead_code)]
use super::context::{cpu_switch, Context};
use super::smp::{self, NO_THREAD};
use crate::config::{self, PAGE_SIZE};
use crate::mm::pmm;
use crate::sync::irq::{irq_restore, irq_save};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, Ordering};

pub type Tid = usize;
const NONE: u16 = u16::MAX;
const PRIO: usize = config::PRIORITY_LEVELS;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Free,
    Ready,
    Running,
    /// Выбран переключатель: SP ещё не сохранён, поток не должен попадать в очереди.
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
    next: u16,
    prev: u16,
    queued: bool,
    wake_tick: u64,
    wake_pending: bool,
    idle: bool,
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
    next: NONE,
    prev: NONE,
    queued: false,
    wake_tick: 0,
    wake_pending: false,
    idle: false,
    name: [0; 16],
};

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

/// Доступ к состоянию — только при удержании SCHED_LOCK.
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

// ---------- создание ----------

/// Создать idle-поток ядра `cpu`; текущий контекст ядра становится этим потоком.
/// `stack_base` — нижняя граница стека (0 для загрузочного стека).
pub fn init_cpu_idle(cpu: usize, stack_base: usize) {
    let d = smp::lock_irq();
    let s = sc();
    let t = &mut s.threads[cpu]; // слоты [0, MAX_CPUS) зарезервированы под idle
    *t = THREAD_INIT;
    t.state = State::Running;
    t.idle = true;
    t.stack = stack_base;
    t.stack_pages = if stack_base != 0 { config::KERNEL_STACK_SIZE / PAGE_SIZE } else { 0 };
    set_name(t, "idle");
    let c = smp::this();
    c.current = cpu;
    c.idle = cpu;
    c.prev = NO_THREAD;
    smp::unlock_irq(d);
}

/// Создать поток ядра. Возвращает его Tid.
pub fn spawn(name: &str, entry: extern "C" fn(usize), arg: usize, prio: u8) -> Option<Tid> {
    if prio as usize >= PRIO {
        return None;
    }
    let pages = config::KERNEL_STACK_SIZE / PAGE_SIZE;
    let stack = pmm::alloc_contiguous(pages, 1)?;
    let d = smp::lock_irq();
    let s = sc();
    let slot = (config::MAX_CPUS..config::MAX_THREADS).find(|&i| s.threads[i].state == State::Free);
    match slot {
        None => {
            smp::unlock_irq(d);
            pmm::free_contiguous(stack, pages);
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
            t.ctx = Context::new(entry as usize, arg, stack + config::KERNEL_STACK_SIZE);
            set_name(t, name);
            enqueue(s, i);
            smp::unlock_irq(d);
            smp::kick_others();
            Some(i)
        }
    }
}

// ---------- переключение ----------

/// Выбрать следующий поток и переключиться. Вызывается с SCHED_LOCK и
/// замаскированными IRQ; ВОЗВРАЩАЕТСЯ С ОТПУЩЕННЫМ ЛОКОМ.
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
    cpu.current = next;
    cpu.prev = prev;
    SWITCHES.fetch_add(1, Ordering::Relaxed);
    let pc = &mut s.threads[prev].ctx as *mut Context;
    let nc = &s.threads[next].ctx as *const Context;
    unsafe { cpu_switch(pc, nc) };
    // Мы снова работаем как `prev` (или как новый поток через thread_start).
    finish_switch();
}

/// Стадия 2: SP предыдущего потока сохранён — теперь можно публиковать его состояние.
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
                // мы уже на другом стеке — стек зомби можно вернуть
                let t = &mut s.threads[p];
                t.state = State::Zombie;
                if t.stack != 0 && !t.idle {
                    pmm::free_contiguous(t.stack, t.stack_pages);
                    t.stack = 0;
                }
            }
            _ => {}
        }
    }
    smp::raw_unlock();
}

#[no_mangle]
pub extern "C" fn sched_finish_switch() {
    finish_switch();
}

#[no_mangle]
pub extern "C" fn sched_thread_exit() -> ! {
    // оборвать IPC-обмены и привязку к процессу до захвата лока планировщика
    crate::cap::ipc::thread_exit(current());
    crate::syscall::proc::on_thread_exit(current());
    let _d = smp::lock_irq();
    switch_locked(State::Zombie);
    loop {
        core::hint::spin_loop();
    }
}

pub fn exit_current() -> ! {
    sched_thread_exit()
}

/// Добровольно уступить процессор.
pub fn yield_now() {
    let d = smp::lock_irq();
    switch_locked(State::Ready);
    irq_restore(d);
}

/// Заблокировать текущий поток до `wake`. Если `wake` уже был — вернуться сразу.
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

/// Разбудить поток (или запомнить пробуждение, если он ещё не заблокирован).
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

/// Тик таймера (из IRQ, после EOI).
pub fn tick() {
    smp::raw_lock();
    let cpu = smp::this();
    let s = sc();
    let mut woke = false;
    if cpu.id == smp::boot_cpu() {
        s.ticks += 1;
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
    let cur = cpu.current;
    let mut need = false;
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

/// Реакция на IPI перепланирования (из IRQ, после EOI).
pub fn preempt_check() {
    smp::raw_lock();
    let cur = smp::this().current;
    if preempt_needed(sc(), cur) {
        switch_locked(State::Ready);
    } else {
        smp::raw_unlock();
    }
}

/// Цикл простоя ядра (текущий контекст уже зарегистрирован как idle).
pub fn run_idle() -> ! {
    loop {
        crate::sync::irq::irq_enable();
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}

// ---------- наследование приоритета ----------

/// Поднять эффективный приоритет потока (например, IPC-сервера при вызове клиента).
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
        if q {
            enqueue(s, tid);
        }
    }
    smp::unlock_irq(d);
    smp::kick_others();
}

/// Вернуть базовый приоритет.
pub fn unboost(tid: Tid) {
    let d = smp::lock_irq();
    let s = sc();
    if tid < config::MAX_THREADS && s.threads[tid].prio != s.threads[tid].base_prio {
        let q = s.threads[tid].queued;
        remove(s, tid);
        s.threads[tid].prio = s.threads[tid].base_prio;
        if q {
            enqueue(s, tid);
        }
    }
    smp::unlock_irq(d);
}

// ---------- запросы ----------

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

/// Освободить слот зомби-потока.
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

/// (тиков, переключений контекста)
pub fn stats() -> (u64, u64) {
    (ticks(), SWITCHES.load(Ordering::Relaxed))
}

/// Для backtrace без блокировок: лежит ли адрес в стеке текущего потока.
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
