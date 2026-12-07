//! Shared memory via capabilities.
//!
//! A region is created as a `Shm` object in the current process's CSpace. The
//! handle is passed to `shm_map`; the mapping pins the region, so closing the
//! handle does not free the pages while the mapping is alive.
use super::{abi, proc, SysResult};
use crate::cap::cspace::Handle;

pub fn create(pages: usize) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let r = proc::with(pid, |p| p.create_shm(pages))?;
    r
}

/// `hint == 0` — the kernel picks a virtual address from `USER_MMAP_BASE`.
pub fn map(handle: u32, hint: usize, prot: u32) -> SysResult<usize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.map_shm(Handle(handle), hint, prot))?
}

pub fn unmap(va: usize) -> SysResult<()> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.unmap_shm(va))?
}

pub fn close(handle: u32) -> SysResult<()> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with(pid, |p| p.close_shm(Handle(handle)))?
}
