//! Обработка синхронных исключений из EL0.
//!
//! Demand paging: если адрес попадает в VMA процесса, страница создаётся и
//! инструкция повторяется. Любая другая ошибка (нет VMA, нет прав) убивает
//! только текущий поток/процесс — ядро продолжает работу.
use super::proc;
use crate::arch::aarch64::exceptions::TrapFrame;

const EC_DATA_ABORT_LOWER: u64 = 0x24;
const EC_INSN_ABORT_LOWER: u64 = 0x20;

/// `true` — исключение обработано и кадр можно восстановить (eret повторит
/// инструкцию). `false` — это не пользовательский fault, нужен общий обработчик.
pub fn handle(frame: &TrapFrame, vector: u64) -> bool {
    // Вектор 8 — синхронное исключение из Lower EL (AArch64).
    if vector != 8 {
        return false;
    }
    let ec = (frame.esr >> 26) & 0x3f;
    let (write, exec) = match ec {
        EC_DATA_ABORT_LOWER => (((frame.esr >> 6) & 1) != 0, false),
        EC_INSN_ABORT_LOWER => (false, true),
        _ => return false,
    };
    let Some(pid) = proc::current() else {
        return false;
    };
    let far = frame.far as usize;
    match proc::with(pid, |p| p.handle_user_fault(far, write, exec)) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            // SIGSEGV: 128 + 11. Уничтожаем поток; процесс исчезнет, если он
            // последний (см. `proc::on_thread_exit`).
            crate::kprintln!(
                "user fault: pid {} va {:#x} ec {:#x} -> kill (errno {})",
                pid,
                far,
                ec,
                e
            );
            crate::sched::exit_current(139)
        }
        Err(e) => {
            // Процесс уже исчез (например, гонка с выходом другого потока).
            crate::kprintln!("user fault: pid {} va {:#x} -> exit (errno {})", pid, far, e);
            crate::sched::exit_current(139)
        }
    }
}
