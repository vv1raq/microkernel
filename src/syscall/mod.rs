//! Системные вызовы, shm и futex (этап 5).
//!
//! * `abi`    — номера вызовов, errno и соглашение о регистрах.
//! * `proc`   — таблица процессов (CSpace + AddressSpace + отображения shm),
//!   привязка потоков к процессу.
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
pub mod fault;
pub mod futex;
pub mod proc;
pub mod selftest;
pub mod shm;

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

/// `mmap(len, prot, hint) -> va`.
fn mmap(len: usize, prot: u32, hint: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.map_anon(hint, len, prot))?.map(|va| va as isize)
}

/// `munmap(va, len) -> 0`.
fn munmap(va: usize, len: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.unmap_range(va, len))??;
    Ok(0)
}

/// `write(fd, buf, len) -> len`; fd 1/2 — консоль.
fn write(fd: usize, va: usize, len: usize) -> SysResult<isize> {
    if fd != 1 && fd != 2 {
        return Err(abi::EBADF);
    }
    if len > 64 * 1024 {
        return Err(abi::EINVAL);
    }
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut buf = [0u8; 256];
    let mut off = 0;
    while off < len {
        let n = (len - off).min(buf.len());
        proc::with(pid, |p| p.read_user(va + off, &mut buf[..n]))??;
        crate::console::write_bytes(&buf[..n]);
        off += n;
    }
    Ok(len as isize)
}

/// Диспетчеризация по номеру вызова. Возвращает значение для `x0`.
pub fn dispatch(nr: u64, a: [u64; 6]) -> isize {
    let r: SysResult<isize> = match nr {
        abi::SYS_SHM_CREATE => shm::create(a[0] as usize).map(|h| h.0 as isize),
        abi::SYS_SHM_MAP => shm::map(a[0] as u32, a[1] as usize, a[2] as u32).map(|va| va as isize),
        abi::SYS_SHM_UNMAP => shm::unmap(a[0] as usize).map(|_| 0),
        abi::SYS_SHM_CLOSE => shm::close(a[0] as u32).map(|_| 0),
        abi::SYS_MMAP => mmap(a[0] as usize, a[1] as u32, a[2] as usize),
        abi::SYS_MUNMAP => munmap(a[0] as usize, a[1] as usize),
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
        abi::SYS_FUTEX => futex::syscall(a[0] as usize, a[1], a[2], a[3]),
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
