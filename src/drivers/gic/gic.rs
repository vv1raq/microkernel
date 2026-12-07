//! GICv3: распределитель (GICD), редистрибьюторы (GICR) и CPU-интерфейс
//! (`ICC_*`).
//!
//! Copyright 2023 The arm-gic Authors (original design and register code).
//!
//! Драйвер написан по мотивам `google/arm-gic` (файлы `src/gicv3.rs` и
//! `src/gicv3/registers.rs`, лицензия MIT OR Apache-2.0), но полностью
//! самодостаточен: внешних крейтов нет, регистры описаны смещениями и
//! читаются/пишутся через `read_volatile`/`write_volatile`, системные
//! регистры — через `msr`/`mrs`.
//!
//! Что взято из `arm-gic`:
//! * последовательность `setup`: `init_cpu` → `GICD_CTLR = ARE_S |
//!   EnableGrp1NS` → все SGI/PPI и SPI в группу 1 → `ICC_IGRPEN1_EL1 = 1`;
//! * `init_cpu`: `ICC_SRE_EL1 = 1`, пробуждение редистрибьютора через
//!   `GICR_WAKER`, `ICC_CTLR_EL1 = 0`;
//! * линейная адресация редистрибьюторов (`cpu * stride`), шаг 0x20000,
//!   при поддержке VLPIS — 0x40000;
//! * типы `IntId`, `Trigger`, `SgiTarget`, `SgiTargetGroup`,
//!   `InterruptGroup` и работа с `GICD_IROUTER`/`GICR_ISENABLER0`.
//!
//! Отличия от `arm-gic`: нет `safe-mmio`/`zerocopy`/`bitflags`; глобальный
//! экземпляр лежит под `SpinLock`, а горячий путь (`ack`/`eoi`) использует
//! функции без `self`, чтобы не брать лок в обработчике прерывания.
#![allow(dead_code)]

use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::SpinLock;
use core::arch::asm;
use core::hint::spin_loop;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

// ======================= IntId и вспомогательные типы =======================

/// Номер прерывания (SGI 0..15, PPI 16..31, SPI 32..1019).
#[derive(Copy, Clone, Eq, Ord, PartialOrd, PartialEq, Debug)]
pub struct IntId(u32);

impl IntId {
    /// «Нет прерывания» (ICC_IAR1_EL1).
    pub const SPECIAL_NONE: Self = Self(1023);
    /// Количество SGI.
    pub const SGI_COUNT: u32 = 16;
    /// Количество обычных PPI.
    pub const PPI_COUNT: u32 = 16;
    /// Максимум SPI (ID 32..1019).
    pub const MAX_SPI_COUNT: u32 = 988;

    pub const fn sgi(n: u32) -> Self {
        assert!(n < Self::SGI_COUNT);
        Self(n)
    }
    pub const fn ppi(n: u32) -> Self {
        assert!(n < Self::PPI_COUNT);
        Self(16 + n)
    }
    pub const fn spi(n: u32) -> Self {
        assert!(n < Self::MAX_SPI_COUNT);
        Self(32 + n)
    }
    pub const fn is_sgi(self) -> bool {
        self.0 < 16
    }
    pub const fn is_ppi(self) -> bool {
        16 <= self.0 && self.0 < 32
    }
    /// SGI или PPI: прерывание приватно для ядра (GICR).
    pub const fn is_private(self) -> bool {
        self.0 < 32
    }
    pub const fn is_spi(self) -> bool {
        32 <= self.0 && self.0 < 1020
    }
}

impl From<IntId> for u32 {
    fn from(v: IntId) -> Self {
        v.0
    }
}

/// Тип срабатывания прерывания.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Trigger {
    Edge,
    Level,
}

/// Группа прерывания для ack/eoi.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum InterruptGroup {
    Group0,
    Group1,
}

/// Куда послать SGI.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SgiTarget {
    /// Все ядра, кроме текущего (IRM = 1).
    All,
    /// Ядра, совпадающие по Aff3..Aff1 и битовой маске Aff0.
    List {
        affinity3: u8,
        affinity2: u8,
        affinity1: u8,
        target_list: u16,
    },
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SgiTargetGroup {
    Group0,
    /// Group 1 текущего состояния безопасности.
    CurrentGroup1,
    /// Group 1 другого состояния безопасности.
    OtherGroup1,
}

/// Маска номеров аффинности в MPIDR (Aff0..Aff3, без бита MT).
pub const AFF_MASK: u64 = 0xff_00ff_ffff;

