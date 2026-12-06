//! GICv3: распределитель (GICD), редистрибьюторы (GICR), системные регистры ICC_*.
#![allow(dead_code)]
use crate::config;
use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};

const GICD_CTLR: usize = 0x0000;
const GICD_TYPER: usize = 0x0004;
const GICD_IGROUPR: usize = 0x0080;
const GICD_ISENABLER: usize = 0x0100;
const GICD_ICENABLER: usize = 0x0180;
const GICD_IPRIORITYR: usize = 0x0400;
const GICD_ICFGR: usize = 0x0C00;
const GICD_IROUTER: usize = 0x6000;

const GICR_TYPER: usize = 0x08;
const GICR_WAKER: usize = 0x14;
const SGI_BASE: usize = 0x10000;
const GICR_IGROUPR0: usize = 0x80;
const GICR_ISENABLER0: usize = 0x100;
const GICR_ICENABLER0: usize = 0x180;
const GICR_IPRIORITYR: usize = 0x400;
const GICR_ICFGR0: usize = 0xC00;

pub const AFF_MASK: u64 = 0xff_00ff_ffff;

static GICD: AtomicUsize = AtomicUsize::new(0);
static GICR: AtomicUsize = AtomicUsize::new(0);
static GICR_SIZE: AtomicUsize = AtomicUsize::new(0);
static RD: [AtomicUsize; config::MAX_CPUS] = [const { AtomicUsize::new(0) }; config::MAX_CPUS];

fn r32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
fn w8(a: usize, v: u8) {
    unsafe { write_volatile(a as *mut u8, v) }
}
fn r64(a: usize) -> u64 {
    unsafe { read_volatile(a as *const u64) }
}
fn w64(a: usize, v: u64) {
    unsafe { write_volatile(a as *mut u64, v) }
}

fn wait_rwp(gicd: usize) {
    while r32(gicd + GICD_CTLR) & (1 << 31) != 0 {
        core::hint::spin_loop();
    }
}

/// Инициализация распределителя (один раз, на загрузочном ядре).
pub fn init_distributor(gicd: usize, gicr: usize, gicr_size: usize) {
    GICD.store(gicd, Ordering::Relaxed);
    GICR.store(gicr, Ordering::Relaxed);
    GICR_SIZE.store(gicr_size, Ordering::Relaxed);

    w32(gicd + GICD_CTLR, 0);
    wait_rwp(gicd);
    let lines = ((r32(gicd + GICD_TYPER) & 0x1f) as usize + 1) * 32;
    let lines = lines.min(1020);
    let mut i = 32;
    while i < lines {
        w32(gicd + GICD_IGROUPR + 4 * (i / 32), !0); // группа 1
        w32(gicd + GICD_ICENABLER + 4 * (i / 32), !0);
        i += 32;
    }
    let pr = u32::from_ne_bytes([config::GIC_DEFAULT_PRIORITY; 4]);
    let mut i = 32;
    while i < lines {
        w32(gicd + GICD_IPRIORITYR + i, pr);
        i += 4;
    }
    let mut i = 32;
    while i < lines {
        w32(gicd + GICD_ICFGR + 4 * (i / 16), 0); // level-sensitive
        i += 16;
    }
    // ARE | EnableGrp1(A) | EnableGrp0 — подходит и для DS=1, и для NS-вида
    w32(gicd + GICD_CTLR, 0x13);
    wait_rwp(gicd);
}

fn find_redistributor(mpidr: u64) -> Option<usize> {
    let want = ((((mpidr >> 32) & 0xff) as u32) << 24) | ((mpidr & 0xff_ffff) as u32);
    let base = GICR.load(Ordering::Relaxed);
    let end = base + GICR_SIZE.load(Ordering::Relaxed);
    let mut p = base;
    while p < end {
        let typer = r64(p + GICR_TYPER);
        if (typer >> 32) as u32 == want {
            return Some(p);
        }
        if typer & (1 << 4) != 0 {
            return None; // Last
        }
        p += if typer & (1 << 1) != 0 { 0x40000 } else { 0x20000 }; // VLPIS -> 4 кадра
    }
    None
}

