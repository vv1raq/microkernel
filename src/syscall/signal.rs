//! Signal delivery to user processes.
//!
//! The handler runs on the normal user stack. Before the call the kernel saves
//! the full `TrapFrame` into a `SignalFrame` on the stack and puts the
//! `sigreturn` trampoline address in `x30`; the handler can then either exit the
//! process or return — `SYS_SIGRETURN` restores the original context and
//! retries/resumes the interrupted instruction.
//!
//! `SIG_DFL` terminates the process with status `128 + signum`, which the parent
//! then receives via `wait`.
use super::abi;
use super::proc;
use crate::arch::aarch64::exceptions::TrapFrame;
use crate::config;
use crate::sched;

/// Fixed trampoline VA; below `USER_CODE_BASE`, so it does not conflict
/// with the loaded EL0 image.
pub const RESTORER_VA: usize = config::USER_VA_BASE + 0x8000;

/// `mov x8, #SYS_SIGRETURN (131); svc #0; brk #0`.
pub const RESTORER_CODE: &[u8] = &[
    0x68, 0x10, 0x80, 0xd2, // mov x8, #131
    0x01, 0x00, 0x00, 0xd4, // svc #0
    0x00, 0x00, 0x20, 0xd4, // brk #0
];

const SIGFRAME_MAGIC: u64 = 0x5349_4746_5241_4d45; // "SIGFRAME"

/// SPSR condition flags N, Z, C, V (bits 31:28): the only SPSR bits that may be
/// taken from a user-supplied signal frame.
const SPSR_NZCV: u64 = 0xf << 28;

#[repr(C)]
#[derive(Clone, Copy)]
struct SignalFrame {
    x: [u64; 31],
    sp_el0: u64,
    elr: u64,
    spsr: u64,
    esr: u64,
    far: u64,
    magic: u64,
}

impl SignalFrame {
    fn from_trap(f: &TrapFrame) -> Self {
        Self {
            x: f.x,
            sp_el0: f.sp_el0,
            elr: f.elr,
            spsr: f.spsr,
            esr: f.esr,
            far: f.far,
            magic: SIGFRAME_MAGIC,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self as *const Self as *const u8, core::mem::size_of::<Self>()) }
    }
}

/// Terminate the process the way `SIG_DFL` does (status `128 + sig`).
fn kill_by_signal(pid: u16, sig: u32) -> ! {
    let status = 128 + sig as i64;
    let _ = proc::set_exit_status(pid, status);
    crate::sched::exit_current(status)
}

/// Deliver a signal. Returns `false` only if the generic exception handler is
/// needed (the fault did not come from a user process). Everything that is the
/// user's own doing — no handler, a bad handler address, a bad stack — kills
/// the process; it must never fall through to the kernel's fatal exception
/// path, which halts the whole machine. Does not return in those cases.
pub fn deliver(frame: &mut TrapFrame, sig: u32, code: i64) -> bool {
    let Some(pid) = proc::current() else {
        return false;
    };
    let handler = match proc::with(pid, |p| p.signal_handler(sig)) {
        Ok(h) => h,
        // The process is already gone (e.g. a race with another thread exiting).
        Err(_) => crate::sched::exit_current(128 + sig as i64),
    };

    // A synchronous fault cannot be ignored: the instruction would retry and
    // fault again, so SIG_IGN is equivalent to SIG_DFL. A handler outside the
    // user window can only fault again at EL0 — treat it as no handler.
    let user = config::USER_VA_BASE..config::USER_VA_END;
    if handler == 0 || handler == abi::SIG_IGN as usize || !user.contains(&handler) {
        kill_by_signal(pid, sig);
    }

    // `sp_el0` is user-controlled: 0, or just above the window start, would put
    // the frame below USER_VA_BASE. (Above the window the write below fails.)
    let sp = (frame.sp_el0 as usize)
        .saturating_sub(core::mem::size_of::<SignalFrame>())
        & !0xf;
    if sp < config::USER_VA_BASE {
        kill_by_signal(pid, sig);
    }
    let sf = SignalFrame::from_trap(frame);
    let restorer = match proc::with_sys(pid, |p| -> super::SysResult<usize> {
        let r = p.ensure_sigrestorer()?;
        p.write_user_checked(sp, sf.as_bytes())?;
        Ok(r)
    }) {
        Ok(v) => v,
        Err(e) => {
            crate::kprintln!("signal {}: cannot build frame for pid {} (errno {})", sig, pid, e);
            kill_by_signal(pid, sig);
        }
    };

    // Handler arguments: signum, fault address, code (si_code).
    frame.sp_el0 = sp as u64;
    frame.x[0] = sig as u64;
    frame.x[1] = frame.far;
    frame.x[2] = code as u64;
    frame.x[30] = restorer as u64;
    frame.elr = handler as u64;
    // The handler runs in EL0; SPSR is already EL0t, IRQs are enabled.
    frame.spsr &= !0xf;
    true
}

/// `SYS_SIGRETURN`: restore the frame saved by `deliver`.
pub fn sigreturn(frame: &mut TrapFrame) {
    let Some(pid) = proc::current() else {
        return;
    };
    let sp = frame.sp_el0 as usize;
    let mut sf = SignalFrame {
        x: [0; 31],
        sp_el0: 0,
        elr: 0,
        spsr: 0,
        esr: 0,
        far: 0,
        magic: 0,
    };
    let bytes = unsafe {
        core::slice::from_raw_parts_mut(
            &mut sf as *mut SignalFrame as *mut u8,
            core::mem::size_of::<SignalFrame>(),
        )
    };
    // The frame lives in user memory, so everything in it is attacker-controlled
    // (the magic is a public constant). Never let it decide the privilege level
    // or point the CPU at kernel addresses: an `spsr` with M=EL1h and a kernel
    // `elr` would make the `eret` in vectors.S enter EL1 with arbitrary state.
    let read_ok = proc::with_sys(pid, |p| p.read_user_checked(sp, bytes)).is_ok();
    let user = config::USER_VA_BASE as u64..=config::USER_VA_END as u64;
    let valid = read_ok
        && sf.magic == SIGFRAME_MAGIC
        && user.contains(&sf.elr)
        && user.contains(&sf.sp_el0);
    if !valid {
        // Corrupted frame: terminate the process instead of returning into garbage.
        let status = 128 + abi::SIGSEGV as i64;
        let _ = proc::set_exit_status(pid, status);
        sched::exit_current(status);
    }
    frame.x = sf.x;
    frame.sp_el0 = sf.sp_el0;
    frame.elr = sf.elr;
    // Only the condition flags come from the frame. EL, DAIF and all other
    // bits stay as the hardware set them for this EL0 `svc` (EL0t, IRQs on).
    frame.spsr = (frame.spsr & !SPSR_NZCV) | (sf.spsr & SPSR_NZCV);
    // esr/far are kernel-owned trap state and are not restored from user data.
    // Successful return: x0 is restored from the saved frame.
}

/// Signal code for a synchronous exception (EC from ESR_EL1).
pub fn signal_for_ec(ec: u64) -> u32 {
    match ec {
        0x3c => abi::SIGTRAP,                 // BRK
        0x22 | 0x26 => abi::SIGBUS,           // PC/SP alignment
        0x2c | 0x2e => abi::SIGFPE,           // FP/SIMD
        0x1e => abi::SIGILL,                  // illegal execution state
        _ => abi::SIGSEGV,
    }
}

/// Map the trampoline ahead of time (e.g. for a test process).
pub fn install_restorer(pid: u16) -> super::SysResult<usize> {
    proc::with_sys(pid, |p| p.ensure_sigrestorer())
}