// ============================ Смещения регистров ============================

mod gicd {
    pub const CTLR: usize = 0x0000;
    pub const TYPER: usize = 0x0004;
    pub const IGROUPR: usize = 0x0080;
    pub const ISENABLER: usize = 0x0100;
    pub const ICENABLER: usize = 0x0180;
    pub const IPRIORITYR: usize = 0x0400;
    pub const ICFGR: usize = 0x0C00;
    pub const IGRPMODR: usize = 0x0D00;
    /// 64-битные GICD_IROUTER для SPI; индекс — `intid - 32`.
    pub const IROUTER: usize = 0x6000;
}

mod gicr {
    pub const TYPER: usize = 0x0008;
    pub const WAKER: usize = 0x0014;
    /// Смещение блока SGI/PPI внутри кадра редистрибьютора.
    pub const SGI_OFFSET: usize = 0x10000;
}

mod sgi {
    pub const IGROUPR0: usize = 0x0080;
    pub const ISENABLER0: usize = 0x0100;
    pub const ICENABLER0: usize = 0x0180;
    pub const IPRIORITYR: usize = 0x0400;
    pub const ICFGR: usize = 0x0C00;
    pub const IGRPMODR0: usize = 0x0D00;
}

// GICD_CTLR
const GICD_CTLR_RWP: u32 = 1 << 31;
const GICD_CTLR_ARE_S: u32 = 1 << 4;
const GICD_CTLR_ENABLE_GRP1NS: u32 = 1 << 1;

// GICR_WAKER
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;
const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;

// ============================ Доступ к регистрам ============================

#[inline]
fn r32(base: usize, off: usize) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}
#[inline]
fn w32(base: usize, off: usize, v: u32) {
    unsafe { write_volatile((base + off) as *mut u32, v) }
}
#[inline]
fn w8(base: usize, off: usize, v: u8) {
    unsafe { write_volatile((base + off) as *mut u8, v) }
}
#[inline]
fn r64(base: usize, off: usize) -> u64 {
    unsafe { read_volatile((base + off) as *const u64) }
}
#[inline]
fn w64(base: usize, off: usize, v: u64) {
    unsafe { write_volatile((base + off) as *mut u64, v) }
}

/// Изменить один бит в массиве set/clear-enable регистров.
fn modify_bit(base: usize, off: usize, nth: usize, set: bool) {
    let addr = base + off + 4 * (nth / 32);
    let mask = 1u32 << (nth % 32);
    let old = unsafe { read_volatile(addr as *const u32) };
    let new = if set { old | mask } else { old & !mask };
    unsafe { write_volatile(addr as *mut u32, new) };
}

/// Размер окна редистрибьютора: 0x20000, а при VLPIS — 0x40000.
fn redistributor_window_size(gicr_base: usize, gic_v4: bool) -> usize {
    if !gic_v4 {
        return 0x20000;
    }
    let typer = r64(gicr_base, gicr::TYPER);
    if typer & (1 << 1) != 0 {
        0x40000
    } else {
        0x20000
    }
}

// ============================ Системные регистры ============================

#[inline]
fn icc_sre_enable() {
    unsafe {
        asm!(
            "mov {t}, #1",
            "msr S3_0_C12_C12_5, {t}", // ICC_SRE_EL1
            "isb",
            t = out(reg) _,
            options(nostack),
        )
    }
}

#[inline]
fn icc_ctlr_write(v: u64) {
    unsafe {
        asm!("msr S3_0_C12_C12_4, {v}", "isb", v = in(reg) v, options(nostack))
    }
}

#[inline]
fn icc_pmr_write(v: u64) {
    unsafe { asm!("msr S3_0_C4_C6_0, {v}", v = in(reg) v, options(nostack)) }
}

#[inline]
fn icc_igrpen1_write(enable: bool) {
    unsafe {
        asm!(
            "msr S3_0_C12_C12_7, {v}", // ICC_IGRPEN1_EL1
            "isb",
            v = in(reg) enable as u64,
            options(nostack),
        )
    }
}

/// ICC_IAR1_EL1: подтвердить Group 1.
#[inline]
fn icc_iar1_read() -> u32 {
    let v: u64;
    unsafe { asm!("mrs {}, S3_0_C12_C12_0", out(reg) v, options(nomem, nostack)) };
    v as u32
}

/// ICC_EOIR1_EL1: завершить Group 1.
#[inline]
fn icc_eoir1_write(intid: u32) {
    unsafe {
        asm!(
            "msr S3_0_C12_C12_1, {v}",
            "isb",
            v = in(reg) intid as u64,
            options(nostack),
        )
    }
}

