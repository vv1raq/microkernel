//! Capability and IPC system calls (stage 7).
//!
//! Wrappers over the kernel: endpoint create/close, dup/mint/transfer/revoke,
//! send/recv/call/reply. Messages are a u64 array (`badge`, `len`, `words`);
//! copies to/from user memory go through the process's `read_user`/`write_user`,
//! so the kernel never reads/writes a "raw" address.

use super::{abi, SysResult};
use crate::cap::cspace::Handle;
use crate::cap::object::{self, Message};
use crate::cap::ops::Wait;
use crate::cap::Rights;
use crate::config;
use crate::syscall::proc;

/// `wait` → `Wait`: 0 = Poll, 1 = Forever, >= 2 = Ticks (timeout).
fn wait_of(v: u64) -> Wait {
    if v == 0 {
        Wait::Poll
    } else if v == 1 {
        Wait::Forever
    } else {
        Wait::Ticks(v)
    }
}

/// Read `n` u64s from user memory into a kernel array.
fn read_words(pid: u16, va: usize, n: usize, out: &mut [u64; config::IPC_MSG_WORDS]) -> SysResult<()> {
    let mut bytes = [0u8; 8 * config::IPC_MSG_WORDS];
    if n > config::IPC_MSG_WORDS {
        return Err(abi::EINVAL);
    }
    proc::with_sys(pid, |p| p.read_user(va, &mut bytes[..8 * n]))?;
    for i in 0..n {
        let mut v = [0u8; 8];
        v.copy_from_slice(&bytes[8 * i..8 * (i + 1)]);
        out[i] = u64::from_ne_bytes(v);
    }
    Ok(())
}

/// Write `n` u64s from a kernel array to user memory.
fn write_words(pid: u16, va: usize, n: usize, w: &[u64; config::IPC_MSG_WORDS]) -> SysResult<()> {
    let mut bytes = [0u8; 8 * config::IPC_MSG_WORDS];
    for i in 0..n {
        bytes[8 * i..8 * (i + 1)].copy_from_slice(&w[i].to_ne_bytes());
    }
    proc::with_sys(pid, |p| p.write_user(va, &bytes[..8 * n]))?;
    Ok(())
}

// ---------- endpoint ----------

/// Create an endpoint capability in the current process.
pub fn endpoint_create(rights: Rights) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.create_endpoint(rights))
}

/// Close an endpoint capability.
pub fn endpoint_close(handle: u32) -> SysResult<()> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.close_endpoint(Handle(handle)))
}

// ---------- port (asynchronous queue) ----------

/// Create a port in the current process.
pub fn port_create(rights: Rights) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.create_port(rights))
}

/// `port_send(handle, words, buf_va, wait) -> 0`.
pub fn port_send(handle: u32, words: u64, buf_va: u64, wait: u64) -> SysResult<()> {
    let h = Handle(handle);
    let n = words as usize;
    if n > config::IPC_MSG_WORDS {
        return Err(abi::EINVAL);
    }
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut w = [0u64; config::IPC_MSG_WORDS];
    read_words(pid, buf_va as usize, n, &mut w)?;
    proc::with_sys(pid, |p| p.port_send(h, &w[..n], wait_of(wait)))?;
    Ok(())
}

/// `port_recv(handle, wait, buf_va, buf_len) -> words`.
pub fn port_recv(handle: u32, wait: u64, buf_va: u64, buf_len: u64) -> SysResult<usize> {
    let h = Handle(handle);
    let n = buf_len as usize;
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let m: Message = proc::with_sys(pid, |p| p.port_recv(h, wait_of(wait)))?;
    if m.len > n {
        return Err(abi::EINVAL);
    }
    let cnt = m.len;
    write_words(pid, buf_va as usize, cnt, &m.words)?;
    Ok(cnt)
}

/// `port_pending(handle) -> count`.
pub fn port_pending(handle: u32) -> SysResult<usize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.port_pending(Handle(handle)))
}

// ---------- notification (notifications/events) ----------

/// Create a notification object.
pub fn notify_create(rights: Rights) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.create_notification(rights))
}

/// `notify_signal(handle, bits) -> 0`.
pub fn notify_signal(handle: u32, bits: u64) -> SysResult<()> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.notify_signal(Handle(handle), bits))
}

/// `notify_wait(handle, mask, wait) -> bits`.
pub fn notify_wait(handle: u32, mask: u64, wait: u64) -> SysResult<u64> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.notify_wait(Handle(handle), mask, wait_of(wait)))
}

// ---------- cap_info ----------

/// Capability information. Format — six u64s:
/// `[type, rights, badge, epoch, refs, object_id]`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct CapInfo {
    pub ty: u64,
    pub rights: u64,
    pub badge: u64,
    pub epoch: u64,
    pub refs: u64,
    pub object_id: u64,
}

