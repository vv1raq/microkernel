//! Framebuffer access for EL0.
//!
//! * `fb_create() -> handle` — capability for the framebuffer registered from
//!   the `simple-framebuffer` node;
//! * `fb_info(handle, info_va) -> 0` — write the `FbInfo` ABI structure;
//! * `fb_map(handle, hint_va, prot) -> va` — map exactly the registered
//!   `[pa, pa + size)` region as `NormalNc`.
//!
//! A framebuffer is RAM scanned by a non-coherent DMA master. It therefore
//! cannot go through `device_create` (which rejects RAM) or `device_map`
//! (Device-nGnRnE breaks unaligned stores), while arbitrary RAM must remain
//! impossible to grant. The capability layer only accepts the exact region
//! recorded in `crate::fb`.
use super::{abi, proc, SysResult};
use crate::cap::cspace::Handle;
use crate::cap::Rights;
use crate::mm::aspace::PROT_EXEC;

/// `fb_create() -> handle`.
pub fn fb_create() -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let info = crate::fb::info().ok_or(abi::ENODEV)?;
    if !info.is_valid() {
        return Err(abi::ENODEV);
    }
    let h = proc::with_sys(pid, |p| p.create_framebuffer(info.pa, info.size, Rights::ALL))?;
    Ok(h.0 as isize)
}

/// `fb_info(handle, info_va) -> 0`; `FbInfo` is 40 bytes (see `crate::fb`).
pub fn fb_info(handle: u32, info_va: u64) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let info = proc::with_sys(pid, |p| p.fb_info(Handle(handle)))?;
    let mut bytes = [0u8; crate::fb::ABI_SIZE];
    info.write_abi(&mut bytes);
    proc::with_sys(pid, |p| p.write_user_checked(info_va as usize, &bytes))?;
    Ok(0)
}

/// `fb_map(handle, hint_va, prot) -> va`. No physical address or length comes
/// from EL0; the capability names the one registered region.
pub fn fb_map(handle: u32, hint: u64, prot: u64) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let prot = prot as u32 & 7;
    if prot == 0 || prot & PROT_EXEC != 0 {
        return Err(abi::EINVAL);
    }
    let va = proc::with_sys(pid, |p| p.map_fb(Handle(handle), hint as usize, prot))?;
    Ok(va as isize)
}
