//! Operations on kernel objects through capabilities.
//!
//! Every operation: (1) checks the handle, type and rights via `CSpace::lookup`,
//! (2) rechecks the object under the table lock (it could have been destroyed
//! between the steps), (3) performs the action, (4) wakes threads only after the lock is released.
use super::cspace::{CSpace, Handle};
use super::object::{self, Message, ObjRef, ObjType};
use super::{CapError, Rights};
use crate::config::{self, IPC_MSG_WORDS, PAGE_SIZE};
use crate::mm::aspace::{AddressSpace, PhysMemAttr, PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::mm::pmm;
use crate::sched;

/// Maximum size of an shm region (in pages).
pub const SHM_MAX_PAGES: usize = 1024;

// ---------- object creation ----------

pub fn create_endpoint(cs: &mut CSpace, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Endpoint, 0, 0)?;
    cs.insert_new(o, rights, 0)
}

pub fn create_port(cs: &mut CSpace, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Port, 0, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Shared memory: `pages` contiguous zeroed pages.
pub fn create_shm(cs: &mut CSpace, pages: usize, rights: Rights) -> Result<Handle, CapError> {
    if pages == 0 || pages > SHM_MAX_PAGES {
        return Err(CapError::BadArgs);
    }
    let base = pmm::alloc_contiguous(pages, 1).ok_or(CapError::NoMemory)?;
    match object::create(ObjType::Shm, base, pages) {
        Ok(o) => cs.insert_new(o, rights, 0), // on error discard returns the pages to the PMM
        Err(e) => {
            pmm::free_contiguous(base, pages);
            Err(e)
        }
    }
}

/// Process descriptor object (the process lifecycle is managed by stage 4/proc).
pub fn create_process(cs: &mut CSpace, pid: usize, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Process, pid, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Thread descriptor object.
pub fn create_thread(cs: &mut CSpace, tid: usize, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Thread, tid, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Identifier stored in a Process/Thread object.
pub fn object_id(cs: &CSpace, h: Handle, ty: ObjType) -> Result<usize, CapError> {
    if ty != ObjType::Process && ty != ObjType::Thread {
        return Err(CapError::BadArgs);
    }
    let c = cs.lookup(h, ty, Rights::NONE)?;
    object::with(|t| t.typed(c.obj, ty))
}

// ---------- Port ----------

/// Wait mode for receiving.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wait {
    /// Do not wait: empty queue -> `QueueEmpty`.
    Poll,
    /// Wait as long as needed.
    Forever,
    /// Wait no longer than n ticks -> `Timeout`.
    Ticks(u64),
}

/// Send a message without waiting (`QueueFull` if the queue is full).
pub fn port_send(cs: &CSpace, h: Handle, words: &[u64]) -> Result<(), CapError> {
    port_send_wait(cs, h, words, Wait::Poll)
}

/// Send a message; if the queue is full, wait for space according to `wait`.
/// The badge is taken from the sender's capability.
pub fn port_send_wait(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<(), CapError> {
    if words.len() > IPC_MSG_WORDS {
        return Err(CapError::BadArgs);
    }
    let me = sched::current();
    let register = wait != Wait::Poll;
    let deadline = match wait {
        Wait::Ticks(n) => sched::ticks().saturating_add(n),
        _ => 0,
    };
    let mut last_obj: Option<ObjRef> = None;
    let res = loop {
        let cap = match cs.lookup(h, ObjType::Port, Rights::SEND) {
            Ok(c) => c,
            Err(e) => break Err(e),
        };
        last_obj = Some(cap.obj);
        let mut m = Message::ZERO;
        m.badge = cap.badge;
        m.len = words.len();
        m.words[..words.len()].copy_from_slice(words);
        let r = object::with(|t| -> Result<Option<Option<usize>>, CapError> {
            let p = t.port_mut(cap.obj)?;
            if p.push(m) {
                return Ok(Some(p.waiter.pop()));
            }
            if !register {
                return Err(CapError::QueueFull);
            }
            if !p.send_waiter.push(me) {
                return Err(CapError::Busy);
            }
            Ok(None)
        });
        match r {
            Ok(Some(woken)) => {
                if let Some(tid) = woken {
                    sched::wake(tid);
                }
                break Ok(());
            }
            Err(e) => break Err(e),
            Ok(None) => {}
        }
        match wait {
            Wait::Forever => sched::block_current(),
            Wait::Ticks(_) => {
                if sched::ticks() >= deadline {
                    break Err(CapError::Timeout);
                }
                sched::sleep_ticks(1);
            }
            Wait::Poll => {}
        }
    };
    if register {
        if let Some(o) = last_obj {
            let _ = object::with(|t| -> Result<(), CapError> {
                t.port_mut(o)?.send_waiter.remove(me);
                Ok(())
            });
        }
    }
    res
}

/// Accept a message.
pub fn port_recv(cs: &CSpace, h: Handle, wait: Wait) -> Result<Message, CapError> {
    let me = sched::current();
    let register = wait != Wait::Poll;
    let deadline = match wait {
        Wait::Ticks(n) => sched::ticks().saturating_add(n),
        _ => 0,
    };
    let mut last_obj: Option<ObjRef> = None;
    let res = loop {
        // the capability is rechecked on every iteration: the port could have been destroyed
        // or the capability revoked while we were sleeping
        let cap = match cs.lookup(h, ObjType::Port, Rights::RECV) {
            Ok(c) => c,
            Err(e) => break Err(e),
        };
        last_obj = Some(cap.obj);
        let got = object::with(|t| -> Result<(Option<Message>, Option<usize>), CapError> {
            let p = t.port_mut(cap.obj)?;
            if let Some(m) = p.pop() {
                // space has been freed — wake one waiting sender
                return Ok((Some(m), p.send_waiter.pop()));
            }
            if !register {
                return Err(CapError::QueueEmpty);
            }
            if !p.waiter.push(me) {
                return Err(CapError::Busy);
            }
            Ok((None, None))
        });
        match got {
            Ok((Some(m), woken)) => {
                if let Some(tid) = woken {
                    sched::wake(tid);
                }
                break Ok(m);
            }
            Err(e) => break Err(e),
            Ok((None, _)) => {}
        }
        match wait {
            Wait::Forever => sched::block_current(),
            Wait::Ticks(_) => {
                if sched::ticks() >= deadline {
                    break Err(CapError::Timeout);
                }
                // wake on a tick or earlier — on a wake from the sender
                sched::sleep_ticks(1);
            }
            Wait::Poll => {}
        }
    };
    if register {
        if let Some(o) = last_obj {
            // remove ourselves from the wait queue (if the port is still alive)
            let _ = object::with(|t| -> Result<(), CapError> {
                t.port_mut(o)?.waiter.remove(me);
                Ok(())
            });
        }
    }
    res
}

/// How many messages are in the port queue.
pub fn port_pending(cs: &CSpace, h: Handle) -> Result<usize, CapError> {
    let cap = cs.lookup(h, ObjType::Port, Rights::NONE)?;
    object::with(|t| t.port_mut(cap.obj).map(|p| p.len()))
}

// ---------- Notification (notifications/events) ----------

pub fn create_notification(cs: &mut CSpace, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Notification, 0, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Set the notification bits (logical OR) and wake the waiters.
pub fn notify_signal(cs: &CSpace, h: Handle, bits: u64) -> Result<(), CapError> {
    let cap = cs.lookup(h, ObjType::Notification, Rights::SEND)?;
    let mut wake = [0u16; config::WAIT_QUEUE_LEN];
    let mut n = 0usize;
    object::with(|t| -> Result<(), CapError> {
        let p = t.notif_mut(cap.obj)?;
        p.bits |= bits;
        while n < wake.len() {
            match p.waiter.pop() {
                Some(tid) => {
                    wake[n] = tid as u16;
                    n += 1;
                }
                None => break,
            }
        }
        Ok(())
    })?;
    for i in 0..n {
        sched::wake(wake[i] as usize);
    }
    Ok(())
}

/// Wait for any of the `mask` bits (mask == 0 — any), return and clear
/// the bits that fired.
pub fn notify_wait(cs: &CSpace, h: Handle, mask: u64, wait: Wait) -> Result<u64, CapError> {
    let me = sched::current();
    let register = wait != Wait::Poll;
    let deadline = match wait {
        Wait::Ticks(n) => sched::ticks().saturating_add(n),
        _ => 0,
    };
    let mask = if mask == 0 { u64::MAX } else { mask };
    let mut last_obj: Option<ObjRef> = None;
    let res = loop {
        let cap = match cs.lookup(h, ObjType::Notification, Rights::RECV) {
            Ok(c) => c,
            Err(e) => break Err(e),
        };
        last_obj = Some(cap.obj);
        let got = object::with(|t| -> Result<Option<u64>, CapError> {
            let p = t.notif_mut(cap.obj)?;
            let matched = p.bits & mask;
            if matched != 0 {
                p.bits &= !matched;
                return Ok(Some(matched));
            }
            if !register {
                return Err(CapError::WouldBlock);
            }
            if !p.waiter.push(me) {
                return Err(CapError::Busy);
            }
            Ok(None)
        });
        match got {
            Ok(Some(bits)) => break Ok(bits),
            Err(e) => break Err(e),
            Ok(None) => {}
        }
        match wait {
            Wait::Forever => sched::block_current(),
            Wait::Ticks(_) => {
                if sched::ticks() >= deadline {
                    break Err(CapError::Timeout);
                }
                sched::sleep_ticks(1);
            }
            Wait::Poll => {}
        }
    };
    if register {
        if let Some(o) = last_obj {
            let _ = object::with(|t| -> Result<(), CapError> {
                t.notif_mut(o)?.waiter.remove(me);
                Ok(())
            });
        }
    }
    res
}

// ---------- Device (MMIO + IRQ for EL0 drivers) ----------

pub fn create_device(cs: &mut CSpace, base: usize, size: usize, irq: u32, rights: Rights) -> Result<Handle, CapError> {
    if size == 0 || base & (PAGE_SIZE - 1) != 0 || size & (PAGE_SIZE - 1) != 0 {
        return Err(CapError::BadArgs);
    }
    let o = object::create(ObjType::Device, base, size)?;
    let h = cs.insert_new(o, rights, 0)?;
    object::with(|t| -> Result<(), CapError> {
        t.device_mut(o)?.irq = irq;
        Ok(())
    })?;
    Ok(h)
}

/// Capability for the registered boot framebuffer. This is the only way to
/// obtain a mapping capability for RAM: `create_device` keeps rejecting RAM,
/// and the exact `[pa, pa + size)` range is checked against the registry here.
pub fn create_framebuffer(cs: &mut CSpace, base: usize, size: usize, rights: Rights) -> Result<Handle, CapError> {
    let info = crate::fb::info().ok_or(CapError::BadArgs)?;
    if !info.is_valid() || !info.contains_exact(base, size) {
        return Err(CapError::BadArgs);
    }
    let o = object::create(ObjType::Device, base, size)?;
    let h = cs.insert_new(o, rights, 0)?;
    object::with(|t| -> Result<(), CapError> {
        let d = t.device_mut(o)?;
        d.irq = 0;
        d.is_fb = true;
        Ok(())
    })?;
    Ok(h)
}

/// (physical base address, size, INTID) of the device.
pub fn device_info(cs: &CSpace, h: Handle, need: Rights) -> Result<(usize, usize, u32), CapError> {
    let cap = cs.lookup(h, ObjType::Device, need)?;
    object::with(|t| {
        let d = t.device_mut(cap.obj)?;
        Ok((d.base, d.size, d.irq))
    })
}

/// Map the device's MMIO region into an address space (device memory).
pub fn device_map(cs: &CSpace, h: Handle, asp: &mut AddressSpace, va: usize, prot: u32) -> Result<ShmMapping, CapError> {
    let mut need = Rights::MAP;
    if prot & PROT_READ != 0 {
        need = need | Rights::READ;
    }
    if prot & PROT_WRITE != 0 {
        need = need | Rights::WRITE;
    }
    let cap = cs.lookup(h, ObjType::Device, need)?;
    let (base, size) = object::with(|t| -> Result<(usize, usize), CapError> {
        let (base, size, is_fb) = {
            let d = t.device_mut(cap.obj)?;
            (d.base, d.size, d.is_fb)
        };
        // The framebuffer must use `fb_map` (Normal NC), never Device memory:
        // Device-nGnRnE rejects the unaligned/vector stores a framebuffer
        // writer emits.
        if is_fb {
            return Err(CapError::WrongType);
        }
        t.retain(cap.obj, Some(cap.epoch))?;
        Ok((base, size))
    })?;
    match asp.map_phys(va, base, size, prot, PhysMemAttr::Device) {
        Ok(()) => Ok(ShmMapping { obj: cap.obj, va, len: size }),
        Err(e) => {
            unpin(cap.obj);
            Err(e.into())
        }
    }
}

/// Geometry of the registered framebuffer through an fb capability. Both the
/// capability type marker and the exact registered range are rechecked.
pub fn fb_info(cs: &CSpace, h: Handle, need: Rights) -> Result<crate::fb::FramebufferInfo, CapError> {
    let cap = cs.lookup(h, ObjType::Device, need)?;
    let info = crate::fb::info().ok_or(CapError::BadArgs)?;
    object::with(|t| {
        let d = t.device_mut(cap.obj)?;
        if !d.is_fb || !info.contains_exact(d.base, d.size) {
            return Err(CapError::WrongType);
        }
        Ok(info)
    })
}

/// Map exactly the registered framebuffer as `NormalNc`. No address or length
/// is taken from EL0, so a sub-range or a shifted window cannot be requested.
pub fn fb_map(cs: &CSpace, h: Handle, asp: &mut AddressSpace, va: usize, prot: u32) -> Result<ShmMapping, CapError> {
    let mut need = Rights::MAP;
    if prot & PROT_READ != 0 {
        need = need | Rights::READ;
    }
    if prot & PROT_WRITE != 0 {
        need = need | Rights::WRITE;
    }
    // A framebuffer is a data surface: execution from it is never allowed.
    if prot & PROT_EXEC != 0 {
        return Err(CapError::BadArgs);
    }
    let cap = cs.lookup(h, ObjType::Device, need)?;
    let info = crate::fb::info().ok_or(CapError::BadArgs)?;
    if !info.is_valid() {
        return Err(CapError::BadArgs);
    }
    let (base, size) = object::with(|t| -> Result<(usize, usize), CapError> {
        let (base, size, is_fb) = {
            let d = t.device_mut(cap.obj)?;
            (d.base, d.size, d.is_fb)
        };
        if !is_fb || !info.contains_exact(base, size) {
            return Err(CapError::WrongType);
        }
        t.retain(cap.obj, Some(cap.epoch))?;
        Ok((base, size))
    })?;
    // Final gate: only the registry's exact region, only Normal NC.
    if !info.contains_exact(base, size) {
        unpin(cap.obj);
        return Err(CapError::BadArgs);
    }
    match asp.map_phys(va, base, info.map_len(), prot, PhysMemAttr::NormalNc) {
        Ok(()) => Ok(ShmMapping { obj: cap.obj, va, len: info.map_len() }),
        Err(e) => {
            unpin(cap.obj);
            Err(e.into())
        }
    }
}

// ---------- Endpoint (wait queues for synchronous IPC) ----------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Dir {
    Send,
    Recv,
}

fn dir_right(d: Dir) -> Rights {
    match d {
        Dir::Send => Rights::SEND,
        Dir::Recv => Rights::RECV,
    }
}

/// Put the thread into the endpoint wait queue (senders or receivers).
pub fn endpoint_enqueue(cs: &CSpace, h: Handle, d: Dir, tid: usize) -> Result<(), CapError> {
    let cap = cs.lookup(h, ObjType::Endpoint, dir_right(d))?;
    object::with(|t| {
        let e = t.ep_mut(cap.obj)?;
        let q = if d == Dir::Send { &mut e.send_q } else { &mut e.recv_q };
        if q.push(tid) {
            Ok(())
        } else {
            Err(CapError::QueueFull)
        }
    })
}

/// Take the first waiting thread (FIFO).
pub fn endpoint_dequeue(cs: &CSpace, h: Handle, d: Dir) -> Result<Option<usize>, CapError> {
    let cap = cs.lookup(h, ObjType::Endpoint, dir_right(d))?;
    object::with(|t| {
        let e = t.ep_mut(cap.obj)?;
        let q = if d == Dir::Send { &mut e.send_q } else { &mut e.recv_q };
        Ok(q.pop())
    })
}

// ---------- Shared memory ----------

/// Mapping token. Stored by the process; needed for `shm_unmap`.
/// While the token is alive the region is pinned: destroy returns `Busy`, and when
/// all capabilities are closed the pages are not freed.
#[derive(Clone, Copy, Debug)]
pub struct ShmMapping {
    pub obj: ObjRef,
    pub va: usize,
    pub len: usize,
}

/// Map shm into an address space. The prot rights must be covered by the
/// capability's rights: READ/WRITE/EXEC respectively, plus MAP.
pub fn shm_map(cs: &CSpace, h: Handle, asp: &mut AddressSpace, va: usize, prot: u32) -> Result<ShmMapping, CapError> {
    let mut need = Rights::MAP;
    if prot & PROT_READ != 0 {
        need = need | Rights::READ;
    }
    if prot & PROT_WRITE != 0 {
        need = need | Rights::WRITE;
    }
    if prot & PROT_EXEC != 0 {
        need = need | Rights::EXEC;
    }
    let cap = cs.lookup(h, ObjType::Shm, need)?;
    // pin the region: +1 pin and +1 reference (the object outlives the capability being closed)
    let (base, pages) = object::with(|t| -> Result<(usize, usize), CapError> {
        t.retain(cap.obj, Some(cap.epoch))?;
        let s = t.shm_mut(cap.obj)?;
        s.pins += 1;
        Ok((s.base, s.pages))
    })?;
    let len = pages * PAGE_SIZE;
    match asp.map_phys(va, base, len, prot, PhysMemAttr::Normal) {
        Ok(()) => Ok(ShmMapping { obj: cap.obj, va, len }),
        Err(e) => {
            unpin(cap.obj);
            Err(e.into())
        }
    }
}

fn unpin(o: ObjRef) {
    let c = object::with(|t| {
        if let Ok(s) = t.shm_mut(o) {
            s.pins = s.pins.saturating_sub(1);
        }
        t.release(o)
    });
    if let Some(c) = c {
        c.run();
    }
}

/// Unmap and unpin the region.
pub fn shm_unmap(asp: &mut AddressSpace, m: ShmMapping) -> Result<(), CapError> {
    asp.unmap(m.va, m.len)?;
    unpin(m.obj);
    Ok(())
}

/// Physical address and size of the region (for the kernel/drivers; memory is identity-mapped).
pub fn shm_phys(cs: &CSpace, h: Handle, need: Rights) -> Result<(usize, usize), CapError> {
    let cap = cs.lookup(h, ObjType::Shm, need)?;
    object::with(|t| t.shm_mut(cap.obj).map(|s| (s.base, s.pages * PAGE_SIZE)))
}

// ---------- diagnostics ----------

/// Remove an exited thread from the port queues (endpoint queues are cleaned by
/// `ipc::thread_exit`, futex — by its own module).
pub fn thread_exit(tid: usize) {
    if tid >= config::MAX_THREADS {
        return;
    }
    // The queues of unused ports are empty, so there is no need to check `used`.
    object::with(|t| {
        for p in t.ports.iter_mut() {
            p.waiter.remove(tid);
            p.send_waiter.remove(tid);
        }
        for n in t.notifs.iter_mut() {
            n.waiter.remove(tid);
        }
    });
}

/// Summary of the object table: (live objects, maximum).
pub fn object_stats() -> (usize, usize) {
    (object::live_count(), config::MAX_KERNEL_OBJECTS)
}
