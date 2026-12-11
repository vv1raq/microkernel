//! Self-test of the syscall layer: `svc`, shm and futex.
//!
//! Runs in a kernel thread after stage 4. Every call goes through a real
//! `svc #0` (vector 4, Current EL SPx), so both the ABI and the
//! save/restore of the frame are exercised.
use super::{abi, futex, invoke, proc};
use crate::cap::object;
use crate::config::{self, PAGE_SIZE};
use crate::kprintln;
use crate::mm::aspace::{PROT_READ, PROT_WRITE};
use crate::mm::pmm;
use crate::sched;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicUsize, Ordering};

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

static WAITER_PID: AtomicU16 = AtomicU16::new(proc::NO_PROC);
static WAITER_VA: AtomicUsize = AtomicUsize::new(0);
static WAITER_EXPECTED: AtomicUsize = AtomicUsize::new(0);
static WAITER_READY: AtomicBool = AtomicBool::new(false);
static WAITER_DONE: AtomicBool = AtomicBool::new(false);
static WAITER_RESULT: AtomicI32 = AtomicI32::new(i32::MIN);

extern "C" fn futex_waiter(_: usize) {
    let pid = WAITER_PID.load(Ordering::Acquire);
    if proc::bind_current(pid).is_err() {
        WAITER_RESULT.store(-(abi::ESRCH as i32), Ordering::Release);
        WAITER_DONE.store(true, Ordering::Release);
        return;
    }
    let va = WAITER_VA.load(Ordering::Acquire);
    let expected = WAITER_EXPECTED.load(Ordering::Acquire);
    WAITER_READY.store(true, Ordering::Release);
    let r = invoke(
        abi::SYS_FUTEX,
        [va as u64, abi::FUTEX_WAIT, expected as u64, 0, 0, 0],
    );
    WAITER_RESULT.store(r as i32, Ordering::Release);
    WAITER_DONE.store(true, Ordering::Release);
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

fn peer_write(pid: u16, va: usize, value: u32) -> bool {
    matches!(proc::with(pid, |p| p.write_u32(va, value)), Ok(Ok(())))
}

fn peer_read(pid: u16, va: usize) -> Option<u32> {
    proc::with(pid, |p| p.read_u32(va))
        .ok()
        .and_then(|r| r.ok())
}

fn peer_translate(pid: u16, va: usize) -> Option<usize> {
    proc::with(pid, |p| p.translate(va)).ok().flatten()
}

pub fn run() -> bool {
    let mut ok = true;
    kprintln!("syscall (svc) / shm / futex selftest:");
    let (_, free0) = pmm::stats();
    let objs0 = object::live_count();

    let pid = match proc::create() {
        Ok(p) => p,
        Err(e) => {
            kprintln!("  [FAIL] create process (errno {})", e);
            return false;
        }
    };
    check!(
        ok,
        proc::bind_current(pid).is_ok(),
        "bind current thread to process"
    );

    // ---- framebuffer ABI ----
    check!(
        ok,
        invoke(
            abi::SYS_FB_INFO,
            [u32::MAX as u64, 0, 0, 0, 0, 0]
        ) == -abi::EBADF,
        "svc: fb_info rejects an invalid handle"
    );
    check!(
        ok,
        invoke(
            abi::SYS_FB_MAP,
            [
                u32::MAX as u64,
                0,
                (PROT_READ | PROT_WRITE) as u64,
                0,
                0,
                0,
            ]
        ) == -abi::EBADF,
        "svc: fb_map rejects an invalid handle"
    );
    if crate::fb::info().is_none() {
        check!(
            ok,
            invoke(abi::SYS_FB_CREATE, [0, 0, 0, 0, 0, 0]) == -abi::ENODEV,
            "svc: fb_create without a DTB framebuffer returns ENODEV"
        );
    }

    // ---- shm via SVC ----
    check!(
        ok,
        invoke(abi::SYS_SHM_CREATE, [0, 0, 0, 0, 0, 0]) == -abi::EINVAL,
        "svc: shm_create(0 pages) rejected"
    );
    let h = invoke(abi::SYS_SHM_CREATE, [2, 0, 0, 0, 0, 0]);
    check!(ok, h >= 0, "svc: shm_create(2 pages)");
    let handle = if h >= 0 { h as u32 } else { 0 };

    let va1 = if h >= 0 {
        invoke(
            abi::SYS_SHM_MAP,
            [handle as u64, 0, (PROT_READ | PROT_WRITE) as u64, 0, 0, 0],
        )
    } else {
        -1
    };
    check!(
        ok,
        va1 >= config::USER_MMAP_BASE as isize,
        "svc: shm_map chooses an address in the mmap window"
    );
    let va1u = if va1 >= 0 { va1 as usize } else { 0 };

    let va2 = if va1 >= 0 {
        invoke(
            abi::SYS_SHM_MAP,
            [
                handle as u64,
                (va1u + 2 * PAGE_SIZE) as u64,
                (PROT_READ | PROT_WRITE) as u64,
                0,
                0,
                0,
            ],
        )
    } else {
        -1
    };
    check!(
        ok,
        va2 == (va1u + 2 * PAGE_SIZE) as isize,
        "svc: second mapping of the same region at an explicit VA"
    );
    let va2u = if va2 >= 0 { va2 as usize } else { 0 };

    if va1 >= 0 && va2 >= 0 {
        let pa1 = peer_translate(pid, va1u);
        let pa2 = peer_translate(pid, va2u);
        check!(
            ok,
            pa1.is_some() && pa1 == pa2,
            "both VAs map the same physical pages"
        );
        check!(
            ok,
            peer_write(pid, va1u, 7) && peer_read(pid, va2u) == Some(7),
            "shm data visible through both mappings"
        );

        // ---- futex: EAGAIN / EINVAL / EFAULT ----
        check!(
            ok,
            invoke(abi::SYS_FUTEX, [va1u as u64, abi::FUTEX_WAIT, 0, 0, 0, 0]) == -abi::EAGAIN,
            "futex_wait with stale expected value returns EAGAIN"
        );
        check!(
            ok,
            invoke(
                abi::SYS_FUTEX,
                [(va1u + 1) as u64, abi::FUTEX_WAIT, 7, 0, 0, 0]
            ) == -abi::EINVAL,
            "unaligned futex address rejected"
        );
        check!(
            ok,
            invoke(
                abi::SYS_FUTEX,
                [0x7fff_0000u64, abi::FUTEX_WAKE, 1, 0, 0, 0]
            ) == -abi::EFAULT,
            "unmapped futex address rejected"
        );

        // ---- futex: blocking wait and wake via another VA ----
        check!(ok, peer_write(pid, va1u, 0), "reset futex word");
        WAITER_PID.store(pid, Ordering::Release);
        WAITER_VA.store(va1u, Ordering::Release);
        WAITER_EXPECTED.store(0, Ordering::Release);
        WAITER_READY.store(false, Ordering::Release);
        WAITER_DONE.store(false, Ordering::Release);
        WAITER_RESULT.store(i32::MIN, Ordering::Release);

        match sched::spawn("futexwait", futex_waiter, 0, config::DEFAULT_PRIORITY) {
            None => check!(ok, false, "spawn futex waiter"),
            Some(tid) => {
                let mut registered = false;
                let end = sched::ticks() + 200;
                while sched::ticks() < end {
                    if futex::waiters(va1u) > 0 {
                        registered = true;
                        break;
                    }
                    if sched::thread_state(tid) == sched::State::Zombie {
                        break;
                    }
                    sched::sleep_ticks(1);
                }
                check!(
                    ok,
                    registered && WAITER_READY.load(Ordering::Acquire),
                    "waiter is blocked in the futex queue"
                );

                // Change the word through the SECOND mapping and wake on it:
                // the futex key is the physical address, so it is the same word.
                check!(
                    ok,
                    peer_write(pid, va2u, 1),
                    "wake word written via the second VA"
                );
                let woken = invoke(abi::SYS_FUTEX, [va2u as u64, abi::FUTEX_WAKE, 1, 0, 0, 0]);
                check!(
                    ok,
                    woken == 1,
                    "futex_wake through another VA wakes the waiter"
                );
                check!(
                    ok,
                    wait_zombie(tid, 200) && WAITER_DONE.load(Ordering::Acquire),
                    "waiter finished"
                );
                check!(
                    ok,
                    WAITER_RESULT.load(Ordering::Acquire) == 0,
                    "futex_wait returned 0 after wake"
                );
                sched::reap(tid);
            }
        }

        // ---- futex: timeout ----
        check!(ok, peer_write(pid, va1u, 5), "arm futex word for timeout");
        let t0 = sched::ticks();
        let r = invoke(abi::SYS_FUTEX, [va1u as u64, abi::FUTEX_WAIT, 5, 3, 0, 0]);
        let dt = sched::ticks() - t0;
        check!(
            ok,
            r == -abi::ETIMEDOUT && dt >= 3,
            "futex_wait times out after the requested number of ticks"
        );
        check!(
            ok,
            invoke(abi::SYS_FUTEX, [va1u as u64, abi::FUTEX_WAKE, 1, 0, 0, 0]) == 0,
            "futex_wake with no waiters returns 0"
        );
    }

    // ---- unmap / close ----
    if va2 >= 0 {
        check!(
            ok,
            invoke(abi::SYS_SHM_UNMAP, [va2u as u64, 0, 0, 0, 0, 0]) == 0
                && peer_translate(pid, va2u).is_none(),
            "svc: shm_unmap(va2)"
        );
    }
    if va1 >= 0 {
        check!(
            ok,
            invoke(abi::SYS_SHM_UNMAP, [va1u as u64, 0, 0, 0, 0, 0]) == 0
                && peer_translate(pid, va1u).is_none(),
            "svc: shm_unmap(va1)"
        );
    }
    if h >= 0 {
        check!(
            ok,
            invoke(abi::SYS_SHM_CLOSE, [handle as u64, 0, 0, 0, 0, 0]) == 0,
            "svc: shm_close"
        );
        check!(
            ok,
            invoke(abi::SYS_SHM_CLOSE, [handle as u64, 0, 0, 0, 0, 0]) == -abi::EBADF,
            "double shm_close rejected"
        );
    }

    check!(ok, proc::unbind_current().is_ok(), "unbind current thread");
    check!(ok, proc::destroy(pid).is_ok(), "destroy process");
    check!(ok, object::live_count() == objs0, "no object leak");
    let (_, free1) = pmm::stats();
    check!(ok, free1 == free0, "no page leak");

    kprintln!(
        "{}",
        if ok {
            "syscall/shm/futex selftest PASSED"
        } else {
            "syscall/shm/futex selftest FAILED"
        }
    );
    ok
}
