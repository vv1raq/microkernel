//! Жизненный цикл процессов и потоков.
//!
//! * `process_create` — новый процесс с копией EL0-образа из памяти родителя;
//! * `thread_create` — первый/очередной поток процесса (общий AddressSpace);
//! * `wait` / `kill` — статус завершения и принудительное завершение потомка;
//! * `getpid` / `gettid` / `exit_group`.
//!
//! Процесс, созданный пользователем, остаётся зомби после выхода последнего
//! потока, пока родитель не заберёт статус через `wait`. Процессы, созданные
//! ядром, освобождаются автоматически.
use super::{abi, proc, SysResult};
use crate::config::{self, PAGE_SIZE, USER_CODE_BASE, USER_STACK_SIZE};
use crate::mm::aspace::{PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::mm::range::align_up;
use crate::sched;

/// `process_create(image_va, image_len) -> pid`.
pub fn process_create(image_va: usize, image_len: usize) -> SysResult<isize> {
    let parent = proc::current().ok_or(abi::ESRCH)?;
    if image_len == 0 || image_len > config::MAX_PROCESS_IMAGE {
        return Err(abi::EINVAL);
    }
    // Проверяем читаемость источника до создания процесса.
    proc::with_sys(parent, |p| p.check_readable(image_va, image_len))?;

    let code_len = align_up(image_len, PAGE_SIZE);
    let child = proc::create_child(parent)?;
    let res = (|| -> SysResult<()> {
        proc::with_sys(child, |p| {
            p.map_anon(USER_CODE_BASE, code_len, PROT_READ | PROT_EXEC)
        })?;

        let mut buf = [0u8; PAGE_SIZE];
        let mut off = 0;
        while off < image_len {
            let n = (image_len - off).min(PAGE_SIZE);
            proc::with_sys(parent, |p| p.read_user_checked(image_va + off, &mut buf[..n]))?;
            // Код отображается RX; запись идёт в обход прав страницы.
            proc::with_sys(child, |p| p.write_user(USER_CODE_BASE + off, &buf[..n]))?;
            off += n;
        }
        let _ = proc::with(child, |p| p.sync_exec(USER_CODE_BASE, image_len));
        Ok(())
    })();

    if let Err(e) = res {
        let _ = proc::destroy(child);
        return Err(e);
    }
    Ok(child as isize)
}

/// `thread_create(pid, entry, arg, stack_top) -> tid`.
/// `entry = 0` — `USER_CODE_BASE`, `stack_top = 0` — выделить новый стек.
pub fn thread_create(pid: u64, entry: u64, arg: u64, stack_top: u64) -> SysResult<isize> {
    if pid >= config::MAX_PROCESSES as u64 {
        return Err(abi::EINVAL);
    }
    let me = proc::current().ok_or(abi::ESRCH)?;
    let target = pid as u16;
    if target != me && !proc::is_child(me, target) {
        return Err(abi::EPERM);
    }
    if !proc::is_alive(target)? {
        return Err(abi::ESRCH);
    }

    let entry = entry as usize;
    let stack = stack_top as usize;
    if entry != 0 && entry & 3 != 0 {
        return Err(abi::EINVAL);
    }

    let (ttbr0, entry, sp, auto_stack) = proc::with_sys(target, |p| {
        let e = if entry == 0 { USER_CODE_BASE } else { entry };
        p.check_exec(e)?;
        let (sp, auto) = if stack == 0 {
            let va = p.map_anon(0, USER_STACK_SIZE, PROT_READ | PROT_WRITE)?;
            // Guard-страница под автоматически выделенным стеком.
            p.create_stack_guard(va)?;
            (va + USER_STACK_SIZE - 16, Some((va, USER_STACK_SIZE)))
        } else {
            if stack & 0xf != 0 {
                return Err(abi::EINVAL);
            }
            p.check_stack(stack)?;
            (stack, None)
        };
        Ok((p.ttbr0(), e, sp, auto))
    })?;

    let Some(tid) = sched::create_user_thread(
        entry,
        sp,
        arg,
        config::DEFAULT_PRIORITY,
        ttbr0,
    ) else {
        if let Some((va, len)) = auto_stack {
            let _ = proc::with_sys(target, |p| p.unmap_range(va, len));
        }
        return Err(abi::ENOMEM);
    };

    if let Err(e) = proc::bind(tid, target) {
        sched::cancel_unstarted(tid);
        if let Some((va, len)) = auto_stack {
            let _ = proc::with_sys(target, |p| p.unmap_range(va, len));
        }
        return Err(e);
    }
    sched::start(tid);
    Ok(tid as isize)
}

/// `wait(pid, status_va, wait) -> pid | 0`.
/// `pid == WAIT_ANY` — любой ребёнок. `wait`: 0=Poll, 1=Forever, >=2=ticks.
pub fn wait(pid: u64, status_va: usize, wait: u64) -> SysResult<isize> {
    let me = proc::current().ok_or(abi::ESRCH)?;
    let target = if pid == abi::WAIT_ANY {
        proc::NO_PROC
    } else {
        if pid >= config::MAX_PROCESSES as u64 {
            return Err(abi::EINVAL);
        }
        pid as u16
    };

    let deadline = if wait >= 2 {
        sched::ticks().saturating_add(wait)
    } else {
        0
    };
    loop {
        if let Some((child, status)) = proc::try_wait(me, target)? {
            if status_va != 0 {
                let bytes = status.to_ne_bytes();
                proc::with_sys(me, |p| p.write_user_checked(status_va, &bytes))?;
            }
            return Ok(child as isize);
        }
        match wait {
            0 => return Ok(0),
            1 => sched::sleep_ticks(1),
            _ => {
                if sched::ticks() >= deadline {
                    return Err(abi::ETIMEDOUT);
                }
                sched::sleep_ticks(1);
            }
        }
    }
}

/// `kill(pid, status) -> 0` (для собственного pid не возвращается).
pub fn kill(pid: u64, status: u64) -> SysResult<isize> {
    if pid >= config::MAX_PROCESSES as u64 {
        return Err(abi::EINVAL);
    }
    let me = proc::current().ok_or(abi::ESRCH)?;
    let target = pid as u16;
    if target != me && !proc::is_child(me, target) {
        return Err(abi::EPERM);
    }
    if target == me {
        exit_group(status as i64);
    }

    proc::set_exit_status(target, status as i64)?;
    proc::signal_threads(target, status as i64, None);
    // Если потоков ещё не было (process_create + kill без thread_create),
    // процесс сразу становится зомби и доступен для wait.
    proc::zombify_if_idle(target)?;
    Ok(0)
}

/// `exit_group(status) -> !` — завершить все потоки текущего процесса.
pub fn exit_group(status: i64) -> ! {
    if let Some(pid) = proc::current() {
        let _ = proc::set_exit_status(pid, status);
        proc::signal_threads(pid, status, Some(sched::current()));
    }
    sched::exit_current(status)
}

/// `getpid() -> pid`.
pub fn getpid() -> SysResult<isize> {
    proc::current().map(|p| p as isize).ok_or(abi::ESRCH)
}

/// `gettid() -> tid`.
pub fn gettid() -> SysResult<isize> {
    let tid = sched::current();
    if tid >= config::MAX_THREADS {
        return Err(abi::ESRCH);
    }
    Ok(tid as isize)
}