/// ICC_SGI1R_EL1: послать SGI в Group 1 текущего состояния.
#[inline]
fn icc_sgi1r_write(v: u64) {
    unsafe {
        asm!(
            "dsb ishst",
            "msr S3_0_C12_C11_5, {v}",
            "isb",
            v = in(reg) v,
            options(nostack),
        )
    }
}

// =============================== Драйвер ====================================

/// GICv3. `cpu` во всех методах — линейный индекс редистрибьютора
/// (`0..cpu_count`), как в `arm-gic`.
pub struct GicV3 {
    gicd: usize,
    gicr_base: usize,
    cpu_count: usize,
    gicr_stride: usize,
}

impl GicV3 {
    /// # Safety
    /// `gicd` и `gicr_base` должны быть отображены как Device-память и
    /// больше нигде не использоваться напрямую.
    pub unsafe fn new(
        gicd: usize,
        gicr_base: usize,
        cpu_count: usize,
        gic_v4: bool,
    ) -> Self {
        Self {
            gicd,
            gicr_base,
            cpu_count,
            gicr_stride: redistributor_window_size(gicr_base, gic_v4),
        }
    }

    fn gicr(&self, cpu: usize) -> usize {
        assert!(cpu < self.cpu_count);
        let mapped = GICR_MAP[cpu].load(Ordering::Acquire);
        let frame = if mapped == NO_FRAME { cpu } else { mapped };
        self.gicr_base + frame * self.gicr_stride
    }

    fn sgi(&self, cpu: usize) -> usize {
        self.gicr(cpu) + gicr::SGI_OFFSET
    }

    fn num_spis(&self) -> u32 {
        let it_lines = r32(self.gicd, gicd::TYPER) & 0x1f;
        (32 * it_lines).min(IntId::MAX_SPI_COUNT)
    }

    /// Дождаться окончания записи в GICD_CTLR (RWP).
    pub fn gicd_barrier(&self) {
        while r32(self.gicd, gicd::CTLR) & GICD_CTLR_RWP != 0 {
            spin_loop();
        }
    }

    /// Полная инициализация: дистрибьютор, все редистрибьюторы и текущий CPU.
    pub fn setup(&mut self, cpu: usize) {
        self.init_cpu(cpu);

        // ARE_S | EnableGrp1NS (как arm-gic; бит ARE_S используется и на
        // non-secure EL1 в QEMU, где security extensions выключены).
        w32(self.gicd, gicd::CTLR, GICD_CTLR_ARE_S | GICD_CTLR_ENABLE_GRP1NS);
        self.gicd_barrier();

        // Все SGI/PPI каждого редистрибьютора — в Group 1.
        for c in 0..self.cpu_count {
            w32(self.sgi(c), sgi::IGROUPR0, 0xffff_ffff);
        }

        // Все SPI — в Group 1.
        let max_reg = self.num_spis() as usize + 32;
        let mut i = 32;
        while i < max_reg {
            let bits = if max_reg - i >= 32 {
                0xffff_ffff
            } else {
                (1u32 << (max_reg - i)) - 1
            };
            w32(self.gicd, gicd::IGROUPR + 4 * (i / 32), bits);
            i += 32;
        }

        // ICC_IGRPEN1_EL1 = 1.
        icc_igrpen1_write(true);
    }

    /// Инициализация редистрибьютора и CPU-интерфейса текущего ядра.
    pub fn init_cpu(&mut self, cpu: usize) {
        icc_sre_enable();

        // Если ядро уже разбужено, ошибка не важна.
        let _ = self.redistributor_mark_core_awake(cpu);

        // EOImode=0, раздельные группы прерываний (значение сброса).
        icc_ctlr_write(0);
    }

    /// GICR_WAKER: сообщить, что ядро проснулось, и дождаться ChildrenAsleep=0.
    fn redistributor_mark_core_awake(&mut self, cpu: usize) -> bool {
        let r = self.gicr(cpu);
        let mut waker = r32(r, gicr::WAKER);
        if waker & GICR_WAKER_CHILDREN_ASLEEP == 0 {
            return false; // уже проснулся
        }
        waker &= !GICR_WAKER_PROCESSOR_SLEEP;
        w32(r, gicr::WAKER, waker);
        while r32(r, gicr::WAKER) & GICR_WAKER_CHILDREN_ASLEEP != 0 {
            spin_loop();
        }
        true
    }

