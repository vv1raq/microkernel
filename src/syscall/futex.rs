//! Futex: wait and wake on a 32-bit word of user memory.
//!
//! The table key is the physical address of the word. This is essential for
//! shared memory: the same region may be mapped into different address spaces
//! and at different VAs, but `futex_wait`/`futex_wake` will meet on the same
//! key.
//!
//! The protocol matches a regular futex: the user changes the word and calls
//! `FUTEX_WAKE`; the kernel checks the word under the table lock, so a lost
//! wakeup is impossible (either the wake sees a waiter, or the waiter sees the
//! new value and gets `EAGAIN`).
use super::{abi, proc, SysResult};
use crate::cap::object::WaitQueue;
use crate::config;
use crate::sched;
use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::SpinLock;
use core::sync::atomic::{fence, Ordering};

#[derive(Clone, Copy)]
struct Slot {
    used: bool,
    key: usize,
    q: WaitQueue,
}

const EMPTY_SLOT: Slot = Slot {
    used: false,
    key: 0,
    q: WaitQueue::NEW,
};

struct Table {
    slots: [Slot; config::FUTEX_SLOTS],
}

static FUTEX: SpinLock<Table> = SpinLock::new(Table {
    slots: [EMPTY_SLOT; config::FUTEX_SLOTS],
});

impl Table {
    fn find(&self, key: usize) -> Option<usize> {
        self.slots.iter().position(|s| s.used && s.key == key)
    }

    fn find_or_free(&mut self, key: usize) -> Option<usize> {
        if let Some(i) = self.find(key) {
            return Some(i);
        }
        self.slots.iter().position(|s| !s.used)
    }

    fn clear_if_empty(&mut self, i: usize) {
        if self.slots[i].q.len() == 0 {
            self.slots[i] = EMPTY_SLOT;
        }
    }
}

/// Short critical section of the futex table (IRQs are masked so the
/// thread cannot be preempted while holding the lock).
fn with<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let d = irq_save();
    let r = {
        let mut g = FUTEX.lock();
        f(&mut g)
    };
    irq_restore(d);
    r
}

fn remove(key: usize, tid: usize) {
    with(|t| {
        if let Some(i) = t.find(key) {
            t.slots[i].q.remove(tid);
            t.clear_if_empty(i);
        }
    });
}

fn contains(key: usize, tid: usize) -> bool {
    with(|t| {
        t.find(key)
            .map(|i| t.slots[i].q.contains(tid))
            .unwrap_or(false)
    })
}

fn wake_key(key: usize, count: usize) -> usize {
    let mut out = [0u16; config::WAIT_QUEUE_LEN];
    let n = with(|t| {
        let mut n = 0;
        if let Some(i) = t.find(key) {
            while n < count && n < out.len() {
                match t.slots[i].q.pop() {
                    Some(tid) => {
                        out[n] = tid as u16;
                        n += 1;
                    }
                    None => break,
                }
            }
            t.clear_if_empty(i);
        }
        n
    });
    for i in 0..n {
        sched::wake(out[i] as usize);
    }
    n
}

fn wait(uaddr: usize, expected: u32, timeout_ticks: u64) -> SysResult<isize> {
    let key = proc::resolve_u32(uaddr, false)?;
    let me = sched::current();
    let deadline = if timeout_ticks == 0 {
        0
    } else {
        sched::ticks().saturating_add(timeout_ticks)
    };
    let mut queued = false;

    loop {
        if !queued {
            let d = irq_save();
            let state = {
                let mut t = FUTEX.lock();
                // The word check and the enqueue happen under the same
                // lock: FUTEX_WAKE also takes this lock after writing the word.
                fence(Ordering::Acquire);
                let cur = unsafe { core::ptr::read_volatile(key as *const u32) };
                if cur != expected {
                    Err(abi::EAGAIN)
                } else {
                    match t.find_or_free(key) {
                        None => Err(abi::ENOMEM),
                        Some(i) => {
                            if !t.slots[i].used {
                                t.slots[i] = Slot {
                                    used: true,
                                    key,
                                    q: WaitQueue::NEW,
                                };
                            }
                            if t.slots[i].q.push(me) {
                                fence(Ordering::Release);
                                Ok(())
                            } else {
                                t.clear_if_empty(i);
                                Err(abi::EBUSY)
                            }
                        }
                    }
                }
            };
            irq_restore(d);
            state?;
            queued = true;
        }

        if timeout_ticks == 0 {
            sched::block_current();
        } else {
            if sched::ticks() >= deadline {
                if contains(key, me) {
                    remove(key, me);
                    return Err(abi::ETIMEDOUT);
                }
                // We were woken between the check and the removal.
                return Ok(0);
            }
            sched::sleep_ticks(1);
        }

        // Woken up: if we were dequeued — success, otherwise retry.
        if !contains(key, me) {
            return Ok(0);
        }
    }
}

fn wake(uaddr: usize, count: u64) -> SysResult<isize> {
    let key = proc::resolve_u32(uaddr, false)?;
    let n = wake_key(key, count.min(usize::MAX as u64) as usize);
    Ok(n as isize)
}

/// `SYS_FUTEX` dispatcher.
pub fn syscall(uaddr: usize, op: u64, val: u64, timeout_ticks: u64) -> SysResult<isize> {
    match op {
        abi::FUTEX_WAIT => wait(uaddr, val as u32, timeout_ticks),
        abi::FUTEX_WAKE => wake(uaddr, val),
        _ => Err(abi::EINVAL),
    }
}

/// Number of waiters on the address (for the self-test; the address is translated to a PA).
pub fn waiters(uaddr: usize) -> usize {
    match proc::resolve_u32(uaddr, false) {
        Ok(key) => with(|t| t.find(key).map(|i| t.slots[i].q.len()).unwrap_or(0)),
        Err(_) => 0,
    }
}

/// Remove an exited thread from all futex queues so that when a
/// tid is reused, a wakeup does not go to an unrelated thread.
pub fn thread_exit(tid: usize) {
    with(|t| {
        for i in 0..t.slots.len() {
            if t.slots[i].used {
                t.slots[i].q.remove(tid);
                t.clear_if_empty(i);
            }
        }
    });
}

