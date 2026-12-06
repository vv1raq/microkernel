//! Таблица процессов syscall-слоя.
//!
//! Процесс = CSpace (capability) + AddressSpace (страницы) + токены
//! отображений shm. Поток связывается с процессом через `bind`; системные
//! вызовы работают с CSpace/AddressSpace текущего потока. Несколько потоков
//! могут быть привязаны к одному процессу — они разделяют shm и futex.
//!
//! Блокировки: PROC -> OBJECTS (ops) -> PMM. Под локом таблицы нельзя
//! блокироваться, поэтому `futex_wait` берёт процесс только для перевода
//! адреса, а затем ждёт уже без него.
use super::{abi, errno_from_asp, errno_from_cap, SysResult};
use crate::cap::cspace::{CSpace, Handle};
use crate::cap::ops::{self, ShmMapping};
use crate::cap::{CapError, Rights};
use crate::config::{self, PAGE_SIZE};
use crate::mm::aspace::{AddressSpace, AspaceError, PROT_READ, PROT_WRITE};
use crate::mm::range::align_up;
use crate::sched;
use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicU16, Ordering};

pub const NO_PROC: u16 = u16::MAX;

pub struct Process {
    cs: CSpace,
    asp: AddressSpace,
    maps: [Option<ShmMapping>; config::MAX_MAPPINGS_PER_PROC],
    /// Следующий свободный VA для отображений без подсказки.
    next_va: usize,
    /// Сколько потоков привязано (защищено локом таблицы).
    refs: u32,
}

impl Process {
    fn new() -> SysResult<Self> {
        let asp = AddressSpace::new().map_err(errno_from_asp)?;
        Ok(Self {
            cs: CSpace::new(),
            asp,
            maps: [None; config::MAX_MAPPINGS_PER_PROC],
            next_va: config::USER_MMAP_BASE,
            refs: 0,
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

    /// Отобразить shm. `hint == 0` — автоматический поиск свободного VA.
    /// Возвращает выбранный виртуальный адрес.
    pub fn map_shm(&mut self, h: Handle, hint: usize, prot: u32) -> SysResult<usize> {
        if self.free_map_slot().is_none() {
            return Err(abi::ENOMEM);
        }
        // Размер берём у объекта; заодно проверяются handle и тип.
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

        // При автоматическом выборе VMA-таблица процесса ограничена, поэтому
        // перебираем не больше числа возможных пересечений.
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
                    let end = align_up(va + len, PAGE_SIZE);
                    if end > self.next_va {
                        self.next_va = end;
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

    /// Снять отображение, созданное `map_shm`. Адрес должен совпадать с
    /// началом отображения.
    pub fn unmap_shm(&mut self, va: usize) -> SysResult<()> {
        let i = self
            .maps
            .iter()
            .position(|m| matches!(m, Some(x) if x.va == va))
            .ok_or(abi::EINVAL)?;
        let mapping = self.maps[i].take().ok_or(abi::EINVAL)?;
        ops::shm_unmap(&mut self.asp, mapping).map_err(errno_from_cap)
    }

    /// Виртуальный адрес -> физический для 4-байтного слова.
    pub fn resolve_u32(&self, va: usize, write: bool) -> SysResult<usize> {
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
        self.asp.translate(va).map(|(pa, _)| pa).ok_or(abi::EFAULT)
    }

    pub fn read_u32(&self, va: usize) -> SysResult<u32> {
        let pa = self.resolve_u32(va, false)?;
        Ok(unsafe { core::ptr::read_volatile(pa as *const u32) })
    }

    pub fn write_u32(&self, va: usize, value: u32) -> SysResult<()> {
        let pa = self.resolve_u32(va, true)?;
        unsafe { core::ptr::write_volatile(pa as *mut u32, value) };
        Ok(())
    }

    pub fn translate(&self, va: usize) -> Option<usize> {
        self.asp.translate(va).map(|(pa, _)| pa)
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Сначала снимаем отображения (это отпускает pin и ссылку объекта),
        // затем поля CSpace/AddressSpace освобождаются обычным Drop.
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

/// tid -> pid. NO_PROC означает «поток ядра без адресного пространства».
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

/// Создать процесс (без привязки потоков).
pub fn create() -> SysResult<u16> {
    let p = Process::new()?;
    table(|t| {
        let i = t
            .procs
            .iter()
            .position(|s| s.is_none())
            .ok_or(abi::EMFILE)?;
        t.procs[i] = Some(p);
        Ok(i as u16)
    })
}

/// Выполнить операцию над процессом (короткая критическая секция).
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

/// Разрушить процесс. Требуется, чтобы на него не было привязанных потоков.
pub fn destroy(pid: u16) -> SysResult<()> {
    let p = table(|t| {
        let slot = t.procs.get_mut(pid as usize).ok_or(abi::ESRCH)?;
        if slot.as_ref().ok_or(abi::ESRCH)?.refs != 0 {
            return Err(abi::EBUSY);
        }
        Ok(slot.take())
    })?;
    // Drop (снятие отображений, освобождение CSpace/AddressSpace) — вне лока.
    drop(p);
    Ok(())
}

/// Привязать поток к процессу. Повторная привязка к тому же pid идемпотентна.
pub fn bind(tid: usize, pid: u16) -> SysResult<()> {
    if tid >= config::MAX_THREADS || pid as usize >= config::MAX_PROCESSES {
        return Err(abi::EINVAL);
    }
    table(|t| {
        let old = BIND[tid].load(Ordering::Relaxed);
        if old == pid {
            return Ok(());
        }
        if t.procs.get(pid as usize).and_then(|s| s.as_ref()).is_none() {
            return Err(abi::ESRCH);
        }
        if old != NO_PROC {
            if let Some(op) = t.procs.get_mut(old as usize).and_then(|s| s.as_mut()) {
                op.refs = op.refs.saturating_sub(1);
            }
        }
        let p = t.procs[pid as usize].as_mut().ok_or(abi::ESRCH)?;
        p.refs += 1;
        BIND[tid].store(pid, Ordering::Release);
        Ok(())
    })
}

pub fn bind_current(pid: u16) -> SysResult<()> {
    bind(sched::current(), pid)
}

/// Отвязать поток от процесса.
pub fn unbind(tid: usize) -> SysResult<()> {
    if tid >= config::MAX_THREADS {
        return Err(abi::EINVAL);
    }
    table(|t| {
        let old = BIND[tid].swap(NO_PROC, Ordering::AcqRel);
        if old != NO_PROC {
            if let Some(p) = t.procs.get_mut(old as usize).and_then(|s| s.as_mut()) {
                p.refs = p.refs.saturating_sub(1);
            }
        }
        Ok(())
    })
}

pub fn unbind_current() -> SysResult<()> {
    unbind(sched::current())
}

/// pid текущего потока (None — поток ядра без процесса).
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

/// Вызывается из `sched_thread_exit`, чтобы не оставить «висящую» привязку.
pub fn on_thread_exit(tid: usize) {
    let _ = unbind(tid);
}

/// Перевод 4-байтного слова для futex. Если поток не привязан к процессу,
/// разрешаются только адреса ядра (identity mapping) — это нужно самотесту;
/// пользовательские адреса без процесса запрещены.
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
