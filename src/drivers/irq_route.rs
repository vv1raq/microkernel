//! Маршрутизация аппаратных IRQ в EL0-потоки.
//!
//! Устройство-капабилити содержит INTID. Поток-драйвер регистрируется как
//! обработчик (`register`): ядро разрешает IRQ в GIC и запоминает владельца.
//! При срабатывании прерывания ядро маскирует его в GIC, копит счётчик и будит
//! поток. `wait` блокируется до доставки, забирает одно событие и снова
//! разрешает IRQ в GIC (драйвер успевает очистить источник).
//!
//! Поддерживаются SPI (INTID >= 32): они единственные, которые имеет смысл
//! выдавать за пределы ядра. PPI/SGI остаются за ядром.
use crate::config;
use crate::drivers::gic;
use crate::sched;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};

const NONE: u16 = u16::MAX;

/// Владелец IRQ (tid) или `NONE`.
static OWNER: [AtomicU16; config::IRQ_TABLE_SIZE] =
    [const { AtomicU16::new(NONE) }; config::IRQ_TABLE_SIZE];
/// Накопленные, но ещё не забранные прерывания.
static PENDING: [AtomicU32; config::IRQ_TABLE_SIZE] =
    [const { AtomicU32::new(0) }; config::IRQ_TABLE_SIZE];

fn idx(intid: u32) -> Option<usize> {
    let i = intid as usize;
    if intid >= 32 && i < config::IRQ_TABLE_SIZE {
        Some(i)
    } else {
        None
    }
}

fn enable(intid: u32, cpu: usize) {
    if intid < 32 {
        gic::enable_percpu(cpu, intid, config::GIC_DEFAULT_PRIORITY);
    } else {
        let mpidr = sched::smp::cpu_mpidr(cpu);
        gic::enable_spi(intid, config::GIC_DEFAULT_PRIORITY, mpidr);
    }
}

fn disable(intid: u32, cpu: usize) {
    if intid < 32 {
        gic::disable_percpu(cpu, intid);
    } else {
        gic::disable_spi(intid);
    }
}

/// Назначить поток обработчиком `intid`. false — INTID не SPI, занят другим
/// потоком или вне таблицы.
pub fn register(intid: u32, tid: usize, cpu: usize) -> bool {
    let Some(i) = idx(intid) else {
        return false;
    };
    let prev = OWNER[i].load(Ordering::Acquire);
    if prev != NONE && prev as usize != tid {
        return false;
    }
    OWNER[i].store(tid as u16, Ordering::Release);
    PENDING[i].store(0, Ordering::Release);
    enable(intid, cpu);
    true
}

/// Снять регистрацию и заглушить IRQ.
pub fn unregister(intid: u32, cpu: usize) {
    if let Some(i) = idx(intid) {
        disable(intid, cpu);
        OWNER[i].store(NONE, Ordering::Release);
        PENDING[i].store(0, Ordering::Release);
    }
}

/// Вызывается из `irq_dispatch`: если у IRQ есть EL0-владелец, доставить ему
/// событие. Возвращает true, если прерывание «пользовательское».
pub fn deliver(intid: u32) -> bool {
    let Some(i) = idx(intid) else {
        return false;
    };
    let owner = OWNER[i].load(Ordering::Acquire);
    if owner == NONE {
        return false;
    }
    // Маскируем до обработки, иначе level-triggered IRQ будет штормить.
    disable(intid, 0);
    PENDING[i].fetch_add(1, Ordering::Release);
    sched::wake(owner as usize);
    true
}

/// Дождаться события от IRQ и разрешить его снова.
pub fn wait(intid: u32, cpu: usize) {
    let Some(i) = idx(intid) else {
        return;
    };
    // Разрешаем IRQ перед ожиданием: после доставки ядро его замаскировало.
    enable(intid, cpu);
    loop {
        if PENDING[i].load(Ordering::Acquire) > 0 {
            PENDING[i].fetch_sub(1, Ordering::AcqRel);
            return;
        }
        sched::block_current();
    }
}

/// Поток завершился: снять его регистрации, чтобы не будить переиспользованный tid.
pub fn thread_exit(tid: usize) {
    for i in 0..config::IRQ_TABLE_SIZE {
        if OWNER[i].load(Ordering::Acquire) as usize == tid {
            disable(i as u32, 0);
            OWNER[i].store(NONE, Ordering::Release);
            PENDING[i].store(0, Ordering::Release);
        }
    }
}

/// Текущий владелец IRQ (для самотеста).
pub fn owner(intid: u32) -> Option<usize> {
    idx(intid).and_then(|i| {
        let o = OWNER[i].load(Ordering::Acquire);
        if o == NONE { None } else { Some(o as usize) }
    })
}