    /// Включить/выключить Group 1 для текущего состояния безопасности.
    pub fn enable_group1(enable: bool) {
        icc_igrpen1_write(enable);
    }

    /// Включить/выключить прерывание. Для SGI/PPI нужен номер CPU.
    pub fn enable_interrupt(&mut self, intid: IntId, cpu: Option<usize>, enable: bool) {
        if intid.is_private() {
            let base = self.sgi(cpu.expect("SGI/PPI needs a CPU"));
            let off = if enable { sgi::ISENABLER0 } else { sgi::ICENABLER0 };
            // ISENABLER0/ICENABLER0 — одиночные 32-битные регистры для ID 0..31.
            modify_bit(base, off, intid.0 as usize, true);
        } else {
            let off = if enable {
                gicd::ISENABLER
            } else {
                gicd::ICENABLER
            };
            modify_bit(self.gicd, off, intid.0 as usize, true);
        }
    }

    /// Приоритет прерывания (меньше — важнее).
    pub fn set_interrupt_priority(
        &mut self,
        intid: IntId,
        cpu: Option<usize>,
        priority: u8,
    ) {
        if intid.is_private() {
            let base = self.sgi(cpu.expect("SGI/PPI needs a CPU"));
            w8(base, sgi::IPRIORITYR + intid.0 as usize, priority);
        } else {
            w8(self.gicd, gicd::IPRIORITYR + intid.0 as usize, priority);
        }
    }

    /// Тип срабатывания (level/edge).
    pub fn set_trigger(&mut self, intid: IntId, cpu: Option<usize>, trigger: Trigger) {
        let index = (intid.0 / 16) as usize;
        let bit = 1u32 << (((intid.0 % 16) * 2) + 1);
        let (base, off) = if intid.is_private() {
            (self.sgi(cpu.expect("SGI/PPI needs a CPU")), sgi::ICFGR)
        } else {
            (self.gicd, gicd::ICFGR)
        };
        let old = r32(base, off + 4 * index);
        let new = match trigger {
            Trigger::Edge => old | bit,
            Trigger::Level => old & !bit,
        };
        w32(base, off + 4 * index, new);
    }

    /// Включить SPI и направить его на ядро с указанным MPIDR.
    pub fn route_spi(&mut self, intid: IntId, target_mpidr: u64) {
        let idx = (intid.0 - 32) as usize;
        w64(self.gicd, gicd::IROUTER + 8 * idx, target_mpidr & AFF_MASK);
    }

    /// ICC_PMR_EL1: маска приоритета. 0xff пропускает все приоритеты.
    pub fn set_priority_mask(min_priority: u8) {
        icc_pmr_write(min_priority as u64);
    }

    /// Подтвердить прерывание группы `group`.
    pub fn get_and_acknowledge_interrupt(group: InterruptGroup) -> Option<IntId> {
        let id = match group {
            InterruptGroup::Group1 => icc_iar1_read(),
            // Group 0 в этом ядре не используется; на всякий случай читаем IAR0.
            InterruptGroup::Group0 => {
                let v: u64;
                unsafe {
                    asm!("mrs {}, S3_0_C12_C8_0", out(reg) v, options(nomem, nostack))
                };
                v as u32
            }
        };
        if id == IntId::SPECIAL_NONE.0 {
            None
        } else {
            Some(IntId(id))
        }
    }

    /// Завершить обработку прерывания группы `group`.
    pub fn end_interrupt(intid: IntId, group: InterruptGroup) {
        match group {
            InterruptGroup::Group1 => icc_eoir1_write(intid.0),
            InterruptGroup::Group0 => unsafe {
                asm!(
                    "msr S3_0_C12_C8_1, {v}",
                    "isb",
                    v = in(reg) intid.0 as u64,
                    options(nostack),
                )
            },
        }
    }

    /// Послать SGI ядрам, выбранным `target`.
    pub fn send_sgi(intid: IntId, target: SgiTarget, group: SgiTargetGroup) {
        assert!(intid.is_sgi());

        let value = match target {
            SgiTarget::All => (u64::from(intid.0 & 0x0f) << 24) | (1 << 40),
            SgiTarget::List {
                affinity3,
                affinity2,
                affinity1,
                target_list,
            } => {
                u64::from(target_list)
                    | (u64::from(affinity1) << 16)
                    | (u64::from(intid.0 & 0x0f) << 24)
                    | (u64::from(affinity2) << 32)
                    | (u64::from(affinity3) << 48)
            }
        };

        match group {
            SgiTargetGroup::Group0 => unsafe {
                asm!(
                    "dsb ishst",
                    "msr S3_0_C12_C11_3, {v}",
                    "isb",
                    v = in(reg) value,
                    options(nostack),
                )
            },
            SgiTargetGroup::CurrentGroup1 => icc_sgi1r_write(value),
            SgiTargetGroup::OtherGroup1 => unsafe {
                asm!(
                    "dsb ishst",
                    "msr S3_0_C12_C11_1, {v}",
                    "isb",
                    v = in(reg) value,
                    options(nostack),
                )
            },
        }
    }
}

