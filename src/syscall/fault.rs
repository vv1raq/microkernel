//! Handling of synchronous exceptions from EL0.
//!
//! Demand paging: if the address falls inside a process VMA, the page is created
//! and the instruction is retried. Any other fault (no VMA, no permission) kills
//! only the current thread/process — the kernel keeps running.
use super::{abi, proc, signal};
use crate::arch::aarch64::exceptions::TrapFrame;

const EC_INSN_ABORT_LOWER: u64 = 0x20;
const EC_DATA_ABORT_LOWER: u64 = 0x24;
const EC_BRK: u64 = 0x3c;

/// `true` — the exception was handled and the frame can be restored (eret will
/// retry the instruction or start the signal handler). `false` — this is not a
/// user exception, the generic handler is needed.
pub fn handle(frame: &mut TrapFrame, vector: u64) -> bool {
    // Vector 8 — synchronous exception from Lower EL (AArch64).
    if vector != 8 {
        return false;
    }
    let ec = (frame.esr >> 26) & 0x3f;
    let (write, exec) = match ec {
        EC_DATA_ABORT_LOWER => (((frame.esr >> 6) & 1) != 0, false),
        EC_INSN_ABORT_LOWER => (false, true),
        _ => {
            // BRK, illegal instruction, alignment fault: deliver a signal
            // if the process installed a handler. Otherwise — SIG_DFL (kill).
            let Some(pid) = proc::current() else {
                return false;
            };
            let sig = signal::signal_for_ec(ec);
            let _ = pid;
            return signal::deliver(frame, sig, 1);
        }
    };
    let Some(pid) = proc::current() else {
        return false;
    };
    let far = frame.far as usize;
    match proc::with(pid, |p| p.handle_user_fault(far, write, exec)) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            // Page fault not serviced: SIGSEGV to the handler or kill (128+11).
            crate::kprintln!(
                "user fault: pid {} va {:#x} ec {:#x} (errno {})",
                pid,
                far,
                ec,
                e
            );
            signal::deliver(frame, abi::SIGSEGV, 1)
        }
        Err(e) => {
            // The process is already gone (e.g. a race with another thread exiting).
            crate::kprintln!("user fault: pid {} va {:#x} -> exit (errno {})", pid, far, e);
            crate::sched::exit_current(139)
        }
    }
}

/// Used by tests: signal code for BRK.
pub const BRK: u64 = EC_BRK;

