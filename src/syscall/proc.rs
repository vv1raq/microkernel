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
use crate::cap::object::Message;
use crate::cap::ops::{self, ShmMapping, Wait};
use crate::cap::{CapError, Rights};
use crate::config::{self, PAGE_SIZE};
use crate::mm::aspace::{AddressSpace, AspaceError, PROT_READ, PROT_WRITE};
use crate::mm::mmu;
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

    // ---------- capability / IPC через процесс ----------

    /// Создать endpoint capability в CSpace процесса.
    pub fn create_endpoint(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_endpoint(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Закрыть endpoint capability.
    pub fn close_endpoint(&mut self, h: Handle) -> SysResult<()> {
        self.cs.close(h).map_err(errno_from_cap)
    }

    /// Создать копию capability с нужными правами.
    pub fn cap_dup(&mut self, h: Handle, rights: Rights) -> SysResult<Handle> {
        self.cs.dup(h, rights).map_err(errno_from_cap)
    }

    /// Создать capability с чужим badge.
    pub fn cap_mint(&mut self, h: Handle, rights: Rights, badge: u64) -> SysResult<Handle> {
        self.cs.mint(h, rights, badge).map_err(errno_from_cap)
    }

    /// Отозвать все другие capability на объект.
    pub fn cap_revoke(&mut self, h: Handle) -> SysResult<()> {
        self.cs.revoke(h).map_err(errno_from_cap)
    }

    /// Отправить сообщение через endpoint (wait решает, блокировать ли).
    pub fn send(&mut self, h: Handle, words: &[u64], wait: Wait) -> SysResult<()> {
        crate::cap::ipc::send(&mut self.cs, h, words, wait).map_err(errno_from_cap)
    }

    /// Принять сообщение.
    pub fn recv(&mut self, h: Handle, wait: Wait) -> SysResult<Message> {
        crate::cap::ipc::recv(&mut self.cs, h, wait).map_err(errno_from_cap)
    }

    /// Запрос-ответ: отправить и ждать reply.
    pub fn call(&mut self, h: Handle, words: &[u64], wait: Wait) -> SysResult<Message> {
        crate::cap::ipc::call(&mut self.cs, h, words, wait).map_err(errno_from_cap)
    }

    /// Ответить на последный принятый `call`.
    pub fn reply(&mut self, words: &[u64]) -> SysResult<()> {
        crate::cap::ipc::reply(words).map_err(errno_from_cap)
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
                    // Курсор автоматических отображений двигаем только при
                    // автоматическом выборе: явный hint не должен уводить его
                    // к стеку/другим фиксированным областям.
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

    /// Анонимная память: страницы создаются по первому обращению.
    /// `hint == 0` — автоматический выбор VA.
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

    /// Снять анонимный диапазон (или shm-отображение, если `va` — его начало).
    pub fn unmap_range(&mut self, va: usize, len: usize) -> SysResult<()> {
        if len == 0 {
            return Err(abi::EINVAL);
        }
        if self.maps.iter().any(|m| matches!(m, Some(x) if x.va == va)) {
            return self.unmap_shm(va);
        }
        let len = len
            .checked_add(PAGE_SIZE - 1)
            .map(|v| v & !(PAGE_SIZE - 1))
            .ok_or(abi::EINVAL)?;
        self.asp.unmap(va, len).map_err(errno_from_asp)
    }

    /// Обработать page fault пользователя (demand paging).
    pub fn handle_user_fault(&mut self, far: usize, write: bool, exec: bool) -> SysResult<()> {
        self.asp.handle_fault(far, write, exec).map_err(errno_from_asp)
    }

    pub fn write_user(&mut self, va: usize, data: &[u8]) -> SysResult<()> {
        self.asp.write_user(va, data).map_err(errno_from_asp)
    }

    pub fn read_user(&mut self, va: usize, out: &mut [u8]) -> SysResult<()> {
        self.asp.read_user(va, out).map_err(errno_from_asp)
    }

    pub fn sync_exec(&mut self, va: usize, len: usize) {
        self.asp.sync_exec(va, len)
    }

    pub fn ttbr0(&self) -> u64 {
        self.asp.ttbr0()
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

    /// CSpace процесса (для cross-process capability transfer).
    fn cs_mut(&mut self) -> &mut CSpace {
        &mut self.cs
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

/// То же, но для методов, возвращающих `SysResult` (обёртка над `with`:
/// два уровня `Result` разворачиваем в один).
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

/// tid → pid текущей привязки потока.
pub fn pid_of(tid: usize) -> Option<u16> {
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

/// Передать capability из CSpace процесса `src_pid` в CSpace процесса `dst_pid`.
pub fn transfer_cap(
    src_pid: u16,
    dst_pid: u16,
    h: Handle,
    rights: Rights,
    mv: bool,
) -> SysResult<Handle> {
    table(|t| -> SysResult<Handle> {
        // SAFETY: доступ к двум слотам ProcTable через raw pointer — единственный
        // способ разделить `&mut` по индексам массива для borrow checker'а.
        // Индексы проверяются ниже, лок таблицы (SpinLock) уже удерживается.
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
/// Заодно потоку запоминается TTBR0 процесса: планировщик активирует его при
/// переключении на этот поток.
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
        Ok(p.ttbr0())
    })?;
    sched::set_thread_ttbr0(tid, value);
    Ok(())
}

pub fn bind_current(pid: u16) -> SysResult<()> {
    bind(sched::current(), pid)
}

/// Отвязать поток от процесса; для текущего потока сразу вернуть TTBR0 ядра,
/// чтобы адресное пространство можно было безопасно уничтожить.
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

/// Отвязать поток от процесса (без автоматического уничтожения процесса).
pub fn unbind(tid: usize) -> SysResult<()> {
    detach(tid).map(|_| ())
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

/// Уничтожить процесс, если на него больше не привязан ни один поток.
fn destroy_if_idle(pid: u16) {
    let p = table(|t| -> Option<Process> {
        let slot = t.procs.get_mut(pid as usize)?;
        if slot.as_ref()?.refs == 0 {
            slot.take()
        } else {
            None
        }
    });
    // Drop (снятие отображений, CSpace, таблицы страниц) — вне лока.
    if let Some(p) = p {
        drop(p);
    }
}

/// Вызывается из `sched_thread_exit`: снять привязку и, если это был последний
/// поток процесса, уничтожить процесс (его адресное пространство уже не активно).
pub fn on_thread_exit(tid: usize) {
    if let Ok(Some(pid)) = detach(tid) {
        destroy_if_idle(pid);
    }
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