// ======================= Глобальный экземпляр и API ядра ====================

static GIC: SpinLock<Option<GicV3>> = SpinLock::new(None);
static CPU_COUNT: AtomicUsize = AtomicUsize::new(0);
/// `GicV3::setup` уже выполнен (дистрибьютор сконфигурирован).
static DIST_READY: AtomicBool = AtomicBool::new(false);

const NO_FRAME: usize = usize::MAX;
/// Логический CPU (индекс в DTB) → кадр GICR. На некоторых SoC порядок
/// редистрибьюторов не совпадает с порядком `cpu@N`, поэтому кадр ищется по
/// `GICR_TYPER.Affinity_Value`, а не по номеру.
static GICR_MAP: [AtomicUsize; crate::config::MAX_CPUS] =
    [const { AtomicUsize::new(NO_FRAME) }; crate::config::MAX_CPUS];
static GICR_BASE: AtomicUsize = AtomicUsize::new(0);
static GICR_STRIDE: AtomicUsize = AtomicUsize::new(0);

fn with<R>(f: impl FnOnce(&mut GicV3) -> R) -> Option<R> {
    // Лок не IRQ-safe сам по себе: если прерваться под ним, обработчик
    // может попытаться взять его снова на этом же ядре.
    let d = irq_save();
    let r = {
        let mut guard = GIC.lock();
        guard.as_mut().map(f)
    };
    irq_restore(d);
    r
}

/// Сырой номер прерывания → `IntId`.
fn intid_of(n: u32) -> Option<IntId> {
    match n {
        0..=15 => Some(IntId::sgi(n)),
        16..=31 => Some(IntId::ppi(n - 16)),
        32..=1019 => Some(IntId::spi(n - 32)),
        _ => None,
    }
}

/// Инициализация распределителя (один раз, на загрузочном ядре).
///
/// `cpu_count` — число редистрибьюторов (обычно число CPU из DTB).
pub fn init_distributor(gicd: usize, gicr: usize, cpu_count: usize) {
    // `gic_v4 = true` включает автоопределение шага кадров по
    // GICR_TYPER.VLPIS, как в arm-gic: 0x20000 для GICv3 и 0x40000 для
    // реализации с виртуальными LPI.
    let stride = redistributor_window_size(gicr, true);
    GICR_BASE.store(gicr, Ordering::Release);
    GICR_STRIDE.store(stride, Ordering::Release);
    for i in 0..crate::config::MAX_CPUS {
        GICR_MAP[i].store(NO_FRAME, Ordering::Relaxed);
    }
    let gic = unsafe { GicV3::new(gicd, gicr, cpu_count, true) };
    CPU_COUNT.store(cpu_count, Ordering::Relaxed);
    *GIC.lock() = Some(gic);
}

/// Найти кадр редистрибьютора по MPIDR текущего CPU и запомнить соответствие.
/// Возвращает `false`, если affinity не найден (тогда используется линейный
/// индекс — как в QEMU virt).
pub fn bind_redistributor(cpu: usize, mpidr: u64) -> bool {
    if cpu >= crate::config::MAX_CPUS {
        return false;
    }
    let base = GICR_BASE.load(Ordering::Acquire);
    let stride = GICR_STRIDE.load(Ordering::Acquire);
    let count = CPU_COUNT.load(Ordering::Relaxed);
    if base == 0 || stride == 0 {
        return false;
    }
    let want = mpidr & AFF_MASK;
    for frame in 0..count {
        let typer = r64(base + frame * stride, gicr::TYPER);
        let aff = (typer >> 32) & AFF_MASK;
        if aff == want {
            GICR_MAP[cpu].store(frame, Ordering::Release);
            return true;
        }
    }
    false
}

