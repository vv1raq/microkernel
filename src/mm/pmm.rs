//! Физический аллокатор: bump + free list (односвязный, внутри свободных страниц).
//! Страницы обнуляются при выделении. Двойное освобождение не детектируется.
//! Работает и до включения MMU, и после (память ядра — identity).
use super::range::{self, align_up, Range};
use crate::config::{PAGE_SIZE, PMM_MAX_RANGES};
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_bytes, write_volatile};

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
}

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
    ok
}

fn zero(pa: usize, pages: usize) {
    unsafe { write_bytes(pa as *mut u8, 0, pages * PAGE_SIZE) };
}

pub fn alloc_page() -> Option<usize> {
    let pa = {
        let mut p = PMM.lock();
        match p.pop_free() {
            Some(pa) => pa,
            None => p.bump(1, 1)?,
        }
    };
    zero(pa, 1);
    Some(pa)
}

/// n физически непрерывных страниц, выравнивание align_pages страниц (степень 2).
pub fn alloc_contiguous(n: usize, align_pages: usize) -> Option<usize> {
    if n == 0 || !align_pages.is_power_of_two() {
        return None;
    }
    let pa = PMM.lock().bump(n, align_pages)?;
    zero(pa, n);
    Some(pa)
}

pub fn free_page(pa: usize) {
    if pa == 0 || pa & (PAGE_SIZE - 1) != 0 {
        return;
    }
    PMM.lock().push_free(pa);
}

pub fn free_contiguous(pa: usize, n: usize) {
    let mut p = PMM.lock();
    for i in 0..n {
        p.push_free(pa + i * PAGE_SIZE);
    }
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
