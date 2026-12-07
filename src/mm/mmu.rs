//! MMU: 4 KiB гранула, 48-бит VA, identity-отображение ядра (VA == PA), W^X.
//! RAM — Normal WB, устройства — Device-nGnRnE. Свободные участки RAM
//! отображаются блоками по 2 MiB, образ ядра — страницами 4 KiB с
//! правами по секциям (text RX, rodata R, data/bss/stack RW+XN).
//!
//! Блокировка: низкоуровневые функции (map_page, unmap_page, ...) вызываются
//! при удержанном `PT_LOCK`; `map_device` берёт его сам.
#![allow(dead_code)]
use super::pmm;
use super::range::{align_down, align_up, Range};
use crate::arch::aarch64::cache;
use crate::config::{self, PAGE_SIZE};
use crate::emergency_println;
use crate::sync::SpinLock;
use core::arch::asm;
use core::ptr::{addr_of, read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

pub const ADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000;

pub const PTE_TABLE: u64 = 0b11;
pub const PTE_PAGE: u64 = 0b11;
pub const PTE_BLOCK: u64 = 0b01;

pub const ATTR_IDX_DEVICE: u64 = 0 << 2;
pub const ATTR_IDX_NORMAL: u64 = 1 << 2;
pub const AP_RW_EL1: u64 = 0 << 6;
pub const AP_RW_ALL: u64 = 1 << 6;
pub const AP_RO_EL1: u64 = 2 << 6;
pub const AP_RO_ALL: u64 = 3 << 6;
pub const SH_OUTER: u64 = 2 << 8;
pub const SH_INNER: u64 = 3 << 8;
pub const AF: u64 = 1 << 10;
pub const NG: u64 = 1 << 11;
pub const PXN: u64 = 1 << 53;
pub const UXN: u64 = 1 << 54;
/// Программный бит: страницей владеет адресное пространство (освободить при unmap/destroy).
pub const SW_OWNED: u64 = 1 << 55;

pub const ATTR_KERNEL_RW: u64 = ATTR_IDX_NORMAL | AP_RW_EL1 | SH_INNER | AF | PXN | UXN;
pub const ATTR_KERNEL_RX: u64 = ATTR_IDX_NORMAL | AP_RO_EL1 | SH_INNER | AF | UXN;
pub const ATTR_KERNEL_RO: u64 = ATTR_IDX_NORMAL | AP_RO_EL1 | SH_INNER | AF | PXN | UXN;
pub const ATTR_DEVICE: u64 = ATTR_IDX_DEVICE | AP_RW_EL1 | SH_OUTER | AF | PXN | UXN;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MapError {
    NoMemory,
    Exists,
    Conflict,
    NotMapped,
    OutOfRange,
    Misaligned,
}

pub static PT_LOCK: SpinLock<()> = SpinLock::new(());
static KERNEL_L0: AtomicUsize = AtomicUsize::new(0);
static KERNEL_L1: AtomicUsize = AtomicUsize::new(0);

extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
}

fn sym(p: *const u8) -> usize {
    p as usize
}

pub fn kernel_image() -> Range {
    unsafe { Range { start: sym(addr_of!(__kernel_start)), end: sym(addr_of!(__kernel_end)) } }
}

pub fn kernel_l0() -> usize {
    KERNEL_L0.load(Ordering::Acquire)
}
pub fn kernel_l1() -> usize {
    KERNEL_L1.load(Ordering::Acquire)
}

/// TTBR0 ядра (ASID 0) — используется, когда поток не привязан к процессу.
pub fn kernel_ttbr0() -> u64 {
    kernel_l0() as u64
}

/// Переключить TTBR0 и выполнить isb. Код/стек ядра identity-отображены
/// в любом адресном пространстве, поэтому менять TTBR0 можно на ходу.
pub fn activate_ttbr0(value: u64) {
    unsafe { asm!("msr ttbr0_el1, {}", "isb", in(reg) value, options(nostack)) };
}

fn kernel_attrs_for(pa: usize) -> u64 {
    unsafe {
        let (ts, te) = (sym(addr_of!(__text_start)), sym(addr_of!(__text_end)));
        let (rs, re) = (sym(addr_of!(__rodata_start)), sym(addr_of!(__rodata_end)));
        if pa >= ts && pa < te {
            ATTR_KERNEL_RX
        } else if pa >= rs && pa < re {
            ATTR_KERNEL_RO
        } else {
            ATTR_KERNEL_RW
        }
    }
}

#[inline]
pub fn idx(va: usize, level: usize) -> usize {
    (va >> (39 - 9 * level)) & 0x1ff
}

fn rd(t: *const u64, i: usize) -> u64 {
    unsafe { read_volatile(t.add(i)) }
}
fn wr(t: *mut u64, i: usize, v: u64) {
    unsafe { write_volatile(t.add(i), v) }
}

