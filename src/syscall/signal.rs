//! Доставка сигналов пользовательским процессам.
//!
//! Обработчик вызывается на обычном пользовательском стеке. Перед вызовом
//! ядро сохраняет полный `TrapFrame` в `SignalFrame` на стеке, кладёт в `x30`
//! адрес трамплина `sigreturn`, после чего обработчик может либо завершить
//! процесс, либо вернуться — `SYS_SIGRETURN` восстановит исходный контекст и
//! повторит/продолжит прерванную инструкцию.
//!
//! `SIG_DFL` завершает процесс со статусом `128 + signum`, который затем
//! получает родитель через `wait`.
use super::abi;
use super::proc;
use crate::arch::aarch64::exceptions::TrapFrame;
use crate::config;
use crate::sched;

/// Фиксированный VA трамплина; ниже `USER_CODE_BASE`, поэтому не конфликтует
/// с загруженным EL0-образом.
pub const RESTORER_VA: usize = config::USER_VA_BASE + 0x8000;

/// `mov x8, #SYS_SIGRETURN (131); svc #0; brk #0`.
pub const RESTORER_CODE: &[u8] = &[
    0x68, 0x10, 0x80, 0xd2, // mov x8, #131
    0x01, 0x00, 0x00, 0xd4, // svc #0
    0x00, 0x00, 0x20, 0xd4, // brk #0
];

const SIGFRAME_MAGIC: u64 = 0x5349_4746_5241_4d45; // "SIGFRAME"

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

/// Доставить сигнал. Возвращает `false`, если обработать его нельзя и нужен
/// общий обработчик исключения. При `SIG_DFL` не возвращается.
pub fn deliver(frame: &mut TrapFrame, sig: u32, code: i64) -> bool {
    let Some(pid) = proc::current() else {
        return false;
    };
    let handler = match proc::with(pid, |p| p.signal_handler(sig)) {
        Ok(h) => h,
        Err(_) => return false,
    };

    if handler == 0 || handler == abi::SIG_IGN as usize {
        // Игнорировать синхронный fault нельзя: инструкция повторится и
        // снова упадёт. SIG_IGN для page fault эквивалентен SIG_DFL.
        let status = 128 + sig as i64;
        let _ = proc::set_exit_status(pid, status);
        crate::sched::exit_current(status);
    }

    let sp = (frame.sp_el0 as usize)
        .saturating_sub(core::mem::size_of::<SignalFrame>())
        & !0xf;
    if sp < config::USER_VA_BASE {
        return false;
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
            let status = 128 + sig as i64;
            let _ = proc::set_exit_status(pid, status);
            crate::sched::exit_current(status);
        }
    };

    // Аргументы обработчика: signum, fault address, код (si_code).
    frame.sp_el0 = sp as u64;
    frame.x[0] = sig as u64;
    frame.x[1] = frame.far;
    frame.x[2] = code as u64;
    frame.x[30] = restorer as u64;
    frame.elr = handler as u64;
    // Обработчик исполняется в EL0; SPSR уже EL0t, IRQ разрешены.
    frame.spsr &= !0xf;
    true
}

/// `SYS_SIGRETURN`: восстановить кадр, сохранённый `deliver`.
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
    if proc::with_sys(pid, |p| p.read_user_checked(sp, bytes)).is_err() || sf.magic != SIGFRAME_MAGIC {
        // Испорченный кадр: завершаем процесс, а не возвращаемся в мусор.
        let status = 128 + abi::SIGSEGV as i64;
        let _ = proc::set_exit_status(pid, status);
        sched::exit_current(status);
    }
    frame.x = sf.x;
    frame.sp_el0 = sf.sp_el0;
    frame.elr = sf.elr;
    frame.spsr = sf.spsr;
    frame.esr = sf.esr;
    frame.far = sf.far;
    // Успешный возврат: x0 восстанавливается из сохранённого кадра.
}

/// Код сигнала для синхронного исключения (EC из ESR_EL1).
pub fn signal_for_ec(ec: u64) -> u32 {
    match ec {
        0x3c => abi::SIGTRAP,                 // BRK
        0x22 | 0x26 => abi::SIGBUS,           // PC/SP alignment
        0x2c | 0x2e => abi::SIGFPE,           // FP/SIMD
        0x1e => abi::SIGILL,                  // illegal execution state
        _ => abi::SIGSEGV,
    }
}

/// Замапить трамплин заранее (например, для тестового процесса).
pub fn install_restorer(pid: u16) -> super::SysResult<usize> {
    proc::with_sys(pid, |p| p.ensure_sigrestorer())
}
