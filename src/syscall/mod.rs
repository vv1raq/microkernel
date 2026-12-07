//! Системные вызовы, shm, futex и жизненный цикл процессов.
//!
//! * `abi`    — номера вызовов, errno и соглашение о регистрах.
//! * `proc`   — таблица процессов (CSpace + AddressSpace + отображения shm),
//!   привязка потоков к процессу.
//! * `lifecycle` — process_create/thread_create/wait/kill/getpid/gettid и
//!   exit_group: родитель, зомби и код возврата процесса.
//! * `shm`    — shared memory через capability: create/map/unmap/close.
//! * `futex`  — ожидание/пробуждение на 32-битном слове. Ключ таблицы —
//!   ФИЗИЧЕСКИЙ адрес слова, поэтому один и тот же shm-регион, отображённый
//!   в разные адресные пространства (или по разным VA), синхронизируется.
//!
//! Точка входа для железа — `svc_dispatch`: векторы 4 (Current EL, SPx) и
//! 8 (Lower EL, AArch64) синхронных исключений вызывают её из `vectors.S`.
//! Если исключение не SVC (page fault и т.п.), управление уходит в общий
//! обработчик и ядро останавливается — обработка пользовательских fault'ов
//! появится вместе с загрузчиком EL0-процессов.
#![allow(dead_code)]

pub mod abi;
pub mod cap;
pub mod device;
pub mod fault;
pub mod futex;
pub mod input;
pub mod lifecycle;
pub mod proc;
pub mod selftest;
pub mod shm;
pub mod signal;
pub mod time;
pub mod vfs;

use crate::arch::aarch64::exceptions::{exception_dispatch, TrapFrame};
use crate::cap::CapError;
use crate::cap::Rights;
use crate::mm::aspace::AspaceError;

pub type SysResult<T> = Result<T, isize>;

pub fn errno_from_cap(e: CapError) -> isize {
    match e {
        CapError::InvalidHandle | CapError::Stale => abi::EBADF,
        CapError::Revoked | CapError::NoRights => abi::EACCES,
        CapError::WrongType | CapError::BadArgs => abi::EINVAL,
        CapError::TableFull | CapError::NoObjects | CapError::NoMemory => abi::ENOMEM,
        CapError::Busy => abi::EBUSY,
        CapError::QueueFull | CapError::QueueEmpty | CapError::WouldBlock => abi::EAGAIN,
        CapError::Timeout => abi::ETIMEDOUT,
        CapError::PeerDead => abi::ESRCH,
        CapError::Aspace(e) => errno_from_asp(e),
    }
}

pub fn errno_from_asp(e: AspaceError) -> isize {
    match e {
        AspaceError::NoMemory | AspaceError::TooManyMappings => abi::ENOMEM,
        AspaceError::NoAsid => abi::EAGAIN,
        AspaceError::BadRange | AspaceError::BadProt => abi::EINVAL,
        AspaceError::Overlap => abi::EEXIST,
        AspaceError::NotMapped => abi::EFAULT,
        AspaceError::Permission => abi::EACCES,
    }
}

/// `mmap(addr, len, prot, flags, fd, offset) -> va` (Linux ABI subset).
/// Поддерживает только MAP_ANONYMOUS + MAP_PRIVATE.
/// `addr = 0` — автоматический выбор, иначе hint (или точный при MAP_FIXED).
fn mmap(addr: usize, len: usize, prot: u32, flags: u32, _fd: u32, _offset: u64) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;

    // Проверяем флаги: только анонимная память.
    let map_anon = abi::MAP_ANONYMOUS as u32;
    let map_private = abi::MAP_PRIVATE as u32;
    let map_shared = abi::MAP_SHARED as u32;
    let map_fixed = abi::MAP_FIXED as u32;

    if flags & map_anon == 0 {
        return Err(abi::ENOSYS); // файловые отображения не поддерживаются
    }
    if flags & map_private == 0 && flags & map_shared == 0 {
        return Err(abi::EINVAL); // нужен MAP_PRIVATE или MAP_SHARED
    }

    let fixed = flags & map_fixed != 0;
    let hint = if addr == 0 { 0 } else { addr };

    proc::with(pid, |p| -> SysResult<isize> {
        if fixed {
            // MAP_FIXED: использовать точный адрес, удалить существующие отображения на месте.
            if hint & (crate::config::PAGE_SIZE - 1) != 0 {
                return Err(abi::EINVAL);
            }
            let end = hint.checked_add(len).ok_or(abi::EINVAL)?;
            if end > crate::config::USER_VA_END {
                return Err(abi::ENOMEM);
            }
            let _ = p.unmap_range(hint, len);
            let va = p.map_anon(hint, len, prot)?;
            Ok(va as isize)
        } else {
            let va = p.map_anon(hint, len, prot)?;
            Ok(va as isize)
        }
    })?
}

