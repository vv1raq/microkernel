//! Первый пользовательский процесс (этап 6).
//!
//! Образ — маленький позиционно-независимый EL0-код из `init.S`. Загрузчик
//! создаёт процесс, отображает код (RX) и стек (RW) как анонимную память,
//! копирует образ через `write_user` и запускает поток, который делает eret
//! в EL0. Страницы кода и стека создаются по page fault.
pub mod selftest;

use crate::config;
use crate::mm::aspace::{PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::mm::range::align_up;
use crate::sched;
use crate::syscall::{abi, proc, SysResult};
use core::ptr::addr_of;

core::arch::global_asm!(include_str!("init.S"));

extern "C" {
    static __user_init_start: u8;
    static __user_init_end: u8;
}

fn image() -> &'static [u8] {
    unsafe {
        let start = addr_of!(__user_init_start) as *const u8;
        let end = addr_of!(__user_init_end) as *const u8;
        core::slice::from_raw_parts(start, end as usize - start as usize)
    }
}

/// Создать и запустить EL0-процесс. `mode` попадает в x0 при входе.
pub fn spawn(mode: u64) -> Result<(u16, sched::Tid), isize> {
    let pid = proc::create()?;
    match spawn_in(pid, mode) {
        Ok(tid) => Ok((pid, tid)),
        Err(e) => {
            let _ = proc::destroy(pid);
            Err(e)
        }
    }
}

fn spawn_in(pid: u16, mode: u64) -> Result<sched::Tid, isize> {
    let code = image();
    if code.is_empty() {
        return Err(abi::EINVAL);
    }
    let code_len = align_up(code.len(), config::PAGE_SIZE);
    let code_va = config::USER_CODE_BASE;
    let stack_va = config::USER_STACK_TOP - config::USER_STACK_SIZE;

    let ttbr0 = proc::with(pid, |p| -> SysResult<u64> {
        p.map_anon(code_va, code_len, PROT_READ | PROT_EXEC)?;
        p.map_anon(stack_va, config::USER_STACK_SIZE, PROT_READ | PROT_WRITE)?;
        // Guard-страница под стеком: переполнение стека упирается в неё,
        // а не в чужую память.
        p.create_stack_guard(stack_va)?;
        p.write_user(code_va, code)?;
        p.sync_exec(code_va, code.len());
        Ok(p.ttbr0())
    })??;

    let user_sp = config::USER_STACK_TOP - 16;
    let tid = sched::create_user_thread(
        code_va,
        user_sp,
        mode,
        config::DEFAULT_PRIORITY,
        ttbr0,
    )
    .ok_or(abi::ENOMEM)?;

    if let Err(e) = proc::bind(tid, pid) {
        sched::cancel_unstarted(tid);
        return Err(e);
    }
    sched::start(tid);
    Ok(tid)
}
