//! Process table of the syscall layer.
//!
//! A process = CSpace (capabilities) + AddressSpace (pages) + shm mapping
//! tokens. A thread is bound to a process via `bind`; system calls operate on
//! the current thread's CSpace/AddressSpace. Multiple threads can be bound to
//! the same process — they share shm and futexes.
//!
//! Locking order: PROC -> OBJECTS (ops) -> PMM. Blocking under the table lock
//! is not allowed, so `futex_wait` takes the process only to translate the
//! address and then waits without holding it.
#![allow(clippy::needless_pass_by_ref_mut, clippy::unnecessary_mut_passed)]
use super::{abi, errno_from_asp, errno_from_cap, SysResult};
use crate::cap::cspace::{Cap, CSpace, Handle};
use crate::cap::object::Message;
use crate::cap::ops::{self, ShmMapping, Wait};
use crate::cap::{CapError, Rights};
use crate::config::{self, PAGE_SIZE};
use crate::mm::aspace::{AddressSpace, AspaceError, PROT_EXEC, PROT_NONE, PROT_READ, PROT_WRITE};
use crate::mm::mmu;
use crate::mm::range::align_up;
use crate::sched;
use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::SpinLock;
use crate::syscall::vfs::FdTable;
use core::sync::atomic::{AtomicU16, Ordering};

pub const NO_PROC: u16 = u16::MAX;

pub struct Process {
    cs: CSpace,
    asp: AddressSpace,
    maps: [Option<ShmMapping>; config::MAX_MAPPINGS_PER_PROC],
    /// Next free VA for mappings without a hint.
    next_va: usize,
    /// Number of bound threads (protected by the table lock).
    refs: u32,
    /// Parent process (NO_PROC — the process was created by the kernel).
    parent: u16,
    /// Exit code and whether it has already been recorded (exit_group/kill).
    exit_status: i64,
    exit_status_set: bool,
    /// All threads have exited, but the parent has not collected the status yet.
    zombie: bool,
    /// File descriptor table.
    fd_table: FdTable,
    /// Heap limit: the address just past the last byte of data.
    /// Pages [heap_start, brk) — mapped on demand.
    /// `brk == 0` means the heap is not initialized.
    brk: usize,
    /// Heap start (fixed on the first brk/sbrk).
    heap_start: usize,
    /// Signal handlers 1..31 (0 = SIG_DFL, 1 = SIG_IGN).
    sig_handlers: [usize; 32],
    /// The `sigreturn` trampoline is mapped in this process.
    sig_restorer: bool,
}

impl Process {
    fn new(parent: u16) -> SysResult<Self> {
        let asp = AddressSpace::new().map_err(errno_from_asp)?;
        Ok(Self {
            cs: CSpace::new(),
            asp,
            maps: [None; config::MAX_MAPPINGS_PER_PROC],
            next_va: config::USER_MMAP_BASE,
            refs: 0,
            parent,
            exit_status: 0,
            exit_status_set: false,
            zombie: false,
            fd_table: FdTable::new(),
            brk: 0,
            heap_start: 0,
            sig_handlers: [0; 32],
            sig_restorer: false,
        })
    }

    fn free_map_slot(&self) -> Option<usize> {
        self.maps.iter().position(|m| m.is_none())
    }

    pub fn create_shm(&mut self, pages: usize) -> SysResult<Handle> {
        ops::create_shm(&mut self.cs, pages, Rights::ALL).map_err(errno_from_cap)
    }

    pub fn close_shm(&mut self, h: Handle) -> SysResult<()> {
        self.cs.close(h).map_err(errno_from_cap)
    }

    // ---------- capability / IPC through a process ----------