fn next_table(t: *mut u64, i: usize, create: bool) -> Result<*mut u64, MapError> {
    let e = rd(t, i);
    if e & 3 == 3 {
        return Ok((e & ADDR_MASK) as *mut u64);
    }
    if e != 0 {
        return Err(MapError::Conflict);
    }
    if !create {
        return Err(MapError::NotMapped);
    }
    let pa = pmm::alloc_page().ok_or(MapError::NoMemory)?;
    wr(t, i, pa as u64 | PTE_TABLE);
    Ok(pa as *mut u64)
}

fn walk_to_l3(l0: usize, va: usize, create: bool) -> Result<*mut u64, MapError> {
    let t1 = next_table(l0 as *mut u64, idx(va, 0), create)?;
    let t2 = next_table(t1, idx(va, 1), create)?;
    next_table(t2, idx(va, 2), create)
}

fn dsb_ishst() {
    unsafe { asm!("dsb ishst", options(nostack)) };
}

/// Отобразить страницу 4 KiB. Вызывать при удержанном PT_LOCK.
pub fn map_page(l0: usize, va: usize, pa: usize, attr: u64) -> Result<(), MapError> {
    if (va | pa) & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let t3 = walk_to_l3(l0, va, true)?;
    let i = idx(va, 3);
    if rd(t3, i) != 0 {
        return Err(MapError::Exists);
    }
    wr(t3, i, (pa as u64 & ADDR_MASK) | attr | PTE_PAGE);
    dsb_ishst();
    Ok(())
}

/// Отобразить блок 2 MiB.
pub fn map_block_2m(l0: usize, va: usize, pa: usize, attr: u64) -> Result<(), MapError> {
    if (va | pa) & (config::BLOCK_2M - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let t1 = next_table(l0 as *mut u64, idx(va, 0), true)?;
    let t2 = next_table(t1, idx(va, 1), true)?;
    let i = idx(va, 2);
    if rd(t2, i) != 0 {
        return Err(MapError::Exists);
    }
    wr(t2, i, (pa as u64 & ADDR_MASK) | attr | PTE_BLOCK);
    dsb_ishst();
    Ok(())
}

/// Изменить атрибуты уже отображённой страницы, сохранив физический адрес.
/// Возвращает прежний дескриптор или `None`, если страница не отображена.
/// TLB сбрасывает вызывающий.
pub fn set_attr(l0: usize, va: usize, attr: u64) -> Option<u64> {
    let t3 = walk_to_l3(l0, va, false).ok()?;
    let i = idx(va, 3);
    let e = rd(t3, i);
    if e & 3 != 3 {
        return None;
    }
    wr(t3, i, (e & ADDR_MASK) | attr | PTE_PAGE);
    dsb_ishst();
    Some(e)
}

/// Снять отображение страницы; возвращает прежний дескриптор.
/// TLB сбрасывает вызывающий.
pub fn unmap_page(l0: usize, va: usize) -> Option<u64> {
    let t3 = walk_to_l3(l0, va, false).ok()?;
    let i = idx(va, 3);
    let e = rd(t3, i);
    if e & 3 != 3 {
        return None;
    }
    wr(t3, i, 0);
    dsb_ishst();
    Some(e)
}

/// VA -> (PA, дескриптор); понимает блоки L1/L2 и страницы L3.
pub fn translate(l0: usize, va: usize) -> Option<(usize, u64)> {
    let mut t = l0 as *const u64;
    for level in 0..4 {
        let e = rd(t, idx(va, level));
        if e & 1 == 0 {
            return None;
        }
        if level == 3 {
            return if e & 3 == 3 { Some((((e & ADDR_MASK) as usize) | (va & 0xfff), e)) } else { None };
        }
        if e & 3 == 1 {
            if level == 0 {
                return None;
            }
            let mask = (1usize << (39 - 9 * level)) - 1;
            return Some((((e & ADDR_MASK) as usize & !mask) | (va & mask), e));
        }
        t = (e & ADDR_MASK) as *const u64;
    }
    None
}

// ---------- TLB ----------
pub fn tlb_flush_all() {
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
}
pub fn tlb_flush_va_global(va: usize) {
    let v = (va as u64) >> 12;
    unsafe { asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) v, options(nostack)) };
}
pub fn tlb_flush_va(va: usize, asid: u16) {
    let v = ((asid as u64) << 48) | ((va as u64) >> 12);
    unsafe { asm!("dsb ishst", "tlbi vae1is, {}", "dsb ish", "isb", in(reg) v, options(nostack)) };
}
pub fn tlb_flush_asid(asid: u16) {
    let v = (asid as u64) << 48;
    unsafe { asm!("dsb ishst", "tlbi aside1is, {}", "dsb ish", "isb", in(reg) v, options(nostack)) };
}

