//! Physical allocator: bump + free list (singly linked, inside free pages).
//! Pages are zeroed on allocation.
//!
//! Each physical page has a reference counter (`u8`). This is needed
//! for COW/fork and shared pages, and also makes it possible to detect double-free:
//! a repeated free does not return the page to the free list.
//! The refcount table is allocated from the PMM during initialization (2 MiB per 8 GiB RAM).
//! Works both before and after the MMU is enabled (kernel memory is identity-mapped).
use super::range::{self, align_up, Range};
use crate::config::{PAGE_SIZE, PMM_MAX_RANGES};
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

/// How many double-frees have been detected (for self-tests/diagnostics).
static DOUBLE_FREES: AtomicU64 = AtomicU64::new(0);

struct Pmm {
    ranges: [Range; PMM_MAX_RANGES],
    n: usize,
    cur: usize,
    cursor: usize,
    free_head: usize,
    free_count: usize,
    total_pages: usize,
    /// Original RAM ranges (to verify that a PA belongs to memory).
    ram: [Range; PMM_MAX_RANGES],
    ram_n: usize,
    /// Refcount table: index = (pa >> 12) - ref_first_page.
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

    /// Allocate n consecutive pages from the bump area with align-page alignment.
    /// Skipped pages (alignment, tails) go into the free list.
    ///
    /// A request that cannot be satisfied leaves the allocator untouched.
    /// Previously the failing search pushed the tail of every range it tried
    /// into the free list, which only hands out single pages — one oversized
    /// `alloc_contiguous` (e.g. from `create_shm`) permanently destroyed
    /// contiguity for everything after it.
    fn bump(&mut self, n: usize, align: usize) -> Option<usize> {
        let align_bytes = align.max(1).checked_mul(PAGE_SIZE)?;
        let span = n.checked_mul(PAGE_SIZE)?;

        // Pass 1: find a range that fits, without modifying any state.
        let mut j = self.cur;
        let (start, end) = loop {
            if j >= self.n {
                return None;
            }
            let r = self.ranges[j];
            let from = if j == self.cur { self.cursor.max(r.start) } else { r.start };
            // `from + align_bytes - 1` must not wrap; a range this close to
            // the top of the address space (and so every later one) cannot
            // satisfy the request.
            let start = from.checked_add(align_bytes - 1)? & !(align_bytes - 1);
            if let Some(end) = start.checked_add(span) {
                if end <= r.end {
                    break (start, end);
                }
            }
            j += 1;
        };

        // Pass 2: commit. Ranges that were skipped over give their remainder
        // to the free list (usable for single pages).
        while self.cur < j {
            let r = self.ranges[self.cur];
            let mut a = self.cursor.max(r.start);
            while a < r.end {
                self.push_free(a);
                a += PAGE_SIZE;
            }
            self.cur += 1;
            self.cursor = self.ranges[self.cur].start;
        }
        let mut a = self.cursor.max(self.ranges[self.cur].start);
        while a < start {
            self.push_free(a);
            a += PAGE_SIZE;
        }
        self.cursor = end;
        Some(start)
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

/// `mem` — RAM, `reserved` — everything that must not be handed out (DTB, initrd, kernel,
/// memreserve, reserved-memory including no-map). Returns `false` if the
/// range list overflowed (some memory is lost — safe, but
/// diagnostics matter for 8-GiB devices).
pub fn init(mem: &[Range], reserved: &[Range]) -> bool {
    let mut p = PMM.lock();
    p.n = 0;
    let mut n = 0;
    let mut ok = true;
    // Remember the original RAM ranges (page-aligned outward).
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

    // The refcount table covers the range [min_page, max_page) of physical RAM.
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
        // Reasonable limit: 64M pages (256 GiB of physical address
        // space) => 64 MiB of refcount. For SM6375 this is << 1 MiB.
        // A single-page RAM range would be degenerate: no refcount table.
        debug_assert!(span > 0, "RAM range must span at least one page");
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

/// Page reference counter (None — address outside RAM/table).
pub fn refcount(pa: usize) -> Option<u8> {
    let p = PMM.lock();
    p.ref_slot(pa).map(|s| unsafe { read_volatile(s) })
}

/// Number of detected double-frees.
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

/// n physically contiguous pages, alignment of align_pages pages (power of 2).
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

/// Free one page. Returns `false` if this was a double-free
/// (the page did not go into the free list).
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
                    // Double-free or freeing a reserved page.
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
                // Address outside RAM (for example MMIO) — ignore.
                all_ok = false;
            }
        }
    }
    all_ok
}

pub fn free_contiguous(pa: usize, n: usize) {
    let _ = free_inner(pa, n);
}

/// (total pages managed by the PMM, free pages)
pub fn stats() -> (usize, usize) {
    let p = PMM.lock();
    (p.total_pages, p.free_count + p.bump_remaining_pages())
}

/// Whether the physical address belongs to the original RAM (not an MMIO window).
/// Used by `device_create` to prevent mapping kernel/process memory
/// as a device.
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

/// Whether the complete non-empty byte range belongs to one contiguous RAM
/// region. Unlike `in_ram`, this rejects ranges that cross a hole or RAM edge.
pub fn in_ram_range(start: usize, size: usize) -> bool {
    let Some(end) = start.checked_add(size) else {
        return false;
    };
    if size == 0 {
        return false;
    }
    let p = PMM.lock();
    p.ram[..p.ram_n]
        .iter()
        .any(|r| start >= r.start && end <= r.end)
}

/// Range [first range .. bump cursor): everything handed out from the bump —
/// needed to clean the page-table cache before enabling the MMU.
pub fn bump_span() -> Range {
    let p = PMM.lock();
    if p.n == 0 {
        return Range::default();
    }
    Range { start: p.ranges[0].start, end: p.cursor }
}