    /// Create an endpoint capability in the process's CSpace.
    pub fn create_endpoint(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_endpoint(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Close an endpoint capability.
    pub fn close_endpoint(&mut self, h: Handle) -> SysResult<()> {
        self.cs.close(h).map_err(errno_from_cap)
    }

    /// Create a port (asynchronous message queue).
    pub fn create_port(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_port(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Send a message to a port.
    pub fn port_send(&mut self, h: Handle, words: &[u64], wait: Wait) -> SysResult<()> {
        ops::port_send_wait(&self.cs, h, words, wait).map_err(errno_from_cap)
    }

    /// Receive a message from a port.
    pub fn port_recv(&mut self, h: Handle, wait: Wait) -> SysResult<Message> {
        ops::port_recv(&self.cs, h, wait).map_err(errno_from_cap)
    }

    /// Number of messages in the port queue.
    pub fn port_pending(&self, h: Handle) -> SysResult<usize> {
        ops::port_pending(&self.cs, h).map_err(errno_from_cap)
    }

    /// Create a notification object (bitset).
    pub fn create_notification(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_notification(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Create a device capability (MMIO + optional IRQ).
    pub fn create_device(&mut self, base: usize, size: usize, irq: u32, rights: Rights) -> SysResult<Handle> {
        ops::create_device(&mut self.cs, base, size, irq, rights).map_err(errno_from_cap)
    }

    /// Create a capability for the registered boot framebuffer (not MMIO).
    pub fn create_framebuffer(&mut self, base: usize, size: usize, rights: Rights) -> SysResult<Handle> {
        ops::create_framebuffer(&mut self.cs, base, size, rights).map_err(errno_from_cap)
    }

    /// Geometry of the registered framebuffer through an fb capability.
    pub fn fb_info(&self, h: Handle) -> SysResult<crate::fb::FramebufferInfo> {
        ops::fb_info(&self.cs, h, Rights::READ).map_err(errno_from_cap)
    }

    /// Device INTID (requires MANAGE).
    pub fn device_irq(&self, h: Handle) -> SysResult<u32> {
        ops::device_info(&self.cs, h, Rights::MANAGE)
            .map(|(_, _, irq)| irq)
            .map_err(errno_from_cap)
    }

    /// Set notification bits.
    pub fn notify_signal(&mut self, h: Handle, bits: u64) -> SysResult<()> {
        ops::notify_signal(&self.cs, h, bits).map_err(errno_from_cap)
    }

    /// Wait for notification bits; returns the bits that fired.
    pub fn notify_wait(&mut self, h: Handle, mask: u64, wait: Wait) -> SysResult<u64> {
        ops::notify_wait(&self.cs, h, mask, wait).map_err(errno_from_cap)
    }

    /// Create a copy of a capability with the requested rights.
    pub fn cap_dup(&mut self, h: Handle, rights: Rights) -> SysResult<Handle> {
        self.cs.dup(h, rights).map_err(errno_from_cap)
    }

    /// Create a capability with a different badge.
    pub fn cap_mint(&mut self, h: Handle, rights: Rights, badge: u64) -> SysResult<Handle> {
        self.cs.mint(h, rights, badge).map_err(errno_from_cap)
    }

    /// Revoke all other capabilities for the object.
    pub fn cap_revoke(&mut self, h: Handle) -> SysResult<()> {
        self.cs.revoke(h).map_err(errno_from_cap)
    }

    /// Capability information (type, rights, badge, epoch).
    pub fn cap_info(&self, h: Handle) -> SysResult<Cap> {
        self.cs.info(h).map_err(errno_from_cap)
    }

    /// Send a message through an endpoint (wait decides whether to block).
    pub fn send(&mut self, h: Handle, words: &[u64], wait: Wait) -> SysResult<()> {
        crate::cap::ipc::send(&mut self.cs, h, words, wait).map_err(errno_from_cap)
    }

    /// Receive a message.
    pub fn recv(&mut self, h: Handle, wait: Wait) -> SysResult<Message> {
        crate::cap::ipc::recv(&mut self.cs, h, wait).map_err(errno_from_cap)
    }

    /// Request-reply: send and wait for the reply.
    pub fn call(&mut self, h: Handle, words: &[u64], wait: Wait) -> SysResult<Message> {
        crate::cap::ipc::call(&mut self.cs, h, words, wait).map_err(errno_from_cap)
    }

    /// Reply to the last received `call`.
    pub fn reply(&mut self, words: &[u64]) -> SysResult<()> {
        crate::cap::ipc::reply(words).map_err(errno_from_cap)
    }

    /// Map shm. `hint == 0` — automatic search for a free VA.
    /// Returns the chosen virtual address.
    pub fn map_shm(&mut self, h: Handle, hint: usize, prot: u32) -> SysResult<usize> {
        if self.free_map_slot().is_none() {
            return Err(abi::ENOMEM);
        }
        // The size comes from the object; the handle and type are checked as well.
        let (_, len) = ops::shm_phys(&self.cs, h, Rights::NONE).map_err(errno_from_cap)?;
        if len == 0 {
            return Err(abi::EINVAL);
        }

        let auto = hint == 0;
        let mut va = if auto {
            align_up(self.next_va, PAGE_SIZE)
        } else {
            if hint & (PAGE_SIZE - 1) != 0 {
                return Err(abi::EINVAL);
            }
            hint
        };

        // With automatic selection the process VMA table is limited, so we
        // try no more than the number of possible overlaps.
        for _ in 0..=config::MAX_MAPPINGS_PER_PROC {
            if va
                .checked_add(len)
                .map_or(true, |end| end > config::USER_VA_END)
            {
                return Err(abi::ENOMEM);
            }
            match ops::shm_map(&self.cs, h, &mut self.asp, va, prot) {
                Ok(mapping) => {
                    let Some(slot) = self.free_map_slot() else {
                        let _ = ops::shm_unmap(&mut self.asp, mapping);
                        return Err(abi::ENOMEM);
                    };
                    self.maps[slot] = Some(mapping);
                    // Move the automatic mapping cursor only on automatic
                    // selection: an explicit hint must not push it
                    // toward the stack/other fixed regions.
                    if auto {
                        let end = align_up(va + len, PAGE_SIZE);
                        if end > self.next_va {
                            self.next_va = end;
                        }
                    }
                    return Ok(va);
                }
                Err(CapError::Aspace(AspaceError::Overlap)) if auto => {
                    va = align_up(va + len, PAGE_SIZE);
                }
                Err(e) => return Err(errno_from_cap(e)),
            }
        }
        Err(abi::ENOMEM)
    }

    /// Map the device's MMIO region. `hint == 0` — automatic VA.
    pub fn map_device(&mut self, h: Handle, hint: usize, prot: u32) -> SysResult<usize> {
        self.map_cap_region(h, hint, prot, false)
    }

    /// Map the registered framebuffer as Normal NC. `hint == 0` — automatic VA.
    pub fn map_fb(&mut self, h: Handle, hint: usize, prot: u32) -> SysResult<usize> {
        self.map_cap_region(h, hint, prot, true)
    }

    /// Shared mapper for device and framebuffer capabilities. The length comes
    /// from the object/registry, never from EL0.
    fn map_cap_region(&mut self, h: Handle, hint: usize, prot: u32, fb: bool) -> SysResult<usize> {
        if self.free_map_slot().is_none() {
            return Err(abi::ENOMEM);
        }
        let len = if fb {
            ops::fb_info(&self.cs, h, Rights::NONE)
                .map_err(errno_from_cap)?
                .map_len()
        } else {
            ops::device_info(&self.cs, h, Rights::NONE)
                .map_err(errno_from_cap)?
                .1
        };
        if len == 0 {
            return Err(abi::EINVAL);
        }
        let auto = hint == 0;
        let mut va = if auto {
            align_up(self.next_va, PAGE_SIZE)
        } else {
            if hint & (PAGE_SIZE - 1) != 0 {
                return Err(abi::EINVAL);
            }
            hint
        };
        for _ in 0..=config::MAX_MAPPINGS_PER_PROC {
            if va
                .checked_add(len)
                .map_or(true, |end| end > config::USER_VA_END)
            {
                return Err(abi::ENOMEM);
            }
            let res = if fb {
                ops::fb_map(&self.cs, h, &mut self.asp, va, prot)
            } else {
                ops::device_map(&self.cs, h, &mut self.asp, va, prot)
            };
            match res {
                Ok(mapping) => {
                    let Some(slot) = self.free_map_slot() else {
                        let _ = ops::shm_unmap(&mut self.asp, mapping);
                        return Err(abi::ENOMEM);
                    };
                    self.maps[slot] = Some(mapping);
                    if auto {
                        let end = align_up(va + len, PAGE_SIZE);
                        if end > self.next_va {
                            self.next_va = end;
                        }
                    }
                    return Ok(va);
                }
                Err(CapError::Aspace(AspaceError::Overlap)) if auto => {
                    va = align_up(va + len, PAGE_SIZE);
                }
                Err(e) => return Err(errno_from_cap(e)),
            }
        }
        Err(abi::ENOMEM)
    }

    /// Unmap a mapping created by `map_shm`. The address must match the
    /// start of the mapping.
    pub fn unmap_shm(&mut self, va: usize) -> SysResult<()> {
        let i = self
            .maps
            .iter()
            .position(|m| matches!(m, Some(x) if x.va == va))
            .ok_or(abi::EINVAL)?;
        let mapping = self.maps[i].take().ok_or(abi::EINVAL)?;
        ops::shm_unmap(&mut self.asp, mapping).map_err(errno_from_cap)
    }

    /// Anonymous memory: pages are created on first access.
    /// `hint == 0` — automatic VA selection.
    pub fn map_anon(&mut self, hint: usize, len: usize, prot: u32) -> SysResult<usize> {
        if len == 0 {
            return Err(abi::EINVAL);
        }
        let len = len
            .checked_add(PAGE_SIZE - 1)
            .map(|v| v & !(PAGE_SIZE - 1))
            .ok_or(abi::EINVAL)?;
        let auto = hint == 0;
        let mut va = if auto {
            align_up(self.next_va, PAGE_SIZE)
        } else {
            if hint & (PAGE_SIZE - 1) != 0 {
                return Err(abi::EINVAL);
            }
            hint
        };
        for _ in 0..=config::MAX_MAPPINGS_PER_PROC {
            if va
                .checked_add(len)
                .map_or(true, |end| end > config::USER_VA_END)
            {
                return Err(abi::ENOMEM);
            }
            match self.asp.map_anon(va, len, prot) {
                Ok(()) => {
                    if auto {
                        let end = va + len;
                        if end > self.next_va {
                            self.next_va = end;
                        }
                    }
                    return Ok(va);
                }
                Err(AspaceError::Overlap) if auto => va = align_up(va + len, PAGE_SIZE),
                Err(e) => return Err(errno_from_asp(e)),
            }
        }
        Err(abi::ENOMEM)
    }

    /// Unmap an anonymous range (or a shm mapping if `va` is its start).
    pub fn unmap_range(&mut self, va: usize, len: usize) -> SysResult<()> {
        if len == 0 {
            return Err(abi::EINVAL);
        }
        if let Some(mapping) = self.maps.iter().find_map(|m| m.as_ref().filter(|x| x.va == va)) {
            if len != mapping.len {
                return Err(abi::EINVAL);
            }
            return self.unmap_shm(va);
        }
        let len = len
            .checked_add(PAGE_SIZE - 1)
            .map(|v| v & !(PAGE_SIZE - 1))
            .ok_or(abi::EINVAL)?;
        self.asp.unmap(va, len).map_err(errno_from_asp)
    }

    /// Handle a user page fault (demand paging).
    pub fn handle_user_fault(&mut self, far: usize, write: bool, exec: bool) -> SysResult<()> {
        self.asp.handle_fault(far, write, exec).map_err(errno_from_asp)
    }

    pub fn write_user(&mut self, va: usize, data: &[u8]) -> SysResult<()> {
        self.asp.write_user(va, data).map_err(errno_from_asp)
    }

    /// Write to user memory regardless of `PROT_*` (loader/upcall paths).
    pub fn write_user_force(&mut self, va: usize, data: &[u8]) -> SysResult<()> {
        self.asp.write_user_force(va, data).map_err(errno_from_asp)
    }

    pub fn read_user(&mut self, va: usize, out: &mut [u8]) -> SysResult<()> {
        self.asp.read_user(va, out).map_err(errno_from_asp)
    }

    /// Check VMA permissions for a range without creating pages.
    fn check_range_prot(&self, va: usize, len: usize, prot: u32) -> SysResult<()> {
        if len == 0 {
            return Ok(());
        }
        let end = va.checked_add(len).ok_or(abi::EFAULT)?;
        let mut a = va;
        while a < end {
            let p = self.asp.vma_prot(a).ok_or(abi::EFAULT)?;
            if p & prot != prot {
                return Err(abi::EACCES);
            }
            // Move to the next page: the VMA cannot change within a single
            // page, so checking its start is enough.
            a = (a & !(PAGE_SIZE - 1)).checked_add(PAGE_SIZE).ok_or(abi::EFAULT)?;
        }
        Ok(())
    }

    pub fn check_readable(&self, va: usize, len: usize) -> SysResult<()> {
        self.check_range_prot(va, len, PROT_READ)
    }

    pub fn check_exec(&self, va: usize) -> SysResult<()> {
        if self.asp.vma_prot(va).ok_or(abi::EFAULT)? & PROT_EXEC == 0 {
            return Err(abi::EACCES);
        }
        Ok(())
    }

    /// The user stack pointer must point inside a RW VMA.
    pub fn check_stack(&self, sp: usize) -> SysResult<()> {
        if sp == 0 {
            return Err(abi::EINVAL);
        }
        let p = self.asp.vma_prot(sp - 1).ok_or(abi::EFAULT)?;
        if p & (PROT_READ | PROT_WRITE) != (PROT_READ | PROT_WRITE) {
            return Err(abi::EACCES);
        }
        Ok(())
    }

    pub fn read_user_checked(&mut self, va: usize, out: &mut [u8]) -> SysResult<()> {
        self.check_range_prot(va, out.len(), PROT_READ)?;
        self.read_user(va, out)
    }

    pub fn write_user_checked(&mut self, va: usize, data: &[u8]) -> SysResult<()> {
        self.write_user(va, data)
    }

    pub fn sync_exec(&mut self, va: usize, len: usize) {
        self.asp.sync_exec(va, len)
    }

    pub fn activate(&self) {
        self.asp.activate();
    }

    pub fn ttbr0(&self) -> u64 {
        self.asp.ttbr0()
    }

    /// Virtual address -> physical for a 4-byte word.
    pub fn resolve_u32(&mut self, va: usize, write: bool) -> SysResult<usize> {
        if va & 3 != 0 {
            return Err(abi::EINVAL);
        }
        let prot = self.asp.vma_prot(va).ok_or(abi::EFAULT)?;
        if write {
            if prot & PROT_WRITE == 0 {
                return Err(abi::EACCES);
            }
        } else if prot & PROT_READ == 0 {
            return Err(abi::EACCES);
        }
        let pa = self.asp.ensure_page(va).map_err(errno_from_asp)?;
        let _ = self.asp.translate(va).ok_or(abi::EFAULT)?;
        Ok(pa)
    }

    pub fn read_u32(&mut self, va: usize) -> SysResult<u32> {
        let pa = self.resolve_u32(va, false)?;
        Ok(unsafe { core::ptr::read_volatile(pa as *const u32) })
    }

    pub fn write_u32(&mut self, va: usize, value: u32) -> SysResult<()> {
        let pa = self.resolve_u32(va, true)?;
        unsafe { core::ptr::write_volatile(pa as *mut u32, value) };
        Ok(())
    }

    pub fn translate(&self, va: usize) -> Option<usize> {
        self.asp.translate(va).map(|(pa, _)| pa)
    }

    /// Access to the file descriptor table.
    pub fn fd_table_mut(&mut self) -> &mut FdTable {
        &mut self.fd_table
    }

    /// The process's CSpace (for cross-process capability transfer).
    fn cs_mut(&mut self) -> &mut CSpace {
        &mut self.cs
    }

    /// Current heap limit (`0` if the heap is not initialized yet).
    pub fn get_brk(&self) -> usize {
        self.brk
    }

    /// Set/get brk. `new_brk == 0` — return the current brk.
    /// Otherwise the new limit is aligned up to a page and the heap
    /// grows/shrinks by the corresponding number of anonymous pages.
    /// Returns the previous brk.
    pub fn set_brk(&mut self, new_brk: usize) -> SysResult<usize> {
        let old_brk = if self.brk == 0 {
            self.heap_start = config::USER_HEAP_BASE;
            self.brk = self.heap_start;
            self.heap_start
        } else {
            self.brk
        };

        if new_brk == 0 {
            return Ok(old_brk);
        }

        let new_brk = align_up(new_brk, PAGE_SIZE);
        let heap_limit = self.heap_start + config::USER_HEAP_MAX;
        if new_brk < self.heap_start || new_brk > heap_limit {
            return Err(abi::ENOMEM);
        }

        if new_brk > old_brk {
            self.asp
                .map_anon(old_brk, new_brk - old_brk, PROT_READ | PROT_WRITE)
                .map_err(errno_from_asp)?;
        } else if new_brk < old_brk {
            // `unmap` frees the pages and removes the range from the VMA list,
            // so on the next grow the heap is created from scratch again.
            self.asp
                .unmap(new_brk, old_brk - new_brk)
                .map_err(errno_from_asp)?;
        }
        self.brk = new_brk;
        Ok(old_brk)
    }

    /// mprotect: change memory protection over a range.
    pub fn mprotect(&mut self, va: usize, len: usize, prot: u32) -> SysResult<()> {
        self.asp.mprotect(va, len, prot).map_err(errno_from_asp)
    }

    /// Install a signal handler. Returns the previous one.
    pub fn set_signal(&mut self, sig: u32, handler: usize) -> SysResult<usize> {
        if !(1..32).contains(&sig) || sig == abi::SIGKILL {
            return Err(abi::EINVAL);
        }
        let old = self.sig_handlers[sig as usize];
        self.sig_handlers[sig as usize] = handler;
        Ok(old)
    }

    /// Signal handler (0 — SIG_DFL, 1 — SIG_IGN).
    pub fn signal_handler(&self, sig: u32) -> usize {
        self.sig_handlers.get(sig as usize).copied().unwrap_or(0)
    }

    /// Map the `sigreturn` trampoline (RX) if not present yet.
    pub fn ensure_sigrestorer(&mut self) -> SysResult<usize> {
        if self.sig_restorer {
            return Ok(super::signal::RESTORER_VA);
        }
        let va = super::signal::RESTORER_VA;
        // W^X: the page is RX, code is written bypassing permissions.
        self.asp
            .map_anon(va, PAGE_SIZE, PROT_READ | PROT_EXEC)
            .map_err(errno_from_asp)?;
        self.write_user_force(va, super::signal::RESTORER_CODE)?;
        self.sync_exec(va, super::signal::RESTORER_CODE.len());
        self.sig_restorer = true;
        Ok(va)
    }

    /// Create a guard page (PROT_NONE) directly below the stack.
    /// `stack_base` — lower bound of the stack. The page is not physically mapped:
    /// accessing it raises a page fault that `handle_fault` rejects.
    pub fn create_stack_guard(&mut self, stack_base: usize) -> SysResult<()> {
        let guard = stack_base.checked_sub(PAGE_SIZE).ok_or(abi::EINVAL)?;
        if guard < config::USER_VA_BASE {
            return Err(abi::EINVAL);
        }
        // If the range is already occupied (e.g. the stack overlaps a neighboring VMA),
        // do not create the guard page.
        if self.asp.overlaps(guard, stack_base) {
            return Ok(());
        }
        self.asp
            .map_anon(guard, PAGE_SIZE, PROT_NONE)
            .map_err(errno_from_asp)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // First unmap (this releases the pin and the object reference),
        // then the CSpace/AddressSpace fields are freed by the normal Drop.
        for slot in self.maps.iter_mut() {
            if let Some(mapping) = slot.take() {
                let _ = ops::shm_unmap(&mut self.asp, mapping);
            }
        }
    }
}

struct ProcTable {
    procs: [Option<Process>; config::MAX_PROCESSES],
}

static TABLE: SpinLock<ProcTable> = SpinLock::new(ProcTable {
    procs: [const { None }; config::MAX_PROCESSES],
});

/// tid -> pid. NO_PROC means "a kernel thread without an address space".
static BIND: [AtomicU16; config::MAX_THREADS] =
    [const { AtomicU16::new(NO_PROC) }; config::MAX_THREADS];

fn table<R>(f: impl FnOnce(&mut ProcTable) -> R) -> R {
    let d = irq_save();
    let r = {
        let mut g = TABLE.lock();
        f(&mut g)
    };
    irq_restore(d);
    r
}

/// Create a process without a parent (kernel loader, self-tests).
pub fn create() -> SysResult<u16> {
    create_with_parent(NO_PROC)
}

/// Create a child process; `parent` must exist and be alive.
pub fn create_child(parent: u16) -> SysResult<u16> {
    if !is_alive(parent)? {
        return Err(abi::ESRCH);
    }
    create_with_parent(parent)
}

fn create_with_parent(parent: u16) -> SysResult<u16> {
    let p = Process::new(parent)?;
    let pid = table(|t| -> SysResult<u16> {
        let i = t
            .procs
            .iter()
            .position(|s| s.is_none())
            .ok_or(abi::EMFILE)?;
        t.procs[i] = Some(p);
        Ok(i as u16)
    })?;
    // Initialize stdin/stdout/stderr for user processes.
    crate::syscall::vfs::init_std_fds(pid)?;
    Ok(pid)
}

/// Whether the process is alive (exists and is not a zombie yet).
pub fn is_alive(pid: u16) -> SysResult<bool> {
    if pid as usize >= config::MAX_PROCESSES {
        return Ok(false);
    }
    table(|t| {
        Ok(t.procs[pid as usize]
            .as_ref()
            .map_or(false, |p| !p.zombie))
    })
}

/// Whether `child` is a direct descendant of `parent` (including zombies).
pub fn is_child(parent: u16, child: u16) -> bool {
    if child as usize >= config::MAX_PROCESSES || parent == child {
        return false;
    }
    table(|t| {
        t.procs[child as usize]
            .as_ref()
            .map_or(false, |p| p.parent == parent)
    })
}

/// Record the process exit code (the first call wins).
pub fn set_exit_status(pid: u16, status: i64) -> SysResult<()> {
    table(|t| -> SysResult<()> {
        let p = t
            .procs
            .get_mut(pid as usize)
            .and_then(|s| s.as_mut())
            .ok_or(abi::ESRCH)?;
        if !p.exit_status_set {
            p.exit_status = status;
            p.exit_status_set = true;
        }
        Ok(())
    })
}

/// If no threads remain — turn the process into a zombie (or destroy the
/// process created by the kernel). The exit code is taken from the argument if
/// it has not been recorded by `exit_group`/`kill` yet.
fn exit_if_idle(pid: u16, code: i64) {
    let p = table(|t| -> Option<Process> {
        let slot = t.procs.get_mut(pid as usize)?;
        let p = slot.as_mut()?;
        if p.refs != 0 {
            return None;
        }
        if !p.exit_status_set {
            p.exit_status = code;
            p.exit_status_set = true;
        }
        p.zombie = true;
        if p.parent == NO_PROC {
            reparent_children(t, pid);
            t.procs[pid as usize].take()
        } else {
            None
        }
    });
    // Drop (unmapping, CSpace, page tables) — outside the lock.
    if let Some(p) = p {
        drop(p);
        reap_orphans();
    }
}

/// Turn the process into a zombie if it has no threads yet. Needed for `kill`
/// of a process that has not started its first thread yet.
pub fn zombify_if_idle(pid: u16) -> SysResult<()> {
    let p = table(|t| -> SysResult<Option<Process>> {
        let slot = t.procs.get_mut(pid as usize).ok_or(abi::ESRCH)?;
        let p = slot.as_mut().ok_or(abi::ESRCH)?;
        if p.refs != 0 {
            return Ok(None);
        }
        p.zombie = true;
        if p.parent == NO_PROC {
            reparent_children(t, pid);
            Ok(t.procs[pid as usize].take())
        } else {
            Ok(None)
        }
    })?;
    if let Some(p) = p {
        drop(p);
        reap_orphans();
    }
    Ok(())
}

/// Wake/mark as exiting all threads of the process except `skip`.
pub fn signal_threads(pid: u16, code: i64, skip: Option<usize>) {
    let mut tids = [0usize; config::MAX_THREADS];
    let mut n = 0;
    for tid in 0..config::MAX_THREADS {
        if Some(tid) == skip {
            continue;
        }
        if BIND[tid].load(Ordering::Acquire) == pid {
            tids[n] = tid;
            n += 1;
        }
    }
    for &tid in &tids[..n] {
        sched::kill_thread(tid, code);
    }
}

/// Collect a zombie child. `target == NO_PROC` — any child.
/// `Ok(None)` — there are children, but none has exited yet; `ECHILD` — no children.
pub fn try_wait(parent: u16, target: u16) -> SysResult<Option<(u16, i64)>> {
    let out = table(|t| -> SysResult<Option<(u16, i64, Process)>> {
        let mut found = false;
        for i in 0..config::MAX_PROCESSES {
            let Some(p) = t.procs[i].as_ref() else {
                continue;
            };
            if p.parent != parent {
                continue;
            }
            if target != NO_PROC && target as usize != i {
                continue;
            }
            found = true;
            if p.zombie && p.refs == 0 {
                let status = p.exit_status;
                reparent_children(t, i as u16);
                let p = t.procs[i].take().expect("child exists");
                return Ok(Some((i as u16, status, p)));
            }
        }
        if !found {
            return Err(abi::ECHILD);
        }
        Ok(None)
    })?;
    match out {
        Some((pid, status, p)) => {
            drop(p);
            reap_orphans();
            Ok(Some((pid, status)))
        }
        None => Ok(None),
    }
}

/// Children of a destroyed process become "root": when they exit,
/// their resources are freed automatically even if the parent is gone.
fn reparent_children(t: &mut ProcTable, pid: u16) {
    for p in t.procs.iter_mut().flatten() {
        if p.parent == pid {
            p.parent = NO_PROC;
        }
    }
}

/// Destroy orphaned zombies (the parent is gone). Called after
/// operations that could orphan a process.
fn reap_orphans() {
    loop {
        let p = table(|t| -> Option<Process> {
            let i = t.procs.iter().position(|s| {
                s.as_ref()
                    .map_or(false, |p| p.parent == NO_PROC && p.zombie && p.refs == 0)
            })?;
            reparent_children(t, i as u16);
            t.procs[i].take()
        });
        match p {
            Some(p) => drop(p),
            None => break,
        }
    }
}

/// Run an operation on a process (short critical section).
pub fn with<R>(pid: u16, f: impl FnOnce(&mut Process) -> R) -> SysResult<R> {
    table(|t| {
        let p = t
            .procs
            .get_mut(pid as usize)
            .and_then(|s| s.as_mut())
            .ok_or(abi::ESRCH)?;
        Ok(f(p))
    })
}

/// Same, but for methods returning `SysResult` (a wrapper over `with`:
/// two `Result` levels are flattened into one).
pub fn with_sys<R>(pid: u16, f: impl FnOnce(&mut Process) -> SysResult<R>) -> SysResult<R> {
    table(|t| {
        let p = t
            .procs
            .get_mut(pid as usize)
            .and_then(|s| s.as_mut())
            .ok_or(abi::ESRCH)?;
        f(p)
    })
}

/// Transfer a capability from the `src_pid` process's CSpace to the `dst_pid` process's CSpace.
pub fn transfer_cap(
    src_pid: u16,
    dst_pid: u16,
    h: Handle,
    rights: Rights,
    mv: bool,
) -> SysResult<Handle> {
    table(|t| -> SysResult<Handle> {
        // SAFETY: accessing two ProcTable slots through a raw pointer is the only
        // way to split `&mut` by array indices for the borrow checker.
        // The indices are checked below, and the table lock (SpinLock) is already held.
        let base: *mut [Option<Process>] = &mut t.procs;
        let src: &mut Process = unsafe {
            let slot: &mut Option<Process> = &mut (*base)[src_pid as usize];
            slot.as_mut().ok_or(abi::ESRCH)?
        };
        let dst: &mut Process = unsafe {
            let slot: &mut Option<Process> = &mut (*base)[dst_pid as usize];
            slot.as_mut().ok_or(abi::ESRCH)?
        };
        src.cs_mut().transfer(h, dst.cs_mut(), rights, mv).map_err(errno_from_cap)
    })
}

/// Destroy a process. It must have no bound threads.
pub fn destroy(pid: u16) -> SysResult<()> {
    let p = table(|t| {
        let slot = t.procs.get_mut(pid as usize).ok_or(abi::ESRCH)?;
        if slot.as_ref().ok_or(abi::ESRCH)?.refs != 0 {
            return Err(abi::EBUSY);
        }
        reparent_children(t, pid);
        Ok(t.procs[pid as usize].take())
    })?;
    // Drop (unmapping, freeing CSpace/AddressSpace) — outside the lock.
    drop(p);
    reap_orphans();
    Ok(())
}

/// Bind a thread to a process. Rebinding to the same pid is idempotent.
/// The process's TTBR0 is also stored on the thread: the scheduler activates it
/// when switching to this thread.
pub fn bind(tid: usize, pid: u16) -> SysResult<()> {
    if tid >= config::MAX_THREADS || pid as usize >= config::MAX_PROCESSES {
        return Err(abi::EINVAL);
    }
    let value = table(|t| -> SysResult<u64> {
        let old = BIND[tid].load(Ordering::Relaxed);
        if old == pid {
            return Ok(t.procs[pid as usize]
                .as_ref()
                .ok_or(abi::ESRCH)?
                .ttbr0());
        }
        let p = t
            .procs
            .get(pid as usize)
            .and_then(|s| s.as_ref())
            .ok_or(abi::ESRCH)?;
        if p.refs as usize >= config::MAX_THREADS_PER_PROC {
            return Err(abi::EAGAIN);
        }
        let ttbr0 = p.ttbr0();

        if old != NO_PROC {
            if let Some(op) = t.procs.get_mut(old as usize).and_then(|s| s.as_mut()) {
                op.refs = op.refs.saturating_sub(1);
            }
        }
        let p = t.procs[pid as usize].as_mut().ok_or(abi::ESRCH)?;
        p.refs += 1;
        BIND[tid].store(pid, Ordering::Release);
        Ok(ttbr0)
    })?;
    sched::set_thread_ttbr0(tid, value);
    Ok(())
}

pub fn bind_current(pid: u16) -> SysResult<()> {
    bind(sched::current(), pid)
}

/// Unbind a thread from its process; for the current thread immediately restore the kernel TTBR0,
/// so the address space can be destroyed safely.
fn detach(tid: usize) -> SysResult<Option<u16>> {
    if tid >= config::MAX_THREADS {
        return Err(abi::EINVAL);
    }
    let old = table(|t| {
        let prev_pid = BIND[tid].swap(NO_PROC, Ordering::AcqRel);
        if prev_pid != NO_PROC {
            if let Some(p) = t.procs.get_mut(prev_pid as usize).and_then(|s| s.as_mut()) {
                p.refs = p.refs.saturating_sub(1);
            }
        }
        prev_pid
    });
    sched::set_thread_ttbr0(tid, 0);
    if tid == sched::current() {
        mmu::activate_ttbr0(mmu::kernel_ttbr0());
    }
    Ok(if old == NO_PROC { None } else { Some(old) })
}

/// Unbind a thread from its process (without automatically destroying the process).
pub fn unbind(tid: usize) -> SysResult<()> {
    detach(tid).map(|_| ())
}

pub fn unbind_current() -> SysResult<()> {
    unbind(sched::current())
}

/// pid of the current thread (None — a kernel thread without a process).
pub fn current() -> Option<u16> {
    let tid = sched::current();
    if tid >= config::MAX_THREADS {
        return None;
    }
    let pid = BIND[tid].load(Ordering::Acquire);
    if pid == NO_PROC {
        None
    } else {
        Some(pid)
    }
}

/// Called from `sched_thread_exit`: detach and, if this was the process's last
/// thread, either leave a zombie for the parent or free the
/// kernel-created process (its address space is no longer active).
pub fn on_thread_exit(tid: usize, code: i64) {
    if let Ok(Some(pid)) = detach(tid) {
        exit_if_idle(pid, code);
    }
}

/// Translation of a 4-byte word for futex. If the thread is not bound to a
/// process, only kernel addresses (identity mapping) are allowed — the self-test
/// needs this; user addresses without a process are forbidden.
pub fn resolve_u32(uaddr: usize, write: bool) -> SysResult<usize> {
    if uaddr & 3 != 0 {
        return Err(abi::EINVAL);
    }
    match current() {
        Some(pid) => with(pid, |p| p.resolve_u32(uaddr, write))?,
        None => {
            if (config::USER_VA_BASE..config::USER_VA_END).contains(&uaddr) {
                Err(abi::EFAULT)
            } else {
                Ok(uaddr)
            }
        }
    }
}
