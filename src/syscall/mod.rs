//! System calls, shm, futex and process lifecycle.
//!
//! * `abi`    — call numbers, errno and the register convention.
//! * `proc`   — process table (CSpace + AddressSpace + shm mappings),
//!   thread-to-process binding.
//! * `lifecycle` — process_create/thread_create/wait/kill/getpid/gettid and
//!   exit_group: parent, zombie and process exit code.
//! * `shm`    — shared memory via capabilities: create/map/unmap/close.
//! * `futex`  — wait/wake on a 32-bit word. The table key is the
//!   PHYSICAL address of the word, so the same shm region mapped
//!   into different address spaces (or at different VAs) stays synchronized.
//!
//! The hardware entry point is `svc_dispatch`: synchronous exception vectors 4
//! (Current EL, SPx) and 8 (Lower EL, AArch64) call it from `vectors.S`.
//! If the exception is not an SVC (a page fault, etc.), control goes to the generic
//! handler and the kernel stops — user fault handling will arrive together with
//! the EL0 process loader.
#![allow(dead_code)]

pub mod abi;
pub mod cap;
pub mod device;
pub mod fault;
pub mod fb;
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
/// Supports only MAP_ANONYMOUS + MAP_PRIVATE.
/// `addr = 0` — automatic selection, otherwise a hint (or exact with MAP_FIXED).
fn mmap(addr: usize, len: usize, prot: u32, flags: u32, _fd: u32, _offset: u64) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;

    // Check the flags: anonymous memory only.
    let map_anon = abi::MAP_ANONYMOUS as u32;
    let map_private = abi::MAP_PRIVATE as u32;
    let map_shared = abi::MAP_SHARED as u32;
    let map_fixed = abi::MAP_FIXED as u32;

    if flags & map_anon == 0 {
        return Err(abi::ENOSYS); // file mappings are not supported
    }
    if flags & map_private == 0 && flags & map_shared == 0 {
        return Err(abi::EINVAL); // MAP_PRIVATE or MAP_SHARED is required
    }

    let fixed = flags & map_fixed != 0;
    let hint = if addr == 0 { 0 } else { addr };

    proc::with(pid, |p| -> SysResult<isize> {
        if fixed {
            // MAP_FIXED: use the exact address, remove existing mappings in place.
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

/// `write(fd, buf, len) -> len`; delegates to VFS (supports fd 0/1/2 and open files).
fn write(fd: usize, va: usize, len: usize) -> SysResult<isize> {
    vfs::sys_write(fd, va, len)
}

/// Dispatch by call number. Returns the value for `x0`.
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
        abi::SYS_FB_CREATE => fb::fb_create(),
        abi::SYS_FB_INFO => fb::fb_info(a[0] as u32, a[1]),
        abi::SYS_FB_MAP => fb::fb_map(a[0] as u32, a[1], a[2]),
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
        abi::SYS_READDIR_PATH => {
            vfs::sys_readdir_path(a[0] as usize, a[1] as usize, a[2] as usize, a[3] as usize)
        }
        abi::SYS_MKDIR => vfs::sys_mkdir(a[0] as usize, a[1] as u32),
        abi::SYS_RMDIR => vfs::sys_rmdir(a[0] as usize),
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

/// Synchronous exception handler for vectors 4/8.
///
/// For an SVC the number is taken from `x8`, arguments — from `x0..x5`, and the
/// result is written back to `x0`. The frame is restored in `vectors.S`
/// (`restore_regs`) and `eret` is executed.
#[no_mangle]
pub extern "C" fn svc_dispatch(frame: &mut TrapFrame, vector: u64) {
    let ec = (frame.esr >> 26) & 0x3f;
    if ec != 0x15 {
        // Not an SVC: a user page fault can be serviced (demand paging),
        // everything else is a genuine synchronous kernel fault.
        if fault::handle(frame, vector) {
            return;
        }
        exception_dispatch(vector, frame);
    }
    let nr = frame.x[8];
    if nr == abi::SYS_SIGRETURN {
        // Restores registers from the user frame, so it requires a
        // mutable TrapFrame and does not go through the generic dispatch.
        signal::sigreturn(frame);
        return;
    }
    let args = [
        frame.x[0], frame.x[1], frame.x[2], frame.x[3], frame.x[4], frame.x[5],
    ];
    frame.x[0] = dispatch(nr, args) as u64;
}

/// Execute a system call from a kernel thread (used by the self-test).
/// This is the same `svc` path that future EL0 processes will use.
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
