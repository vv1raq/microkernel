//! Обработка синхронных исключений из EL0.
//!
//! Demand paging: если адрес попадает в VMA процесса, страница создаётся и
//! инструкция повторяется. Любая другая ошибка (нет VMA, нет прав) убивает
//! только текущий поток/процесс — ядро продолжает работу.
use super::{abi, proc, signal};
use crate::arch::aarch64::exceptions::TrapFrame;

const EC_INSN_ABORT_LOWER: u64 = 0x20;
const EC_DATA_ABORT_LOWER: u64 = 0x24;
const EC_BRK: u64 = 0x3c;

/// `true` — исключение обработано и кадр можно восстановить (eret повторит
/// инструкцию или запустит обработчик сигнала). `false` — это не
/// пользовательское исключение, нужен общий обработчик.
pub fn handle(frame: &mut TrapFrame, vector: u64) -> bool {
    // Вектор 8 — синхронное исключение из Lower EL (AArch64).
    if vector != 8 {
        return false;
    }
    let ec = (frame.esr >> 26) & 0x3f;
    let (write, exec) = match ec {
        EC_DATA_ABORT_LOWER => (((frame.esr >> 6) & 1) != 0, false),
        EC_INSN_ABORT_LOWER => (false, true),
        _ => {
            // BRK, нелегальная инструкция, alignment fault: доставить сигнал,
            // если процесс установил обработчик. Иначе — SIG_DFL (kill).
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
            // Page fault не обслужен: SIGSEGV в обработчик или kill (128+11).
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
            // Процесс уже исчез (например, гонка с выходом другого потока).
            crate::kprintln!("user fault: pid {} va {:#x} -> exit (errno {})", pid, far, e);
            crate::sched::exit_current(139)
        }
    }
}

/// Используется тестами: код сигнала для BRK.
pub const BRK: u64 = EC_BRK;

