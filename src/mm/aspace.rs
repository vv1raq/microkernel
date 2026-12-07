//! Адресные пространства процессов: своя L0 + собственная копия L1 ядра.
//! Слоты L1 [0, KERNEL_L1_SLOTS) общие (identity ядра), остальные — окно
//! пользователя [USER_VA_BASE, USER_VA_END). Ядро работает под TTBR0 процесса
//! и видит пользовательские адреса напрямую.
//! Анонимная память выделяется по требованию (demand paging).
use super::mmu::{self, *};
use super::pmm;
use crate::arch::aarch64::cache;
use crate::config::{self, PAGE_SIZE};
use crate::sync::SpinLock;
use core::arch::asm;
use core::ptr::{copy_nonoverlapping, read_volatile};

pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;
pub const PROT_NONE: u32 = 0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AspaceError {
    NoMemory,
    NoAsid,
    BadRange,
    BadProt,
    Overlap,
    TooManyMappings,
    NotMapped,
    Permission,
}

impl From<MapError> for AspaceError {
    fn from(e: MapError) -> Self {
        match e {
            MapError::NoMemory => AspaceError::NoMemory,
            MapError::Exists => AspaceError::Overlap,
            _ => AspaceError::BadRange,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Anon,
    Phys,
}

#[derive(Clone, Copy)]
struct Vma {
    start: usize,
    end: usize,
    prot: u32,
    kind: Kind,
}

const EMPTY_VMA: Vma = Vma { start: 0, end: 0, prot: 0, kind: Kind::Anon };

static ASIDS: SpinLock<[u64; config::MAX_ASIDS / 64]> = SpinLock::new([1, 0, 0, 0]); // ASID 0 занят

fn alloc_asid() -> Option<u16> {
    let mut m = ASIDS.lock();
    for a in 0..config::MAX_ASIDS {
        if m[a / 64] & (1 << (a % 64)) == 0 {
            m[a / 64] |= 1 << (a % 64);
            return Some(a as u16);
        }
    }
    None
}

fn free_asid(a: u16) {
    let a = a as usize;
    ASIDS.lock()[a / 64] &= !(1 << (a % 64));
}

fn user_attr(prot: u32) -> u64 {
    let mut a = ATTR_IDX_NORMAL | SH_INNER | AF | NG | PXN;
    if prot & PROT_READ == 0 {
        // PROT_NONE (или write-only без чтения): EL0 не имеет доступа.
        a |= AP_RO_EL1;
    } else if prot & PROT_WRITE != 0 {
        a |= AP_RW_ALL;
    } else {
        a |= AP_RO_ALL;
    }
    if prot & PROT_EXEC == 0 {
        a |= UXN;
    }
    a
}

fn check_range(va: usize, len: usize) -> Result<usize, AspaceError> {
    if len == 0 || (va | len) & (PAGE_SIZE - 1) != 0 {
        return Err(AspaceError::BadRange);
    }
    let end = va.checked_add(len).ok_or(AspaceError::BadRange)?;
    if va < config::USER_VA_BASE || end > config::USER_VA_END {
        return Err(AspaceError::BadRange);
    }
    Ok(end)
}

fn check_prot(prot: u32) -> Result<(), AspaceError> {
    // PROT_NONE (0) допустим: guard-страницы и защищённые регионы.
    if prot & !7 != 0 || (prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0) {
        return Err(AspaceError::BadProt); // W^X и для пользователя
    }
    Ok(())
}

pub struct AddressSpace {
    l0: usize,
    l1: usize,
    asid: u16,
    vmas: [Vma; config::MAX_MAPPINGS_PER_PROC],
    nvma: usize,
    /// Сколько анонимных страниц реально отображено (quota).
    pages: usize,
    page_limit: usize,
    /// Лок таблиц этого адресного пространства. Глобальный `PT_LOCK`
    /// остаётся только для общих таблиц ядра (map_device/init), поэтому
    /// page fault'ы разных процессов больше не сериализуются.
    lock: SpinLock<()>,
}

impl AddressSpace {
    pub fn new() -> Result<Self, AspaceError> {
        let asid = alloc_asid().ok_or(AspaceError::NoAsid)?;
        let l0 = match pmm::alloc_page() {
            Some(p) => p,
            None => {
                free_asid(asid);
                return Err(AspaceError::NoMemory);
            }
        };
        let l1 = match pmm::alloc_page() {
            Some(p) => p,
            None => {
                pmm::free_page(l0);
                free_asid(asid);
                return Err(AspaceError::NoMemory);
            }
        };
        // Копия общих записей ядра должна быть стабильной: map_device может
        // менять kernel_l1 параллельно на другом CPU.
        {
            let _g = PT_LOCK.lock();
            let k1 = mmu::kernel_l1() as *const u64;
            for i in 0..config::KERNEL_L1_SLOTS {
                unsafe { *(l1 as *mut u64).add(i) = read_volatile(k1.add(i)) };
            }
        }
        unsafe { *(l0 as *mut u64) = l1 as u64 | PTE_TABLE };
        Ok(Self {
            l0,
            l1,
            asid,
            vmas: [Vma { start: 0, end: 0, prot: 0, kind: Kind::Anon }; config::MAX_MAPPINGS_PER_PROC],
            nvma: 0,
            pages: 0,
            page_limit: config::MAX_PAGES_PER_PROC,
            lock: SpinLock::new(()),
        })
    }

    /// Установить лимит физических страниц (для квот/тестов).
    pub fn set_page_quota(&mut self, limit: usize) {
        self.page_limit = limit;
    }

    pub fn pages_used(&self) -> usize {
        self.pages
    }

    pub fn asid(&self) -> u16 {
        self.asid
    }
    pub fn l0(&self) -> usize {
        self.l0
    }

    /// Значение TTBR0 для этого адресного пространства (база + ASID).
    pub fn ttbr0(&self) -> u64 {
        self.l0 as u64 | ((self.asid as u64) << 48)
    }

    /// Переключить TTBR0 на это адресное пространство.
    pub fn activate(&self) {
        unsafe { asm!("msr ttbr0_el1, {}", "isb", in(reg) self.ttbr0(), options(nostack)) };
    }

    pub(crate) fn overlaps(&self, s: usize, e: usize) -> bool {
        self.vmas[..self.nvma].iter().any(|v| s < v.end && e > v.start)
    }

    fn find(&self, va: usize) -> Option<Vma> {
        self.vmas[..self.nvma].iter().copied().find(|v| va >= v.start && va < v.end)
    }

    /// Проверить, что диапазон можно добавить в список VMA: нет пересечений
    /// и есть свободный слот. Вызывается до маппинга страниц, чтобы ошибка
    /// не оставляла после себя частичных изменений.
    fn check_can_add(&self, s: usize, e: usize) -> Result<(), AspaceError> {
        if self.overlaps(s, e) {
            return Err(AspaceError::Overlap);
        }
        if self.nvma >= config::MAX_MAPPINGS_PER_PROC {
            return Err(AspaceError::TooManyMappings);
        }
        Ok(())
    }

    /// Зафиксировать VMA без повторных проверок. Допустимо только после
    /// успешного `check_can_add` для того же диапазона.
    pub(crate) fn commit_vma(&mut self, s: usize, e: usize, prot: u32, kind: Kind) {
        debug_assert!(self.nvma < config::MAX_MAPPINGS_PER_PROC);
        self.vmas[self.nvma] = Vma { start: s, end: e, prot, kind };
        self.nvma += 1;
    }

    fn add_vma(&mut self, s: usize, e: usize, prot: u32, kind: Kind) -> Result<(), AspaceError> {
        self.check_can_add(s, e)?;
        self.commit_vma(s, e, prot, kind);
        Ok(())
    }

    /// Анонимная память: страницы появятся при первом обращении.
    pub fn map_anon(&mut self, va: usize, len: usize, prot: u32) -> Result<(), AspaceError> {
        check_prot(prot)?;
        let end = check_range(va, len)?;
        self.add_vma(va, end, prot, Kind::Anon)
    }

    /// Физическая память (shm, MMIO): отображается сразу и не освобождается при unmap.
    pub fn map_phys(&mut self, va: usize, pa: usize, len: usize, prot: u32, device: bool) -> Result<(), AspaceError> {
        check_prot(prot)?;
        let end = check_range(va, len)?;
        if pa & (PAGE_SIZE - 1) != 0 {
            return Err(AspaceError::BadRange);
        }
        // VMA добавляем только после успешного маппинга: откат при ошибке
        // тогда не трогает список VMA и не может потребовать split или
        // лишний слот. Пересечения и ёмкость проверяем заранее — до того,
        // как занять физические страницы и таблицы.
        self.check_can_add(va, end)?;
        let mut attr = user_attr(prot);
        if device {
            attr = (attr & !(0b111 << 2) & !(3 << 8)) | ATTR_IDX_DEVICE | SH_OUTER | UXN;
        }
        let _g = self.lock.lock();
        let mut done = 0;
        let mut res = Ok(());
        while done < len {
            if let Err(e) = mmu::map_page(self.l0, va + done, pa + done, attr) {
                res = Err(e.into());
                break;
            }
            done += PAGE_SIZE;
        }
        if res.is_err() {
            let mut o = 0;
            while o < done {
                mmu::unmap_page(self.l0, va + o);
                o += PAGE_SIZE;
            }
            mmu::tlb_flush_asid(self.asid);
            return res;
        }
        drop(_g);
        self.commit_vma(va, end, prot, Kind::Phys);
        Ok(())
    }

    fn remove_vmas(&mut self, s: usize, e: usize) {
        let mut i = 0;
        while i < self.nvma {
            let v = self.vmas[i];
            if e <= v.start || s >= v.end {
                i += 1;
                continue;
            }
            match (v.start < s, v.end > e) {
                (false, false) => {
                    self.vmas[i] = self.vmas[self.nvma - 1];
                    self.nvma -= 1;
                }
                (true, false) => {
                    self.vmas[i].end = s;
                    i += 1;
                }
                (false, true) => {
                    self.vmas[i].start = e;
                    i += 1;
                }
                (true, true) => {
                    self.vmas[i].end = s;
                    self.vmas[self.nvma] = Vma { start: e, ..v };
                    self.nvma += 1;
                    i += 1;
                }
            }
        }
    }

    pub fn unmap(&mut self, va: usize, len: usize) -> Result<(), AspaceError> {
        let end = check_range(va, len)?;
        // разрезание одного VMA на два требует свободного слота — проверим заранее
        let splits = self.vmas[..self.nvma].iter().any(|v| v.start < va && v.end > end);
        if splits && self.nvma >= config::MAX_MAPPINGS_PER_PROC {
            return Err(AspaceError::TooManyMappings);
        }
        {
            let _g = self.lock.lock();
            let mut a = va;
            while a < end {
                if let Some(d) = mmu::unmap_page(self.l0, a) {
                    if d & SW_OWNED != 0 {
                        pmm::free_page((d & ADDR_MASK) as usize);
                        self.pages = self.pages.saturating_sub(1);
                    }
                }
                a += PAGE_SIZE;
            }
            mmu::tlb_flush_asid(self.asid);
        }
        self.remove_vmas(va, end);
        Ok(())
    }

    fn demand_map(&mut self, va: usize, v: Vma) -> Result<usize, AspaceError> {
        if self.pages >= self.page_limit {
            return Err(AspaceError::NoMemory);
        }
        let page = va & !(PAGE_SIZE - 1);
        let _g = self.lock.lock();
        if mmu::translate(self.l0, page).is_some() {
            return Err(AspaceError::Permission); // страница уже есть — нарушение прав
        }
        let pa = pmm::alloc_page().ok_or(AspaceError::NoMemory)?; // уже обнулена
        if let Err(e) = mmu::map_page(self.l0, page, pa, user_attr(v.prot) | SW_OWNED) {
            pmm::free_page(pa);
            return Err(e.into());
        }
        self.pages += 1;
        Ok(pa)
    }

    /// Обработка page fault пользователя: вернуть Ok, если страница создана и
    /// инструкцию можно повторить; Err — убить процесс.
    pub fn handle_fault(&mut self, far: usize, write: bool, exec: bool) -> Result<(), AspaceError> {
        let v = self.find(far).ok_or(AspaceError::NotMapped)?;
        if v.kind != Kind::Anon {
            return Err(AspaceError::Permission);
        }
        if (write && v.prot & PROT_WRITE == 0) || (exec && v.prot & PROT_EXEC == 0) || (!write && !exec && v.prot & PROT_READ == 0) {
            return Err(AspaceError::Permission);
        }
        self.demand_map(far, v)?;
        // После установки PTE нужно выбросить возможную закэшированную
        // «отрицательную» трансляцию для этого VA на всех CPU.
        mmu::tlb_flush_va(far & !(PAGE_SIZE - 1), self.asid);
        Ok(())
    }

    /// Гарантировать наличие страницы (для загрузки данных ядром).
    fn ensure_page(&mut self, va: usize) -> Result<usize, AspaceError> {
        let v = self.find(va).ok_or(AspaceError::NotMapped)?;
        if let Some((pa, _)) = mmu::translate(self.l0, va) {
            return Ok(pa);
        }
        if v.kind != Kind::Anon {
            return Err(AspaceError::NotMapped);
        }
        self.demand_map(va, v)?;
        mmu::tlb_flush_va(va & !(PAGE_SIZE - 1), self.asid);
        mmu::translate(self.l0, va).map(|x| x.0).ok_or(AspaceError::NotMapped)
    }

    /// Записать данные в пользовательскую память (в обход прав страницы).
    pub fn write_user(&mut self, va: usize, data: &[u8]) -> Result<(), AspaceError> {
        let mut off = 0;
        while off < data.len() {
            let a = va + off;
            let pa = self.ensure_page(a)?;
            let n = (PAGE_SIZE - (a & (PAGE_SIZE - 1))).min(data.len() - off);
            unsafe { copy_nonoverlapping(data.as_ptr().add(off), pa as *mut u8, n) };
            off += n;
        }
        Ok(())
    }

    pub fn read_user(&mut self, va: usize, out: &mut [u8]) -> Result<(), AspaceError> {
        let mut off = 0;
        while off < out.len() {
            let a = va + off;
            let pa = self.ensure_page(a)?;
            let n = (PAGE_SIZE - (a & (PAGE_SIZE - 1))).min(out.len() - off);
            unsafe { copy_nonoverlapping(pa as *const u8, out.as_mut_ptr().add(off), n) };
            off += n;
        }
        Ok(())
    }

    /// Согласовать I/D-кэши после загрузки кода.
    pub fn sync_exec(&mut self, va: usize, len: usize) {
        let mut a = va & !(PAGE_SIZE - 1);
        while a < va + len {
            if let Some((pa, _)) = mmu::translate(self.l0, a) {
                cache::clean_dcache_to_pou(pa, pa + PAGE_SIZE);
            }
            a += PAGE_SIZE;
        }
        cache::invalidate_icache_all();
    }

    pub fn translate(&self, va: usize) -> Option<(usize, u64)> {
        mmu::translate(self.l0, va)
    }

    /// Изменить защиту памяти в диапазоне [va, va+len).
    /// Диапазон должен быть покрыт анонимными VMA; при необходимости VMA
    /// разрезаются, чтобы границы изменили защиту только внутри диапазона.
    pub fn mprotect(&mut self, va: usize, len: usize, prot: u32) -> Result<(), AspaceError> {
        check_prot(prot)?;
        let end = check_range(va, len)?;

        // Собираем пересекающиеся VMA и проверяем, что диапазон покрыт без дырок.
        let mut hits = [EMPTY_VMA; config::MAX_MAPPINGS_PER_PROC];
        let mut nhit = 0usize;
        for i in 0..self.nvma {
            let v = self.vmas[i];
            if v.start < end && v.end > va {
                if v.kind != Kind::Anon {
                    return Err(AspaceError::Permission);
                }
                if nhit >= hits.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                hits[nhit] = v;
                nhit += 1;
            }
        }
        if nhit == 0 {
            return Err(AspaceError::NotMapped);
        }
        // Сортировка вставками по началу.
        for i in 1..nhit {
            let key = hits[i];
            let mut j = i;
            while j > 0 && hits[j - 1].start > key.start {
                hits[j] = hits[j - 1];
                j -= 1;
            }
            hits[j] = key;
        }
        let mut cursor = va;
        for h in &hits[..nhit] {
            if h.start > cursor {
                return Err(AspaceError::NotMapped); // дырка в покрытии
            }
            if h.end > cursor {
                cursor = h.end;
            }
        }
        if cursor < end {
            return Err(AspaceError::NotMapped);
        }

        // Перестраиваем список: части вне диапазона сохраняют прежнюю защиту,
        // пересечение получает новую. Каждая VMA может распасться максимум на 3.
        let mut out = [EMPTY_VMA; config::MAX_MAPPINGS_PER_PROC + 2];
        let mut n = 0usize;
        for i in 0..self.nvma {
            let v = self.vmas[i];
            if v.end <= va || v.start >= end {
                if n >= out.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                out[n] = v;
                n += 1;
                continue;
            }
            if v.start < va {
                out[n] = Vma { end: va, ..v };
                n += 1;
            }
            let s = v.start.max(va);
            let e = v.end.min(end);
            if n >= out.len() {
                return Err(AspaceError::TooManyMappings);
            }
            out[n] = Vma { start: s, end: e, prot, kind: v.kind };
            n += 1;
            if v.end > end {
                if n >= out.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                out[n] = Vma { start: end, ..v };
                n += 1;
            }
        }
        if n > self.vmas.len() {
            return Err(AspaceError::TooManyMappings);
        }

        {
            let _g = self.lock.lock();
            let mut a = va;
            while a < end {
                // Меняем атрибуты уже отображённых страниц, сохраняя данные.
                mmu::set_attr(self.l0, a, user_attr(prot) | SW_OWNED);
                a += PAGE_SIZE;
            }
            mmu::tlb_flush_asid(self.asid);
        }

        for i in 0..n {
            self.vmas[i] = out[i];
        }
        self.nvma = n;
        Ok(())
    }

    /// Права VMA, содержащей `va` (для проверки доступа из syscall-слоя).
    pub fn vma_prot(&self, va: usize) -> Option<u32> {
        self.find(va).map(|v| v.prot)
    }

    fn destroy(&mut self) {
        if self.l0 == 0 {
            return;
        }
        {
            let _g = self.lock.lock();
            let l1 = self.l1 as *const u64;
            for i in config::KERNEL_L1_SLOTS..512 {
                let e1 = unsafe { read_volatile(l1.add(i)) };
                if e1 & 3 != 3 {
                    continue;
                }
                let l2 = (e1 & ADDR_MASK) as *const u64;
                for j in 0..512 {
                    let e2 = unsafe { read_volatile(l2.add(j)) };
                    if e2 & 3 != 3 {
                        continue;
                    }
                    let l3 = (e2 & ADDR_MASK) as *const u64;
                    for k in 0..512 {
                        let e3 = unsafe { read_volatile(l3.add(k)) };
                        if e3 & 3 == 3 && e3 & SW_OWNED != 0 {
                            pmm::free_page((e3 & ADDR_MASK) as usize);
                            self.pages = self.pages.saturating_sub(1);
                        }
                    }
                    pmm::free_page(l3 as usize);
                }
                pmm::free_page(l2 as usize);
            }
            mmu::tlb_flush_asid(self.asid);
        }
        pmm::free_page(self.l1);
        pmm::free_page(self.l0);
        // Записи TLB с этим ASID могли остаться на любом CPU; перед повторным
        // использованием ASID их нужно выбросить.
        mmu::tlb_flush_asid(self.asid);
        free_asid(self.asid);
        self.l0 = 0;
        self.l1 = 0;
        self.nvma = 0;
        self.pages = 0;
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        self.destroy();
    }
}
