//! Физический аллокатор: bump + free list (односвязный, внутри свободных страниц).
//! Страницы обнуляются при выделении.
//!
//! Для каждой физической страницы ведётся счётчик ссылок (`u8`). Это нужно
//! для COW/fork и shared-страниц, а также позволяет обнаружить double-free:
//! повторное освобождение не возвращает страницу в free list.
//! Таблица refcount выделяется из PMM при инициализации (2 MiB на 8 GiB RAM).
//! Работает и до включения MMU, и после (память ядра — identity).
use super::range::{self, align_up, Range};
use crate::config::{PAGE_SIZE, PMM_MAX_RANGES};
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

/// Сколько double-free обнаружено (для самотестов/диагностики).
static DOUBLE_FREES: AtomicU64 = AtomicU64::new(0);

struct Pmm {
    ranges: [Range; PMM_MAX_RANGES],
    n: usize,
    cur: usize,
    cursor: usize,
    free_head: usize,
    free_count: usize,
    total_pages: usize,
    /// Исходные диапазоны RAM (для проверки, что PA принадлежит памяти).
    ram: [Range; PMM_MAX_RANGES],
    ram_n: usize,
    /// Таблица refcount: индекс = (pa >> 12) - ref_first_page.
    refs: *mut u8,
    ref_first_page: usize,
    ref_pages: usize,
}

unsafe impl Send for Pmm {}

static PMM: SpinLock<Pmm> = SpinLock::new(Pmm {
    ranges: [Range { start: 0, end: 0 }; PMM_MAX_RANGES],
    n: 0,
    cur: 0,
    cursor: 0,
    free_head: 0,
    free_count: 0,
    total_pages: 0,
    ram: [Range { start: 0, end: 0 }; PMM_MAX_RANGES],
    ram_n: 0,
    refs: core::ptr::null_mut(),
    ref_first_page: 0,
    ref_pages: 0,
});

impl Pmm {
    fn push_free(&mut self, pa: usize) {
        unsafe { write_volatile(pa as *mut usize, self.free_head) };
        self.free_head = pa;
        self.free_count += 1;
    }

    fn pop_free(&mut self) -> Option<usize> {
        if self.free_head == 0 {
            return None;
        }
        let pa = self.free_head;
        self.free_head = unsafe { read_volatile(pa as *const usize) };
        self.free_count -= 1;
        Some(pa)
    }

    /// Выделить n страниц подряд из bump-области с выравниванием align страниц.
    /// Пропущенные страницы (выравнивание, хвосты) уходят в free list.
    fn bump(&mut self, n: usize, align: usize) -> Option<usize> {
        while self.cur < self.n {
            let r = self.ranges[self.cur];
            let from = self.cursor.max(r.start);
            let start = align_up(from, align * PAGE_SIZE);
            if let Some(end) = start.checked_add(n * PAGE_SIZE) {
                if end <= r.end {
                    let mut a = from;
                    while a < start {
                        self.push_free(a);
                        a += PAGE_SIZE;
                    }
                    self.cursor = end;
                    return Some(start);
                }
            }
            // диапазон не подошёл: остаток отдаём в free list и идём дальше
            let mut a = from;
            while a < r.end {
                self.push_free(a);
                a += PAGE_SIZE;
            }
            self.cur += 1;
            if self.cur < self.n {
                self.cursor = self.ranges[self.cur].start;
            }
        }
        None
    }

    #[inline]
    fn ref_slot(&self, pa: usize) -> Option<*mut u8> {
        if self.refs.is_null() || pa & (PAGE_SIZE - 1) != 0 {
            return None;
        }
        let page = pa >> 12;
        let idx = page.checked_sub(self.ref_first_page)?;
        if idx >= self.ref_pages {
            return None;
        }
        Some(unsafe { self.refs.add(idx) })
    }

    fn set_ref(&mut self, pa: usize, value: u8) {
        if let Some(p) = self.ref_slot(pa) {
            unsafe { write_volatile(p, value) };
        }
    }

    fn bump_remaining_pages(&self) -> usize {
        let mut pages = 0;
        let mut i = self.cur;
        while i < self.n {
            let from = if i == self.cur { self.cursor.max(self.ranges[i].start) } else { self.ranges[i].start };
            pages += self.ranges[i].end.saturating_sub(from) / PAGE_SIZE;
            i += 1;
        }
        pages
    }
}