/// `cap_info(handle, info_va) -> 0`.
pub fn cap_info(handle: u32, info_va: u64) -> SysResult<()> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if info_va == 0 {
        return Err(abi::EFAULT);
    }
    let info = proc::with_sys(pid, |p| p.cap_info(Handle(handle)))?;
    let (obj_ty, id, refs, epoch) = object::describe(info.obj).ok_or(abi::ESRCH)?;
    let ci = CapInfo {
        ty: object_type_id(obj_ty) as u64,
        rights: info.rights.0 as u64,
        badge: info.badge,
        epoch: epoch as u64,
        refs: refs as u64,
        object_id: id,
    };
    let _ = info.ty;
    let bytes = unsafe {
        core::slice::from_raw_parts(&ci as *const CapInfo as *const u8, core::mem::size_of::<CapInfo>())
    };
    proc::with_sys(pid, |p| p.write_user_checked(info_va as usize, bytes))?;
    Ok(())
}

fn object_type_id(ty: object::ObjType) -> u64 {
    match ty {
        object::ObjType::Free => 0,
        object::ObjType::Process => 1,
        object::ObjType::Thread => 2,
        object::ObjType::Endpoint => 3,
        object::ObjType::Port => 4,
        object::ObjType::Shm => 5,
        object::ObjType::Notification => 6,
        object::ObjType::Device => 7,
    }
}

// ---------- IPC: send / recv / call / reply ----------

/// Send a message through an endpoint.
pub fn send(handle: u32, words: u64, buf_va: u64, wait: u64) -> SysResult<()> {
    let h = Handle(handle);
    let n = words as usize;
    if n > config::IPC_MSG_WORDS {
        return Err(abi::EINVAL);
    }
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut w = [0u64; config::IPC_MSG_WORDS];
    read_words(pid, buf_va as usize, n, &mut w)?;
    proc::with_sys(pid, |p| p.send(h, &w[..n], wait_of(wait)))?;
    Ok(())
}

/// Receive a message. Writes `min(m.len, buf_len)` words to `buf_va`, returns
/// the number of words transferred (0 — on error/empty message).
pub fn recv(handle: u32, wait: u64, buf_va: u64, buf_len: u64) -> SysResult<usize> {
    let h = Handle(handle);
    let n = buf_len as usize;
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let m: Message = proc::with_sys(pid, |p| p.recv(h, wait_of(wait)))?;
    if m.len > n {
        return Err(abi::EINVAL);
    }
    let cnt = m.len;
    write_words(pid, buf_va as usize, cnt, &m.words)?;
    Ok(cnt)
}

/// Request-reply: send a message and wait for the reply, write the reply to
/// `buf_va`, return the number of words transferred (0 — on error).
pub fn call(handle: u32, words: u64, buf_va: u64, wait: u64) -> SysResult<usize> {
    let h = Handle(handle);
    let n = words as usize;
    if n > config::IPC_MSG_WORDS {
        return Err(abi::EINVAL);
    }
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut w = [0u64; config::IPC_MSG_WORDS];
    read_words(pid, buf_va as usize, n, &mut w)?;
    let m: Message = proc::with_sys(pid, |p| p.call(h, &w[..n], wait_of(wait)))?;
    let cnt = m.len;
    write_words(pid, buf_va as usize, cnt, &m.words)?;
    Ok(cnt)
}

/// Reply to the current thread's last received `call`.
pub fn reply(words: u64, buf_va: u64) -> SysResult<()> {
    let n = words as usize;
    if n > config::IPC_MSG_WORDS {
        return Err(abi::EINVAL);
    }
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut w = [0u64; config::IPC_MSG_WORDS];
    read_words(pid, buf_va as usize, n, &mut w)?;
    proc::with_sys(pid, |p| p.reply(&w[..n]))?;
    Ok(())
}

// ---------- capability ----------

/// Duplicate a capability.
pub fn cap_dup(handle: u32, rights: u64) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.cap_dup(Handle(handle), Rights(rights as u32)))
}

/// Create a capability with a different badge.
pub fn cap_mint(handle: u32, rights: u64, badge: u64) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.cap_mint(Handle(handle), Rights(rights as u32), badge))
}

/// Revoke all other capabilities for the object.
pub fn cap_revoke(handle: u32) -> SysResult<()> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.cap_revoke(Handle(handle)))
}

/// Transfer a capability into another process's CSpace.
pub fn cap_transfer(handle: u32, dst_pid: u64, rights: u64, mv: u64) -> SysResult<()> {
    let src_pid = proc::current().ok_or(abi::ESRCH)?;
    if dst_pid >= config::MAX_PROCESSES as u64 {
        return Err(abi::EINVAL);
    }
    proc::transfer_cap(src_pid, dst_pid as u16, Handle(handle), Rights(rights as u32), mv != 0)?;
    Ok(())
}