// ---------- Инициализация ----------

/// Построить таблицы ядра. `ram` — отображаемая RAM (без no-map регионов),
/// `devices` — MMIO, нужное сразу (например консоль).
pub fn init(ram: &[Range], devices: &[Range]) -> Result<(), MapError> {
    // 6–8 GiB RAM на SM6375 всё ещё должна помещаться в identity-окно.
    for r in ram.iter().chain(devices.iter()) {
        if r.end > config::USER_VA_BASE || r.end <= r.start {
            return Err(MapError::OutOfRange);
        }
    }
    let _g = PT_LOCK.lock();
    let l0 = pmm::alloc_page().ok_or(MapError::NoMemory)?;
    let l1 = pmm::alloc_page().ok_or(MapError::NoMemory)?;
    wr(l0 as *mut u64, 0, l1 as u64 | PTE_TABLE);
    // L2-таблицы для общих слотов создаются заранее: все адресные пространства
    // копируют эти L1-записи, поэтому позднейшие правки идут только в общие L2/L3.
    for i in 0..config::KERNEL_L1_SLOTS {
        let l2 = pmm::alloc_page().ok_or(MapError::NoMemory)?;
        wr(l1 as *mut u64, i, l2 as u64 | PTE_TABLE);
    }
    KERNEL_L0.store(l0, Ordering::Release);
    KERNEL_L1.store(l1, Ordering::Release);

    let img = kernel_image();
    let ks = align_down(img.start, config::BLOCK_2M);
    let ke = align_up(img.end, config::BLOCK_2M);

    for r in ram {
        let (start, end) = (align_up(r.start, PAGE_SIZE), align_down(r.end, PAGE_SIZE));
        if end > config::USER_VA_BASE {
            return Err(MapError::OutOfRange);
        }
        let mut pa = start;
        while pa < end {
            if pa >= ks && pa < ke {
                map_page(l0, pa, pa, kernel_attrs_for(pa))?;
                pa += PAGE_SIZE;
            } else if pa % config::BLOCK_2M == 0 && pa + config::BLOCK_2M <= end {
                map_block_2m(l0, pa, pa, ATTR_KERNEL_RW)?;
                pa += config::BLOCK_2M;
            } else {
                map_page(l0, pa, pa, ATTR_KERNEL_RW)?;
                pa += PAGE_SIZE;
            }
        }
    }
    for d in devices {
        map_device_locked(l0, d.start, d.end - d.start)?;
    }
    Ok(())
}

fn map_device_locked(l0: usize, pa: usize, size: usize) -> Result<(), MapError> {
    let start = align_down(pa, PAGE_SIZE);
    let end = align_up(pa + size, PAGE_SIZE);
    if end > config::USER_VA_BASE {
        return Err(MapError::OutOfRange);
    }
    let mut a = start;
    while a < end {
        match map_page(l0, a, a, ATTR_DEVICE) {
            Ok(()) | Err(MapError::Exists) => {}
            Err(e) => return Err(e),
        }
        a += PAGE_SIZE;
    }
    Ok(())
}

/// Identity-отображение MMIO как Device-nGnRnE (вызывать до probe драйвера).
pub fn map_device(pa: usize, size: usize) -> Result<(), MapError> {
    let _g = PT_LOCK.lock();
    map_device_locked(kernel_l0(), pa, size)
}

/// Включить MMU на текущем CPU (используется и вторичными ядрами).
pub fn enable_on_this_cpu(flush: bool) {
    let l0 = kernel_l0();
    if flush {
        // Данные могли писаться при выключенных кэшах: сбросить кэш образа и таблиц.
        let img = kernel_image();
        cache::clean_inval_dcache_range(img.start, img.end);
        let span = pmm::bump_span();
        cache::clean_inval_dcache_range(span.start, span.end);
    }

    let parange: u64;
    unsafe { asm!("mrs {}, id_aa64mmfr0_el1", out(reg) parange, options(nomem, nostack)) };
    let ips = (parange & 0xf).min(5);
    let mair: u64 = 0x00 | (0xff << 8) | (0x44 << 16); // 0 Device-nGnRnE, 1 Normal WB, 2 Normal NC
    // T0SZ=16, IRGN0/ORGN0=WB WA, SH0=inner, TG0=4K, EPD1=1, TG1=4K, IPS
    let tcr: u64 = 16 | (1 << 8) | (1 << 10) | (3 << 12) | (1 << 23) | (2 << 30) | (ips << 32);
    // M | SA | SA0 | C | I | WXN
    let mut sctlr_set: u64 = (1 << 0) | (1 << 3) | (1 << 4) | (1 << 2) | (1 << 12) | (1 << 19);
    if config::HARDEN_PAN {
        // ID_AA64MMFR1_EL1.PAN[23:20] != 0 => FEAT_PAN. SPAN=1 заставляет
        // аппаратуру выставлять PSTATE.PAN при входе в EL1 из EL0.
        let mmfr1: u64;
        unsafe { asm!("mrs {}, id_aa64mmfr1_el1", out(reg) mmfr1, options(nomem, nostack)) };
        if (mmfr1 >> 20) & 0xf != 0 {
            sctlr_set |= 1 << 23; // SCTLR_EL1.SPAN
        }
    }
    unsafe {
        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1, {tcr}",
            "msr ttbr0_el1, {ttbr}",
            "isb",
            "tlbi vmalle1",
            "dsb nsh",
            "isb",
            "ic iallu",
            "dsb nsh",
            "isb",
            "mrs {t}, sctlr_el1",
            "orr {t}, {t}, {set}",
            "msr sctlr_el1, {t}",
            "isb",
            mair = in(reg) mair,
            tcr = in(reg) tcr,
            ttbr = in(reg) l0 as u64,
            set = in(reg) sctlr_set,
            t = out(reg) _,
            options(nostack),
        );
    }
}

