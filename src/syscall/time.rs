//! Time: `clock_gettime` and `nanosleep`.
//!
//! The time source is the ARM Generic Timer (CNTPCT). The frequency (CNTFRQ)
//! defines the counter-to-nanoseconds conversion. `clock_gettime(CLOCK_MONOTONIC)`
//! returns time since kernel start; `nanosleep` blocks the thread until the
//! deadline with scheduler-tick accuracy.
use super::{abi, proc, SysResult};
use crate::drivers::timer;
use crate::sched;

/// `struct timespec` — as in Linux/AArch64: `{ i64 tv_sec; i64 tv_nsec; }`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

const TS_SIZE: usize = core::mem::size_of::<Timespec>();

fn ts_from_ns(ns: u128) -> Timespec {
    let sec = (ns / 1_000_000_000) as i64;
    let nsec = (ns % 1_000_000_000) as i64;
    Timespec { sec, nsec }
}

fn read_timespec(pid: u16, va: usize) -> SysResult<Timespec> {
    if va == 0 {
        return Err(abi::EFAULT);
    }
    let mut buf = [0u8; TS_SIZE];
    proc::with_sys(pid, |p| p.read_user_checked(va, &mut buf))?;
    // Parse without `transmute` (the struct is just two i64s).
    let sec = i64::from_ne_bytes(buf[0..8].try_into().unwrap());
    let nsec = i64::from_ne_bytes(buf[8..16].try_into().unwrap());
    Ok(Timespec { sec, nsec })
}

fn write_timespec(pid: u16, va: usize, ts: Timespec) -> SysResult<()> {
    if va == 0 {
        return Ok(());
    }
    let mut buf = [0u8; TS_SIZE];
    buf[0..8].copy_from_slice(&ts.sec.to_ne_bytes());
    buf[8..16].copy_from_slice(&ts.nsec.to_ne_bytes());
    proc::with_sys(pid, |p| p.write_user_checked(va, &buf))
}

/// `clock_gettime(clockid, ts_va) -> 0`.
///
/// Supports CLOCK_REALTIME (0), CLOCK_MONOTONIC (1),
/// CLOCK_MONOTONIC_RAW (4) and CLOCK_BOOTTIME (7). All of them report time
/// since boot (the system has no RTC).
pub fn clock_gettime(clockid: u64, ts_va: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    match clockid {
        abi::CLOCK_REALTIME
        | abi::CLOCK_MONOTONIC
        | abi::CLOCK_MONOTONIC_RAW
        | abi::CLOCK_BOOTTIME => {}
        _ => return Err(abi::EINVAL),
    }
    let ts = ts_from_ns(timer::uptime_ns());
    write_timespec(pid, ts_va, ts)?;
    Ok(0)
}

/// `nanosleep(req_va, rem_va) -> 0`.
///
/// Blocks the current thread for `tv_sec * 1e9 + tv_nsec` nanoseconds.
/// Sleep is implemented via scheduler ticks, so the actual time
/// is rounded up to a tick. `rem_va` (if non-zero) receives the remainder —
/// always zero, since sleep is not interrupted by a signal.
pub fn nanosleep(req_va: usize, rem_va: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let req = read_timespec(pid, req_va)?;
    if req.sec < 0 || req.nsec < 0 || req.nsec >= 1_000_000_000 {
        return Err(abi::EINVAL);
    }

    let ns = req.sec as u128 * 1_000_000_000 + req.nsec as u128;
    if ns > 0 {
        let tick = timer::tick_ns().max(1) as u128;
        let ticks = ns.div_ceil(tick).min(u64::MAX as u128) as u64;
        sched::sleep_ticks(ticks.max(1));
    }

    // Sleep is not interrupted: the remainder is always zero.
    write_timespec(pid, rem_va, Timespec::default())?;
    Ok(0)
}

/// For the self-test: current monotonic time in nanoseconds.
pub fn mono_ns() -> u128 {
    timer::uptime_ns()
}

/// For the self-test: tick period in nanoseconds.
pub fn tick_ns() -> u64 {
    timer::tick_ns()
}

// Guard against accidental ABI changes: timespec must be 16 bytes.
const _: () = assert!(TS_SIZE == 16);
