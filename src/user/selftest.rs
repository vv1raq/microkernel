//! EL0 self-test: launch the user image, demand paging, mmap, shm,
//! futex, exit, and process destruction on page fault.
use super::spawn;
use crate::cap::object;
use crate::kprintln;
use crate::mm::pmm;
use crate::sched;
use crate::syscall::proc;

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

pub fn run() -> bool {
    let mut ok = true;
    kprintln!("EL0 (user mode) selftest:");
    let (_, free0) = pmm::stats();
    let objs0 = object::live_count();

    // ---- normal run: stack, mmap, shm, futex, exit(0) ----
    match spawn(0) {
        Ok((pid, tid)) => {
            let code = sched::join(tid, 500);
            check!(ok, code == Some(0), "EL0 program exited with code 0");
            check!(
                ok,
                proc::with(pid, |_| ()).is_err(),
                "process destroyed after last thread exits"
            );
            sched::reap(tid);
        }
        Err(e) => {
            kprintln!("  [FAIL] spawn EL0 process (errno {})", e);
            ok = false;
        }
    }

    // ---- access to unmapped VA: only the process must die ----
    match spawn(1) {
        Ok((pid, tid)) => {
            let code = sched::join(tid, 500);
            check!(
                ok,
                code == Some(139),
                "unmapped user access kills the process (SIGSEGV)"
            );
            check!(
                ok,
                proc::with(pid, |_| ()).is_err(),
                "faulted process destroyed"
            );
            sched::reap(tid);
        }
        Err(e) => {
            kprintln!("  [FAIL] spawn faulting EL0 process (errno {})", e);
            ok = false;
        }
    }

    // ---- SIGSEGV is delivered to the handler (exit code 42) ----
    match spawn(8) {
        Ok((pid, tid)) => {
            let code = sched::join(tid, 500);
            check!(ok, code == Some(42), "SIGSEGV delivered to user handler");
            check!(ok, proc::with(pid, |_| ()).is_err(), "signalled process reaped");
            sched::reap(tid);
        }
        Err(e) => {
            kprintln!("  [FAIL] spawn signalled EL0 process (errno {})", e);
            ok = false;
        }
    }

    let (_, free1) = pmm::stats();
    check!(ok, free1 == free0, "no page leak after EL0 tests");
    check!(ok, object::live_count() == objs0, "no object leak after EL0 tests");

    kprintln!(
        "{}",
        if ok {
            "EL0 selftest PASSED"
        } else {
            "EL0 selftest FAILED"
        }
    );
    ok
}