/// `mem` — RAM, `reserved` — всё, что нельзя выдавать (DTB, initrd, ядро,
/// memreserve, reserved-memory включая no-map). Возвращает `false`, если
/// список диапазонов переполнился (часть памяти потеряна — безопасно, но
/// диагностика важна для 8-GiB устройств).
pub fn init(mem: &[Range], reserved: &[Range]) -> bool {
    let mut p = PMM.lock();
    p.n = 0;
    let mut n = 0;
    let mut ok = true;
    // Запомнить исходные диапазоны RAM (page-aligned наружу).
    p.ram_n = 0;
    let mut rn = 0;
    for r in mem {
        let rr = Range::new(
            range::align_down(r.start, PAGE_SIZE),
            align_up(r.end, PAGE_SIZE),
        );
        if !range::push(&mut p.ram, &mut rn, rr) {
            ok = false;
        }
    }
    p.ram_n = rn;
    for r in mem {
        let r = range::page_align_inward(*r);
        if !range::push(&mut p.ranges, &mut n, r) {
            ok = false;
        }
    }
    for r in reserved {
        let s = range::align_down(r.start, PAGE_SIZE);
        let e = align_up(r.end, PAGE_SIZE);
        if range::exclude(&mut p.ranges, &mut n, s, e) {
            ok = false;
        }
    }
    range::sort(&mut p.ranges[..n]);
    p.n = n;
    p.cur = 0;
    p.cursor = if n > 0 { p.ranges[0].start } else { 0 };
    p.free_head = 0;
    p.free_count = 0;
    let mut total = 0;
    for i in 0..n {
        total += p.ranges[i].len() / PAGE_SIZE;
    }
    p.total_pages = total;

    // Таблица refcount покрывает диапазон [min_page, max_page) физической RAM.
    p.refs = core::ptr::null_mut();
    p.ref_pages = 0;
    p.ref_first_page = 0;
    if p.ram_n > 0 {
        let mut min = usize::MAX;
        let mut max = 0usize;
        for r in &p.ram[..p.ram_n] {
            min = min.min(r.start >> 12);
            max = max.max(r.end >> 12);
        }
        let span = max.saturating_sub(min);
        // Разумный предел: 64M страниц (256 GiB физического адресного
        // пространства) => 64 MiB refcount. Для SM6375 это << 1 MiB.
        if span != 0 && span <= 64 * 1024 * 1024 {
            let table_pages = (span + PAGE_SIZE - 1) / PAGE_SIZE;
            if let Some(pa) = p.bump(table_pages, 1) {
                unsafe { write_bytes(pa as *mut u8, 0, table_pages * PAGE_SIZE) };
                p.refs = pa as *mut u8;
                p.ref_first_page = min;
                p.ref_pages = span;
            }
        }
    }
    ok
}

/// Счётчик ссылок страницы (None — адрес вне RAM/таблицы).
pub fn refcount(pa: usize) -> Option<u8> {
    let p = PMM.lock();
    p.ref_slot(pa).map(|s| unsafe { read_volatile(s) })
}

/// Число обнаруженных double-free.
pub fn double_frees() -> u64 {
    DOUBLE_FREES.load(Ordering::Relaxed)
}

fn zero(pa: usize, pages: usize) {
    unsafe { write_bytes(pa as *mut u8, 0, pages * PAGE_SIZE) };
}

pub fn alloc_page() -> Option<usize> {
    let pa = {
        let mut p = PMM.lock();
        let pa = match p.pop_free() {
            Some(pa) => pa,
            None => p.bump(1, 1)?,
        };
        p.set_ref(pa, 1);
        pa
    };
    zero(pa, 1);
    Some(pa)
}

/// n физически непрерывных страниц, выравнивание align_pages страниц (степень 2).
pub fn alloc_contiguous(n: usize, align_pages: usize) -> Option<usize> {
    if n == 0 || !align_pages.is_power_of_two() {
        return None;
    }
    let pa = {
        let mut p = PMM.lock();
        let pa = p.bump(n, align_pages)?;
        for i in 0..n {
            p.set_ref(pa + i * PAGE_SIZE, 1);
        }
        pa
    };
    zero(pa, n);
    Some(pa)
}

/// Освободить одну страницу. Возвращает `false`, если это double-free
/// (страница не попала в free list).
pub fn free_page(pa: usize) -> bool {
    if pa == 0 || pa & (PAGE_SIZE - 1) != 0 {
        return false;
    }
    free_inner(pa, 1)
}

fn free_inner(pa: usize, n: usize) -> bool {
    let mut p = PMM.lock();
    let mut all_ok = true;
    for i in 0..n {
        let page = pa + i * PAGE_SIZE;
        match p.ref_slot(page) {
            Some(slot) => {
                let r = unsafe { read_volatile(slot) };
                if r == 0 {
                    // Double-free или освобождение зарезервированной страницы.
                    DOUBLE_FREES.fetch_add(1, Ordering::Relaxed);
                    all_ok = false;
                    continue;
                }
                unsafe { write_volatile(slot, r - 1) };
                if r == 1 {
                    p.push_free(page);
                }
            }
            None => {
                // Адрес вне RAM (например, MMIO) — игнорируем.
                all_ok = false;
            }
        }
    }
    all_ok
}

pub fn free_contiguous(pa: usize, n: usize) {
    let _ = free_inner(pa, n);
}

/// (всего страниц под управлением PMM, свободных страниц)
pub fn stats() -> (usize, usize) {
    let p = PMM.lock();
    (p.total_pages, p.free_count + p.bump_remaining_pages())
}

/// Принадлежит ли физический адрес исходной RAM (а не MMIO-окну).
/// Используется `device_create`, чтобы не дать замапить память ядра/процессов
/// как устройство.
pub fn in_ram(pa: usize) -> bool {
    let p = PMM.lock();
    for i in 0..p.ram_n {
        let r = p.ram[i];
        if pa >= r.start && pa < r.end {
            return true;
        }
    }
    false
}

/// Диапазон [первый диапазон .. bump-курсор): всё, что выдавалось из bump —
/// нужен для очистки кэша таблиц страниц до включения MMU.
pub fn bump_span() -> Range {
    let p = PMM.lock();
    if p.n == 0 {
        return Range::default();
    }
    Range { start: p.ranges[0].start, end: p.cursor }
}
