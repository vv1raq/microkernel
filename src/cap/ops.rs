//! Операции над объектами ядра через capability.
//!
//! Каждая операция: (1) проверяет handle, тип и права через `CSpace::lookup`,
//! (2) повторно проверяет объект под локом таблицы (между шагами он мог быть
//! уничтожен), (3) выполняет действие, (4) будит потоки уже после отпускания лока.
use super::cspace::{CSpace, Handle};
use super::object::{self, Message, ObjRef, ObjType};
use super::{CapError, Rights};
use crate::config::{self, IPC_MSG_WORDS, PAGE_SIZE};
use crate::mm::aspace::{AddressSpace, PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::mm::pmm;
use crate::sched;

/// Максимальный размер shm-региона (в страницах).
pub const SHM_MAX_PAGES: usize = 1024;

// ---------- создание объектов ----------

pub fn create_endpoint(cs: &mut CSpace, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Endpoint, 0, 0)?;
    cs.insert_new(o, rights, 0)
}

pub fn create_port(cs: &mut CSpace, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Port, 0, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Shared memory: `pages` непрерывных обнулённых страниц.
pub fn create_shm(cs: &mut CSpace, pages: usize, rights: Rights) -> Result<Handle, CapError> {
    if pages == 0 || pages > SHM_MAX_PAGES {
        return Err(CapError::BadArgs);
    }
    let base = pmm::alloc_contiguous(pages, 1).ok_or(CapError::NoMemory)?;
    match object::create(ObjType::Shm, base, pages) {
        Ok(o) => cs.insert_new(o, rights, 0), // при ошибке discard вернёт страницы в PMM
        Err(e) => {
            pmm::free_contiguous(base, pages);
            Err(e)
        }
    }
}

/// Объект-дескриптор процесса (жизненным циклом процесса управляет этап 4/proc).
pub fn create_process(cs: &mut CSpace, pid: usize, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Process, pid, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Объект-дескриптор потока.
pub fn create_thread(cs: &mut CSpace, tid: usize, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Thread, tid, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Идентификатор, записанный в Process/Thread-объекте.
pub fn object_id(cs: &CSpace, h: Handle, ty: ObjType) -> Result<usize, CapError> {
    if ty != ObjType::Process && ty != ObjType::Thread {
        return Err(CapError::BadArgs);
    }
    let c = cs.lookup(h, ty, Rights::NONE)?;
    object::with(|t| t.typed(c.obj, ty))
}

// ---------- Port ----------

/// Режим ожидания приёма.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wait {
    /// Не ждать: пустая очередь -> `QueueEmpty`.
    Poll,
    /// Ждать сколько потребуется.
    Forever,
    /// Ждать не дольше n тиков -> `Timeout`.
    Ticks(u64),
}

/// Отправить сообщение без ожидания (`QueueFull`, если очередь полна).
pub fn port_send(cs: &CSpace, h: Handle, words: &[u64]) -> Result<(), CapError> {
    port_send_wait(cs, h, words, Wait::Poll)
}

/// Отправить сообщение; при полной очереди ждать места согласно `wait`.
/// Badge берётся из capability отправителя.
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

/// Принять сообщение.
pub fn port_recv(cs: &CSpace, h: Handle, wait: Wait) -> Result<Message, CapError> {
    let me = sched::current();
    let register = wait != Wait::Poll;
    let deadline = match wait {
        Wait::Ticks(n) => sched::ticks().saturating_add(n),
        _ => 0,
    };
    let mut last_obj: Option<ObjRef> = None;
    let res = loop {
        // capability перепроверяется на каждой итерации: порт могли уничтожить
        // или capability отозвать, пока мы спали
        let cap = match cs.lookup(h, ObjType::Port, Rights::RECV) {
            Ok(c) => c,
            Err(e) => break Err(e),
        };
        last_obj = Some(cap.obj);
        let got = object::with(|t| -> Result<(Option<Message>, Option<usize>), CapError> {
            let p = t.port_mut(cap.obj)?;
            if let Some(m) = p.pop() {
                // место освободилось — разбудить одного ждущего отправителя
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
                // просыпаемся по тику либо раньше — по wake от отправителя
                sched::sleep_ticks(1);
            }
            Wait::Poll => {}
        }
    };
    if register {
        if let Some(o) = last_obj {
            // убрать себя из очереди ожидания (если порт ещё жив)
            let _ = object::with(|t| -> Result<(), CapError> {
                t.port_mut(o)?.waiter.remove(me);
                Ok(())
            });
        }
    }
    res
}

/// Сколько сообщений лежит в очереди порта.
pub fn port_pending(cs: &CSpace, h: Handle) -> Result<usize, CapError> {
    let cap = cs.lookup(h, ObjType::Port, Rights::NONE)?;
    object::with(|t| t.port_mut(cap.obj).map(|p| p.len()))
}

// ---------- Notification (уведомления/события) ----------

pub fn create_notification(cs: &mut CSpace, rights: Rights) -> Result<Handle, CapError> {
    let o = object::create(ObjType::Notification, 0, 0)?;
    cs.insert_new(o, rights, 0)
}

/// Установить биты уведомления (логическое ИЛИ) и разбудить ждущих.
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

/// Дождаться любого из битов `mask` (mask == 0 — любой), вернуть и сбросить
/// сработавшие биты.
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

// ---------- Device (MMIO + IRQ для EL0-драйверов) ----------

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

/// (физический базовый адрес, размер, INTID) устройства.
pub fn device_info(cs: &CSpace, h: Handle, need: Rights) -> Result<(usize, usize, u32), CapError> {
    let cap = cs.lookup(h, ObjType::Device, need)?;
    object::with(|t| {
        let d = t.device_mut(cap.obj)?;
        Ok((d.base, d.size, d.irq))
    })
}

/// Отобразить MMIO-регион устройства в адресное пространство (device-память).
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
        t.retain(cap.obj, Some(cap.epoch))?;
        let d = t.device_mut(cap.obj)?;
        Ok((d.base, d.size))
    })?;
    match asp.map_phys(va, base, size, prot, true) {
        Ok(()) => Ok(ShmMapping { obj: cap.obj, va, len: size }),
        Err(e) => {
            unpin(cap.obj);
            Err(e.into())
        }
    }
}