/// Сделать физическую страницу недоступной в kernel identity mapping —
/// guard-страница под стеком потока. При необходимости разбивает 2 MiB блок
/// на таблицу 4 KiB страниц. Сама страница остаётся выделенной PMM (иначе
/// она могла бы быть отдана процессу и снова замаплена по этому VA).
pub fn guard_kernel_page(pa: usize) -> Result<(), MapError> {
    if pa & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let _g = PT_LOCK.lock();
    let l0 = kernel_l0();
    let l1 = next_table(l0 as *mut u64, idx(pa, 0), false)?;
    let l2 = next_table(l1, idx(pa, 1), false)?;
    let i2 = idx(pa, 2);
    let e2 = rd(l2, i2);
    let l3 = if e2 & 3 == 3 {
        (e2 & ADDR_MASK) as *mut u64
    } else if e2 & 3 == 1 {
        // Разбить 2 MiB блок на 512 страниц.
        let table = pmm::alloc_page().ok_or(MapError::NoMemory)? as *mut u64;
        let base = (e2 & ADDR_MASK) as usize;
        for k in 0..512 {
            wr(table, k, ((base + k * PAGE_SIZE) as u64 & ADDR_MASK) | ATTR_KERNEL_RW | PTE_PAGE);
        }
        wr(l2, i2, table as u64 | PTE_TABLE);
        dsb_ishst();
        table
    } else {
        return Err(MapError::NotMapped);
    };
    let i3 = idx(pa, 3);
    wr(l3, i3, 0);
    dsb_ishst();
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
    Ok(())
}

/// Восстановить identity mapping guard-страницы перед возвратом её в PMM.
pub fn unguard_kernel_page(pa: usize) -> Result<(), MapError> {
    if pa & (PAGE_SIZE - 1) != 0 {
        return Err(MapError::Misaligned);
    }
    let _g = PT_LOCK.lock();
    let l0 = kernel_l0();
    let l1 = next_table(l0 as *mut u64, idx(pa, 0), false)?;
    let l2 = next_table(l1, idx(pa, 1), false)?;
    let l3 = next_table(l2, idx(pa, 2), false)?;
    wr(l3, idx(pa, 3), (pa as u64 & ADDR_MASK) | ATTR_KERNEL_RW | PTE_PAGE);
    dsb_ishst();
    unsafe { asm!("dsb ishst", "tlbi vmalle1is", "dsb ish", "isb", options(nostack)) };
    Ok(())
}

pub fn is_enabled() -> bool {
    let s: u64;
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) s, options(nomem, nostack)) };
    s & 1 != 0
}

/// Включён ли SPAN (PSTATE.PAN выставляется на входе в EL1).
pub fn pan_enabled() -> bool {
    let s: u64;
    unsafe { asm!("mrs {}, sctlr_el1", out(reg) s, options(nomem, nostack)) };
    s & (1 << 23) != 0
}

/// Дамп обхода таблиц для VA (используется обработчиком исключений).
pub fn dump_va(va: usize) {
    if !is_enabled() {
        emergency_println!("page tables: MMU off");
        return;
    }
    let ttbr: u64;
    unsafe { asm!("mrs {}, ttbr0_el1", out(reg) ttbr, options(nomem, nostack)) };
    emergency_println!("page walk for VA {:#x} (TTBR0 {:#x}, ASID {})", va, ttbr & ADDR_MASK, ttbr >> 48);
    let mut t = (ttbr & ADDR_MASK) as *const u64;
    for level in 0..4 {
        let e = rd(t, idx(va, level));
        emergency_println!("  L{}[{:>3}] = {:#018x}", level, idx(va, level), e);
        if e & 1 == 0 || (level == 3) || e & 3 == 1 {
            break;
        }
        t = (e & ADDR_MASK) as *const u64;
    }
}
