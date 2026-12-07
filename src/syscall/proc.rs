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
    /// Следующий свободный VA для отображений без подсказки.
    next_va: usize,
    /// Сколько потоков привязано (защищено локом таблицы).
    refs: u32,
    /// Процесс-родитель (NO_PROC — процесс создан ядром).
    parent: u16,
    /// Код возврата и признак, что он уже зафиксирован (exit_group/kill).
    exit_status: i64,
    exit_status_set: bool,
    /// Все потоки завершились, но родитель ещё не забрал статус.
    zombie: bool,
    /// Таблица файловых дескрипторов.
    fd_table: FdTable,
    /// Предел кучи (heap): адрес после последней байта данных.
    /// Страницы [heap_start, brk) — маппятся по требованию.
    /// `brk == 0` означает, что куча не инициализирована.
    brk: usize,
    /// Начало кучи (фиксируется при первом brk/sbrk).
    heap_start: usize,
    /// Обработчики сигналов 1..31 (0 = SIG_DFL, 1 = SIG_IGN).
    sig_handlers: [usize; 32],
    /// Трамплин `sigreturn` замаплен в этом процессе.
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

    // ---------- capability / IPC через процесс ----------

    /// Создать endpoint capability в CSpace процесса.
    pub fn create_endpoint(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_endpoint(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Закрыть endpoint capability.
    pub fn close_endpoint(&mut self, h: Handle) -> SysResult<()> {
        self.cs.close(h).map_err(errno_from_cap)
    }

    /// Создать port (асинхронная очередь сообщений).
    pub fn create_port(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_port(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Отправить сообщение в port.
    pub fn port_send(&mut self, h: Handle, words: &[u64], wait: Wait) -> SysResult<()> {
        ops::port_send_wait(&self.cs, h, words, wait).map_err(errno_from_cap)
    }

    /// Принять сообщение из port.
    pub fn port_recv(&mut self, h: Handle, wait: Wait) -> SysResult<Message> {
        ops::port_recv(&self.cs, h, wait).map_err(errno_from_cap)
    }

    /// Число сообщений в очереди port.
    pub fn port_pending(&self, h: Handle) -> SysResult<usize> {
        ops::port_pending(&self.cs, h).map_err(errno_from_cap)
    }

    /// Создать объект-уведомление (bitset).
    pub fn create_notification(&mut self, rights: Rights) -> SysResult<Handle> {
        ops::create_notification(&mut self.cs, rights).map_err(errno_from_cap)
    }

    /// Создать capability на устройство (MMIO + необязательный IRQ).
    pub fn create_device(&mut self, base: usize, size: usize, irq: u32, rights: Rights) -> SysResult<Handle> {
        ops::create_device(&mut self.cs, base, size, irq, rights).map_err(errno_from_cap)
    }

    /// INTID устройства (требует MANAGE).
    pub fn device_irq(&self, h: Handle) -> SysResult<u32> {
        ops::device_info(&self.cs, h, Rights::MANAGE)
            .map(|(_, _, irq)| irq)
            .map_err(errno_from_cap)
    }

    /// Установить биты уведомления.
    pub fn notify_signal(&mut self, h: Handle, bits: u64) -> SysResult<()> {
        ops::notify_signal(&self.cs, h, bits).map_err(errno_from_cap)
    }

    /// Ждать биты уведомления; возвращает сработавшие биты.
    pub fn notify_wait(&mut self, h: Handle, mask: u64, wait: Wait) -> SysResult<u64> {
        ops::notify_wait(&self.cs, h, mask, wait).map_err(errno_from_cap)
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

    /// Сведения о capability (тип, права, badge, эпоха).
    pub fn cap_info(&self, h: Handle) -> SysResult<Cap> {
        self.cs.info(h).map_err(errno_from_cap)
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

    /// Отобразить MMIO-регион устройства. `hint == 0` — автоматический VA.
    pub fn map_device(&mut self, h: Handle, hint: usize, prot: u32) -> SysResult<usize> {
        if self.free_map_slot().is_none() {
            return Err(abi::ENOMEM);
        }
        let (_, len, _) = ops::device_info(&self.cs, h, Rights::NONE).map_err(errno_from_cap)?;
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
            match ops::device_map(&self.cs, h, &mut self.asp, va, prot) {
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

    /// Проверить права VMA на диапазон, не создавая страниц.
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
            // Переходим к следующей странице: внутри одной страницы VMA не
            // может смениться, поэтому достаточно проверить её начало.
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

    /// Пользовательский указатель стека должен указывать внутрь RW-VMA.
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
        self.check_range_prot(va, data.len(), PROT_WRITE)?;
        self.write_user(va, data)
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

    /// Доступ к таблице файловых дескрипторов.
    pub fn fd_table_mut(&mut self) -> &mut FdTable {
        &mut self.fd_table
    }

    /// CSpace процесса (для cross-process capability transfer).
    fn cs_mut(&mut self) -> &mut CSpace {
        &mut self.cs
    }

    /// Текущий предел кучи (`0`, если куча ещё не инициализирована).
    pub fn get_brk(&self) -> usize {
        self.brk
    }

    /// Установить/получить brk. `new_brk == 0` — вернуть текущий brk.
    /// Иначе новый предел выравнивается вверх до страницы и куча
    /// расширяется/сужается соответствующим числом анонимных страниц.
    /// Возвращает прежний brk.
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
            // `unmap` освобождает страницы и вырезает диапазон из списка VMA,
            // поэтому при повторном росте куча снова создаётся с нуля.
            self.asp
                .unmap(new_brk, old_brk - new_brk)
                .map_err(errno_from_asp)?;
        }
        self.brk = new_brk;
        Ok(old_brk)
    }

    /// mprotect: изменить защиту памяти в диапазоне.
    pub fn mprotect(&mut self, va: usize, len: usize, prot: u32) -> SysResult<()> {
        self.asp.mprotect(va, len, prot).map_err(errno_from_asp)
    }

    /// Установить обработчик сигнала. Возвращает прежний.
    pub fn set_signal(&mut self, sig: u32, handler: usize) -> SysResult<usize> {
        if !(1..32).contains(&sig) || sig == abi::SIGKILL {
            return Err(abi::EINVAL);
        }
        let old = self.sig_handlers[sig as usize];
        self.sig_handlers[sig as usize] = handler;
        Ok(old)
    }

    /// Обработчик сигнала (0 — SIG_DFL, 1 — SIG_IGN).
    pub fn signal_handler(&self, sig: u32) -> usize {
        self.sig_handlers.get(sig as usize).copied().unwrap_or(0)
    }

    /// Замапить трамплин `sigreturn` (RX), если его ещё нет.
    pub fn ensure_sigrestorer(&mut self) -> SysResult<usize> {
        if self.sig_restorer {
            return Ok(super::signal::RESTORER_VA);
        }
        let va = super::signal::RESTORER_VA;
        // W^X: страница RX, код пишем в обход прав.
        self.asp
            .map_anon(va, PAGE_SIZE, PROT_READ | PROT_EXEC)
            .map_err(errno_from_asp)?;
        self.write_user(va, super::signal::RESTORER_CODE)?;
        self.sync_exec(va, super::signal::RESTORER_CODE.len());
        self.sig_restorer = true;
        Ok(va)
    }

    /// Создать guard-страницу (PROT_NONE) непосредственно под стеком.
    /// `stack_base` — нижняя граница стека. Страница физически не маппится:
    /// обращение к ней вызовет page fault, который `handle_fault` отклонит.
    pub fn create_stack_guard(&mut self, stack_base: usize) -> SysResult<()> {
        let guard = stack_base.checked_sub(PAGE_SIZE).ok_or(abi::EINVAL)?;
        if guard < config::USER_VA_BASE {
            return Err(abi::EINVAL);
        }
        // Если диапазон уже занят (например, стек перекрывает соседний VMA),
        // guard-страницу не создаём.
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

/// Создать процесс без родителя (загрузчик ядра, самотесты).
pub fn create() -> SysResult<u16> {
    create_with_parent(NO_PROC)
}

/// Создать дочерний процесс; `parent` должен существовать и быть живым.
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
    // Инициализировать stdin/stdout/stderr для пользовательских процессов.
    crate::syscall::vfs::init_std_fds(pid)?;
    Ok(pid)
}

/// Жив ли процесс (существует и ещё не стал зомби).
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

/// Является ли `child` прямым потомком `parent` (в том числе зомби).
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

/// Зафиксировать код возврата процесса (первый вызов побеждает).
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

/// Если потоков не осталось — перевести процесс в зомби (или уничтожить
/// процесс, созданный ядром). Код возврата берётся из аргумента, если он ещё
/// не был зафиксирован `exit_group`/`kill`.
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
    // Drop (снятие отображений, CSpace, таблицы страниц) — вне лока.
    if let Some(p) = p {
        drop(p);
        reap_orphans();
    }
}

/// Перевести процесс в зомби, если у него уже нет потоков. Нужен для `kill`
/// процесса, который ещё не успел запустить первый поток.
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

/// Разбудить/пометить завершающимися все потоки процесса, кроме `skip`.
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

/// Забрать зомби-ребёнка. `target == NO_PROC` — любой ребёнок.
/// `Ok(None)` — дети есть, но никто ещё не завершился; `ECHILD` — детей нет.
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

/// Дети уничтоженного процесса становятся «корневыми»: когда они завершатся,
/// их ресурсы освободятся автоматически, даже если родителя уже нет.
fn reparent_children(t: &mut ProcTable, pid: u16) {
    for p in t.procs.iter_mut().flatten() {
        if p.parent == pid {
            p.parent = NO_PROC;
        }
    }
}

/// Уничтожить осиротевшие зомби (родителя больше нет). Вызывается после
/// операций, которые могли осиротить процесс.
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
        reparent_children(t, pid);
        Ok(t.procs[pid as usize].take())
    })?;
    // Drop (снятие отображений, освобождение CSpace/AddressSpace) — вне лока.
    drop(p);
    reap_orphans();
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
        if p.refs as usize >= config::MAX_THREADS_PER_PROC {
            return Err(abi::EAGAIN);
        }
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

/// Вызывается из `sched_thread_exit`: снять привязку и, если это был последний
/// поток процесса, либо оставить зомби для родителя, либо освободить
/// процесс, созданный ядром (его адресное пространство уже не активно).
pub fn on_thread_exit(tid: usize, code: i64) {
    if let Ok(Some(pid)) = detach(tid) {
        exit_if_idle(pid, code);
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