/// Инициализация редистрибьютора и CPU-интерфейса текущего ядра.
pub fn init_cpu(cpu: usize, mpidr: u64) -> bool {
    let rd = match find_redistributor(mpidr & AFF_MASK) {
        Some(p) => p,
        None => return false,
    };
    RD[cpu].store(rd, Ordering::Relaxed);

    // разбудить редистрибьютор
    let w = r32(rd + GICR_WAKER);
    w32(rd + GICR_WAKER, w & !(1 << 1));
    while r32(rd + GICR_WAKER) & (1 << 2) != 0 {
        core::hint::spin_loop();
    }

    let sgi = rd + SGI_BASE;
    w32(sgi + GICR_IGROUPR0, !0);
    w32(sgi + GICR_ICENABLER0, !0);
    let pr = u32::from_ne_bytes([config::GIC_DEFAULT_PRIORITY; 4]);
    for i in 0..8 {
        w32(sgi + GICR_IPRIORITYR + 4 * i, pr);
    }
    w32(sgi + GICR_ICFGR0 + 4, 0); // PPI level
    w32(sgi + GICR_ISENABLER0, 0xffff); // SGI 0..15 включены

    unsafe {
        asm!(
            "mrs {t}, S3_0_C12_C12_5", // ICC_SRE_EL1
            "orr {t}, {t}, #1",
            "msr S3_0_C12_C12_5, {t}",
            "isb",
            "mov {t}, #0xff",
            "msr S3_0_C4_C6_0, {t}",   // ICC_PMR_EL1
            "msr S3_0_C12_C12_3, xzr", // ICC_BPR1_EL1
            "mov {t}, #1",
            "msr S3_0_C12_C12_7, {t}", // ICC_IGRPEN1_EL1
            "isb",
            t = out(reg) _,
            options(nostack),
        );
    }
    true
}

/// Включить PPI/SGI на ядре `cpu` (редистрибьютор уже найден).
pub fn enable_percpu(cpu: usize, intid: u32, prio: u8) {
    let sgi = RD[cpu].load(Ordering::Relaxed) + SGI_BASE;
    w8(sgi + GICR_IPRIORITYR + intid as usize, prio);
    w32(sgi + GICR_ISENABLER0, 1 << intid);
}

/// Включить SPI и направить на ядро с указанным MPIDR.
pub fn enable_spi(intid: u32, prio: u8, target_mpidr: u64) {
    let gicd = GICD.load(Ordering::Relaxed);
    w8(gicd + GICD_IPRIORITYR + intid as usize, prio);
    w64(gicd + GICD_IROUTER + 8 * intid as usize, target_mpidr & AFF_MASK);
    w32(gicd + GICD_ISENABLER + 4 * (intid as usize / 32), 1 << (intid % 32));
}

pub fn disable_spi(intid: u32) {
    let gicd = GICD.load(Ordering::Relaxed);
    w32(gicd + GICD_ICENABLER + 4 * (intid as usize / 32), 1 << (intid % 32));
}

/// Прочитать IAR1 (подтверждение прерывания).
#[inline]
pub fn ack() -> u32 {
    let v: u64;
    unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) v, options(nomem, nostack)) };
    v as u32
}

#[inline]
pub fn eoi(iar: u32) {
    unsafe { asm!("msr S3_0_C12_C12_1, {}", "isb", in(reg) iar as u64, options(nostack)) };
}

/// Послать SGI ядру с заданным MPIDR (Aff0 < 16).
pub fn send_sgi(target_mpidr: u64, intid: u32) {
    let aff0 = target_mpidr & 0xff;
    if aff0 >= 16 {
        return;
    }
    let v = (1u64 << aff0)
        | (((target_mpidr >> 8) & 0xff) << 16)
        | ((intid as u64 & 0xf) << 24)
        | (((target_mpidr >> 16) & 0xff) << 32)
        | (((target_mpidr >> 32) & 0xff) << 48);
    unsafe { asm!("dsb ishst", "msr S3_0_C12_C11_5, {}", "isb", in(reg) v, options(nostack)) };
}
