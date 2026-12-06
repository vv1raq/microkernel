//! Shared memory через capability.
//!
//! Регион создаётся как объект `Shm` в CSpace текущего процесса. Handle
//! передаётся в `shm_map`; отображение закрепляет регион (pin), поэтому
//! закрытие handle не освобождает страницы, пока живо отображение.
use super::{abi, proc, SysResult};
use crate::cap::cspace::Handle;

pub fn create(pages: usize) -> SysResult<Handle> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let r = proc::with(pid, |p| p.create_shm(pages))?;
    r
}

/// `hint == 0` — ядро выбирает виртуальный адрес из `USER_MMAP_BASE`.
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