/// `munmap(va, len) -> 0`.
fn munmap(va: usize, len: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.unmap_range(va, len))??;
    Ok(0)
}

/// `mprotect(va, len, prot) -> 0`.
fn mprotect(va: usize, len: usize, prot: u32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.mprotect(va, len, prot))??;
    Ok(0)
}

/// `brk(addr) -> old_brk`.
fn brk(addr: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.set_brk(addr))?.map(|v| v as isize)
}

/// `sbrk(delta) -> old_brk`.
fn sbrk(delta: isize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| -> SysResult<isize> {
        let old = p.set_brk(0)?;
        let new = old.checked_add_signed(delta).ok_or(abi::EINVAL)?;
        p.set_brk(new)?;
        Ok(old as isize)
    })?
}

/// `write(fd, buf, len) -> len`; делегирует в VFS (поддерживает fd 0/1/2 и открытые файлы).
fn write(fd: usize, va: usize, len: usize) -> SysResult<isize> {
    vfs::sys_write(fd, va, len)
}

/// Диспетчеризация по номеру вызова. Возвращает значение для `x0`.
pub fn dispatch(nr: u64, a: [u64; 6]) -> isize {
    let r: SysResult<isize> = match nr {
        abi::SYS_SHM_CREATE => shm::create(a[0] as usize).map(|h| h.0 as isize),
        abi::SYS_SHM_MAP => shm::map(a[0] as u32, a[1] as usize, a[2] as u32).map(|va| va as isize),
        abi::SYS_SHM_UNMAP => shm::unmap(a[0] as usize).map(|_| 0),
        abi::SYS_SHM_CLOSE => shm::close(a[0] as u32).map(|_| 0),
        abi::SYS_MMAP => mmap(a[0] as usize, a[1] as usize, a[2] as u32, a[3] as u32, a[4] as u32, a[5]),
        abi::SYS_MUNMAP => munmap(a[0] as usize, a[1] as usize),
        abi::SYS_MPROTECT => mprotect(a[0] as usize, a[1] as usize, a[2] as u32),
        abi::SYS_BRK => brk(a[0] as usize),
        abi::SYS_SBRK => sbrk(a[0] as isize),
        abi::SYS_CLOCK_GETTIME => time::clock_gettime(a[0], a[1] as usize),
        abi::SYS_NANOSLEEP => time::nanosleep(a[0] as usize, a[1] as usize),
        abi::SYS_PORT_CREATE => cap::port_create(Rights::ALL).map(|h| h.0 as isize),
        abi::SYS_PORT_SEND => {
            cap::port_send(a[0] as u32, a[1], a[2], a[3]).map(|_| 0)
        }
        abi::SYS_PORT_RECV => cap::port_recv(a[0] as u32, a[1], a[2], a[3]).map(|n| n as isize),
        abi::SYS_PORT_PENDING => cap::port_pending(a[0] as u32).map(|n| n as isize),
        abi::SYS_NOTIFY_CREATE => cap::notify_create(Rights::ALL).map(|h| h.0 as isize),
        abi::SYS_NOTIFY_SIGNAL => cap::notify_signal(a[0] as u32, a[1]).map(|_| 0),
        abi::SYS_NOTIFY_WAIT => cap::notify_wait(a[0] as u32, a[1], a[2]).map(|b| b as isize),
        abi::SYS_CAP_INFO => cap::cap_info(a[0] as u32, a[1]).map(|_| 0),
        abi::SYS_DEVICE_CREATE => device::device_create(a[0], a[1], a[2]),
        abi::SYS_DEVICE_MAP => device::device_map(a[0] as u32, a[1], a[2]),
        abi::SYS_IRQ_REGISTER => device::irq_register(a[0] as u32),
        abi::SYS_IRQ_WAIT => device::irq_wait(a[0] as u32),
        abi::SYS_IRQ_UNREGISTER => device::irq_unregister(a[0] as u32),
        abi::SYS_WRITE => write(a[0] as usize, a[1] as usize, a[2] as usize),
        abi::SYS_ENDPOINT_CREATE => cap::endpoint_create(Rights::ALL).map(|h| h.0 as isize),
        abi::SYS_ENDPOINT_CLOSE => cap::endpoint_close(a[0] as u32).map(|_| 0),
        abi::SYS_SEND => cap::send(a[0] as u32, a[1], a[2], a[3]).map(|_| 0),
        abi::SYS_RECV => cap::recv(a[0] as u32, a[1], a[2], a[3]).map(|n| n as isize),
        abi::SYS_CALL => cap::call(a[0] as u32, a[1], a[2], a[3]).map(|n| n as isize),
        abi::SYS_REPLY => cap::reply(a[0], a[1]).map(|_| 0),
        abi::SYS_CAP_DUP => cap::cap_dup(a[0] as u32, a[1]).map(|h| h.0 as isize),
        abi::SYS_CAP_MINT => cap::cap_mint(a[0] as u32, a[1], a[2]).map(|h| h.0 as isize),
        abi::SYS_CAP_TRANSFER => cap::cap_transfer(a[0] as u32, a[1], a[2], a[3]).map(|_| 0),
        abi::SYS_CAP_REVOKE => cap::cap_revoke(a[0] as u32).map(|_| 0),
        abi::SYS_PROCESS_CREATE => lifecycle::process_create(a[0] as usize, a[1] as usize),
        abi::SYS_THREAD_CREATE => lifecycle::thread_create(a[0], a[1], a[2], a[3]),
        abi::SYS_WAIT => lifecycle::wait(a[0], a[1] as usize, a[2]),
        abi::SYS_KILL => lifecycle::kill(a[0], a[1]),
        abi::SYS_GETPID => lifecycle::getpid(),
        abi::SYS_GETTID => lifecycle::gettid(),
        abi::SYS_EXIT_GROUP => lifecycle::exit_group(a[0] as i64),
        abi::SYS_OPEN => vfs::sys_open(a[0] as usize, a[1] as u32, a[2] as u32),
        abi::SYS_READ => vfs::sys_read(a[0] as usize, a[1] as usize, a[2] as usize),
        abi::SYS_CLOSE => vfs::sys_close(a[0] as usize),
        abi::SYS_STAT => vfs::sys_stat(a[0] as usize, a[1] as usize),
        abi::SYS_FSTAT => vfs::sys_fstat(a[0] as usize, a[1] as usize),
        abi::SYS_LSEEK => vfs::sys_lseek(a[0] as usize, a[1] as isize, a[2] as i32),
        abi::SYS_UNLINK => vfs::sys_unlink(a[0] as usize),
        abi::SYS_READDIR => vfs::sys_readdir(a[0] as usize, a[1] as usize, a[2] as usize),
        abi::SYS_INPUT_READ => input::read(a[0] as usize, a[1] as usize),
        abi::SYS_FUTEX => futex::syscall(a[0] as usize, a[1], a[2], a[3]),
        abi::SYS_SIGNAL => proc::current()
            .ok_or(abi::ESRCH)
            .and_then(|pid| proc::with_sys(pid, |p| p.set_signal(a[0] as u32, a[1] as usize)))
            .map(|h| h as isize),
        abi::SYS_YIELD => {
            crate::sched::yield_now();
            Ok(0)
        }
        abi::SYS_EXIT => crate::sched::exit_current(a[0] as i64),
        _ => Err(abi::ENOSYS),
    };
    r.unwrap_or_else(|e| -e)
}

