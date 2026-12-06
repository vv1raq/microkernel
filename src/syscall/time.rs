//! Время: `clock_gettime` и `nanosleep`.
//!
//! Источник времени — ARM Generic Timer (CNTPCT). Частота (CNTFRQ) задаёт
//! перевод счётчика в наносекунды. `clock_gettime(CLOCK_MONOTONIC)` отдаёт
//! время с момента старта ядра; `nanosleep` блокирует поток до истечения
//! срока с точностью тика планировщика.
use super::{abi, proc, SysResult};
use crate::drivers::timer;
use crate::sched;

/// `struct timespec` — как в Linux/AArch64: `{ i64 tv_sec; i64 tv_nsec; }`.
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
    // Разбираем без `transmute` (структура — просто два i64).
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
/// Поддерживаются CLOCK_REALTIME (0), CLOCK_MONOTONIC (1),
/// CLOCK_MONOTONIC_RAW (4) и CLOCK_BOOTTIME (7). Все они отдают время
/// с момента старта (RTC в системе нет).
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
/// Блокирует текущий поток на `tv_sec * 1e9 + tv_nsec` наносекунд.
/// Сон реализован через тики планировщика, поэтому фактическое время
/// округляется вверх до тика. `rem_va` (если не 0) получает остаток —
/// всегда ноль, так как сон не прерывается сигналом.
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

    // Сон не прерывается: остаток всегда ноль.
    write_timespec(pid, rem_va, Timespec::default())?;
    Ok(0)
}

/// Для самотеста: текущее монотонное время в наносекундах.
pub fn mono_ns() -> u128 {
    timer::uptime_ns()
}

/// Для самотеста: период тика в наносекундах.
pub fn tick_ns() -> u64 {
    timer::tick_ns()
}

// Защита от случайного изменения ABI: timespec должен занимать 16 байт.
const _: () = assert!(TS_SIZE == 16);