/// Инициализация редистрибьютора и CPU-интерфейса текущего ядра.
///
/// `_mpidr` оставлен для совместимости API: `arm-gic` адресует
/// редистрибьюторы линейным индексом `cpu`.
pub fn init_cpu(cpu: usize, mpidr: u64) -> bool {
    if cpu >= CPU_COUNT.load(Ordering::Relaxed) {
        return false;
    }
    // На реальном железе порядок GICR не обязан совпадать с DTB; привязка
    // по affinity гарантирует, что SGI/PPI попадут в редистрибьютор этого ядра.
    if !bind_redistributor(cpu, mpidr) && GICR_MAP[cpu].load(Ordering::Acquire) == NO_FRAME {
        crate::kprintln!("gic: no GICR frame for CPU {} (mpidr {:#x}), using linear index", cpu, mpidr);
    }
    let d = irq_save();
    let ok = {
        let mut guard = GIC.lock();
        match guard.as_mut() {
            None => false,
            Some(gic) => {
                // Первый вызов конфигурирует дистрибьютор и все
                // редистрибьюторы, последующие — только редистрибьютор и
                // ICC-регистры своего CPU.
                let first = !DIST_READY.swap(true, Ordering::AcqRel);
                if first {
                    gic.setup(cpu);
                } else {
                    gic.init_cpu(cpu);
                    GicV3::enable_group1(true);
                }

                // ICC_PMR_EL1: пропускать все приоритеты (как раньше 0xff).
                GicV3::set_priority_mask(0xff);

                // SGI 0..15 должны быть разрешены в GICR_ISENABLER0: на них
                // опираются межъядерные прерывания (IPI_RESCHED).
                for i in 0..IntId::SGI_COUNT {
                    gic.enable_interrupt(IntId::sgi(i), Some(cpu), true);
                }
                true
            }
        }
    };
    irq_restore(d);
    ok
}

/// Включить PPI/SGI на ядре `cpu` (редистрибьютор уже разбужен).
pub fn enable_percpu(cpu: usize, intid: u32, prio: u8) {
    let Some(id) = intid_of(intid) else {
        return;
    };
    let _ = with(|gic| {
        gic.set_interrupt_priority(id, Some(cpu), prio);
        gic.set_trigger(id, Some(cpu), Trigger::Level);
        gic.enable_interrupt(id, Some(cpu), true);
    });
}

/// Включить SPI и направить его на ядро с указанным MPIDR.
pub fn enable_spi(intid: u32, prio: u8, target_mpidr: u64) {
    let Some(id) = intid_of(intid) else {
        return;
    };
    if !id.is_spi() {
        return;
    }
    let _ = with(|gic| {
        gic.set_interrupt_priority(id, None, prio);
        gic.set_trigger(id, None, Trigger::Level);
        gic.route_spi(id, target_mpidr);
        gic.enable_interrupt(id, None, true);
    });
}

pub fn disable_spi(intid: u32) {
    if let Some(id) = intid_of(intid) {
        if id.is_spi() {
            let _ = with(|gic| gic.enable_interrupt(id, None, false));
        }
    }
}

/// Выключить PPI/SGI на заданном ядре (для device IRQ общего вида).
pub fn disable_percpu(cpu: usize, intid: u32) {
    if let Some(id) = intid_of(intid) {
        let _ = with(|gic| gic.enable_interrupt(id, Some(cpu), false));
    }
}

/// Подтвердить прерывание (ICC_IAR1_EL1). `1023` — прерываний нет.
#[inline]
pub fn ack() -> u32 {
    match GicV3::get_and_acknowledge_interrupt(InterruptGroup::Group1) {
        Some(id) => u32::from(id),
        None => 1023,
    }
}

/// Завершить прерывание (ICC_EOIR1_EL1).
#[inline]
pub fn eoi(iar: u32) {
    if let Some(id) = intid_of(iar) {
        GicV3::end_interrupt(id, InterruptGroup::Group1);
    }
}

/// Послать SGI ядру с заданным MPIDR (Aff0 < 16).
pub fn send_sgi(target_mpidr: u64, intid: u32) {
    let aff0 = target_mpidr & 0xf;
    if intid >= IntId::SGI_COUNT || (target_mpidr & 0xff) >= 16 {
        return;
    }
    let target = SgiTarget::List {
        affinity3: ((target_mpidr >> 32) & 0xff) as u8,
        affinity2: ((target_mpidr >> 16) & 0xff) as u8,
        affinity1: ((target_mpidr >> 8) & 0xff) as u8,
        target_list: 1u16 << aff0,
    };
    GicV3::send_sgi(IntId::sgi(intid), target, SgiTargetGroup::CurrentGroup1);
}