/// Обработчик синхронного исключения из векторов 4/8.
///
/// Для SVC номер берётся из `x8`, аргументы — из `x0..x5`, результат
/// записывается обратно в `x0`. Кадр восстанавливается в `vectors.S`
/// (`restore_regs`) и выполняется `eret`.
#[no_mangle]
pub extern "C" fn svc_dispatch(frame: &mut TrapFrame, vector: u64) {
    let ec = (frame.esr >> 26) & 0x3f;
    if ec != 0x15 {
        // Не SVC: page fault пользователя можно обслужить (demand paging),
        // всё остальное — настоящая синхронная ошибка ядра.
        if fault::handle(frame, vector) {
            return;
        }
        exception_dispatch(vector, frame);
    }
    let nr = frame.x[8];
    if nr == abi::SYS_SIGRETURN {
        // Восстанавливает регистры из пользовательского кадра, поэтому
        // требует изменяемый TrapFrame и не идёт через общий dispatch.
        signal::sigreturn(frame);
        return;
    }
    let args = [
        frame.x[0], frame.x[1], frame.x[2], frame.x[3], frame.x[4], frame.x[5],
    ];
    frame.x[0] = dispatch(nr, args) as u64;
}

/// Выполнить системный вызов из потока ядра (используется самотестом).
/// Это тот же путь через `svc`, что и у будущих EL0-процессов.
pub fn invoke(nr: u64, args: [u64; 6]) -> isize {
    let mut x0 = args[0];
    unsafe {
        core::arch::asm!(
            "svc #0",
            inout("x0") x0,
            in("x1") args[1],
            in("x2") args[2],
            in("x3") args[3],
            in("x4") args[4],
            in("x5") args[5],
            in("x8") nr,
            options(nostack),
        );
    }
    x0 as isize
}