// ---------- Endpoint (очереди ожидания для синхронного IPC) ----------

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

/// Поставить поток в очередь ожидания endpoint (отправителей или получателей).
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

/// Взять первый ожидающий поток (FIFO).
pub fn endpoint_dequeue(cs: &CSpace, h: Handle, d: Dir) -> Result<Option<usize>, CapError> {
    let cap = cs.lookup(h, ObjType::Endpoint, dir_right(d))?;
    object::with(|t| {
        let e = t.ep_mut(cap.obj)?;
        let q = if d == Dir::Send { &mut e.send_q } else { &mut e.recv_q };
        Ok(q.pop())
    })
}

// ---------- Shared memory ----------

/// Токен отображения. Хранится у процесса; нужен для `shm_unmap`.
/// Пока токен жив, регион закреплён (pin): destroy вернёт `Busy`, а при
/// закрытии всех capability страницы не освободятся.
#[derive(Clone, Copy, Debug)]
pub struct ShmMapping {
    pub obj: ObjRef,
    pub va: usize,
    pub len: usize,
}

/// Отобразить shm в адресное пространство. Права prot должны быть покрыты
/// правами capability: READ/WRITE/EXEC соответственно, плюс MAP.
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
    // закрепить регион: +1 pin и +1 ссылка (объект переживёт закрытие capability)
    let (base, pages) = object::with(|t| -> Result<(usize, usize), CapError> {
        t.retain(cap.obj, Some(cap.epoch))?;
        let s = t.shm_mut(cap.obj)?;
        s.pins += 1;
        Ok((s.base, s.pages))
    })?;
    let len = pages * PAGE_SIZE;
    match asp.map_phys(va, base, len, prot, false) {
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

/// Снять отображение и открепить регион.
pub fn shm_unmap(asp: &mut AddressSpace, m: ShmMapping) -> Result<(), CapError> {
    asp.unmap(m.va, m.len)?;
    unpin(m.obj);
    Ok(())
}

/// Физический адрес и размер региона (для ядра/драйверов; память identity-mapped).
pub fn shm_phys(cs: &CSpace, h: Handle, need: Rights) -> Result<(usize, usize), CapError> {
    let cap = cs.lookup(h, ObjType::Shm, need)?;
    object::with(|t| t.shm_mut(cap.obj).map(|s| (s.base, s.pages * PAGE_SIZE)))
}

// ---------- диагностика ----------

/// Убрать завершившийся поток из очередей портов (endpoint-очереди чистит
/// `ipc::thread_exit`, futex — свой модуль).
pub fn thread_exit(tid: usize) {
    if tid >= config::MAX_THREADS {
        return;
    }
    // Очереди неиспользуемых портов пусты, поэтому проверять `used` не нужно.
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

/// Сводка по таблице объектов: (живых объектов, максимум).
pub fn object_stats() -> (usize, usize) {
    (object::live_count(), config::MAX_KERNEL_OBJECTS)
}
