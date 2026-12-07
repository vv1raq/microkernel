//! Devices as capabilities: MMIO mapping and IRQ delivery to an EL0 driver.
//!
//! * `device_create(base, size, irq)` — capability for an MMIO window and INTID;
//! * `device_map(handle, hint, prot)` — map the window as device memory;
//! * `irq_register(handle)` / `irq_wait(handle)` / `irq_unregister(handle)` —
//!   make the current thread the handler and wait for an interrupt.
//!
//! Creating a device capability for RAM pages is forbidden (`pmm::in_ram`),
//! so an EL0 driver cannot read/write kernel or other-process memory.
use super::{abi, proc, SysResult};
use crate::cap::cspace::Handle;
use crate::cap::Rights;
use crate::config::{self, PAGE_SIZE};
use crate::drivers::irq_route;
use crate::mm::pmm;
use crate::sched;

const PHYS_LIMIT: usize = 1usize << 48;

/// `device_create(base, size, irq) -> handle`.
pub fn device_create(base: u64, size: u64, irq: u64) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let base = base as usize;
    let size = size as usize;
    if size == 0 || base & (PAGE_SIZE - 1) != 0 || size & (PAGE_SIZE - 1) != 0 {
        return Err(abi::EINVAL);
    }
    let end = base.checked_add(size).ok_or(abi::EINVAL)?;
    if base < PAGE_SIZE || end > PHYS_LIMIT {
        return Err(abi::EINVAL);
    }
    if irq != 0 && (irq < 32 || irq >= config::IRQ_TABLE_SIZE as u64) {
        return Err(abi::EINVAL);
    }
    // Physical memory cannot be granted as a "device".
    let mut a = base;
    while a < end {
        if pmm::in_ram(a) {
            return Err(abi::EPERM);
        }
        a += PAGE_SIZE;
    }
    // If the FDT registry is populated, the MMIO window must belong to a known
    // device from the DTB. This prevents a process from issuing a capability for
    // arbitrary MMIO (e.g. the GIC or power-management registers).
    let (_, devices) = crate::drivers::registry::counts();
    if devices != 0 && !crate::drivers::registry::contains_range(base, size) {
        return Err(abi::EPERM);
    }
    let h = proc::with_sys(pid, |p| {
        p.create_device(base, size, irq as u32, Rights::ALL)
    })?;
    Ok(h.0 as isize)
}

/// `device_map(handle, hint_va, prot) -> va`.
pub fn device_map(handle: u32, hint: u64, prot: u64) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let prot = prot as u32;
    let prot = prot & 7;
    if prot == 0 || prot & 4 != 0 {
        // MMIO access is required; execution from device memory is forbidden.
        return Err(abi::EINVAL);
    }
    let va = proc::with_sys(pid, |p| {
        p.map_device(Handle(handle), hint as usize, prot)
    })?;
    Ok(va as isize)
}

/// `irq_register(handle) -> intid`.
pub fn irq_register(handle: u32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let irq = proc::with_sys(pid, |p| p.device_irq(Handle(handle)))?;
    if irq == 0 {
        return Err(abi::EINVAL);
    }
    let tid = sched::current();
    let cpu = sched::smp::this_id();
    if !irq_route::register(irq, tid, cpu) {
        return Err(abi::EBUSY);
    }
    Ok(irq as isize)
}

/// `irq_wait(handle) -> 0`.
pub fn irq_wait(handle: u32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let irq = proc::with_sys(pid, |p| p.device_irq(Handle(handle)))?;
    if irq == 0 {
        return Err(abi::EINVAL);
    }
    let cpu = sched::smp::this_id();
    irq_route::wait(irq, cpu);
    Ok(0)
}

/// `irq_unregister(handle) -> 0`.
pub fn irq_unregister(handle: u32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let irq = proc::with_sys(pid, |p| p.device_irq(Handle(handle)))?;
    if irq == 0 {
        return Err(abi::EINVAL);
    }
    let cpu = sched::smp::this_id();
    irq_route::unregister(irq, cpu);
    Ok(0)
}
