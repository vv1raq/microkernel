//! Qualcomm APPS watchdog (SM6375: `qcom,msm-watchdog` @ `0x0f41_0000`).
//!
//! Загрузчик (ABL) оставляет watchdog включённым. Если его не отключить и не
//! «кормить», устройство перезагружается через несколько секунд после старта
//! ядра — именно это описано в `docs/sm6375.md`.
//!
//! Драйвер минимальный: пробует выключить WDT (`WDT_EN = 0`), а если железо
//! не разрешает (secure watchdog), начинает периодически бить в `WDT_RST`.
//! Кормление вызывается из тика таймера на boot-CPU (`watchdog::kick`).
use crate::config;
use crate::fdt::Fdt;
use crate::mm::mmu;
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_volatile};

// ---- регистры APPS watchdog (совместимы с linux qcom-wdt) ----
const WDT_RST: usize = 0x00;
const WDT_EN: usize = 0x08;
const WDT_BARK_TIME: usize = 0x1c;
const WDT_BITE_TIME: usize = 0x24;
const WDT_STATUS: usize = 0x28;
const WDT_RESET_STATUS: usize = 0x2c;
const WDT_IRQ_STATUS: usize = 0x30;
const WDT_IRQ_EN: usize = 0x34;
const WDT_IRQ_CLEAR: usize = 0x38;

/// Бит в `WDT_STATUS`, показывающий, что watchdog включён.
const STATUS_ENABLED: u32 = 1;
/// Регистр `WDT_RST` — «пнуть» watchdog.
const RST_KICK: u32 = 1;

/// Compatible-строки, которые встречаются в DTB Qualcomm (от старых SoC до
/// SM6375). Более специфичные узлы идут первыми.
const COMPATIBLES: &[&str] = &[
    "qcom,sm6375-wdt",
    "qcom,kpss-wdt-sm6375",
    "qcom,kpss-wdt",
    "qcom,scss-wdt",
    "qcom,msm-watchdog",
];

#[derive(Clone, Copy)]
pub struct QcomWatchdog {
    base: usize,
    /// После успешного выключения кормить не нужно.
    disabled: bool,
    /// Сколько тиков назад последний раз кормили (диагностика).
    kicks: u64,
}

impl QcomWatchdog {
    pub const fn new(base: usize) -> Self {
        Self { base, disabled: false, kicks: 0 }
    }

    #[inline]
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    #[inline]
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Снять маску IRQ, выключить WDT и проверить результат.
    /// Возвращает `true`, если watchdog удалось выключить.
    pub fn disable(&mut self) -> bool {
        // Маска и очистка прерываний: bark-IRQ не должен попадать в GIC.
        self.w(WDT_IRQ_EN, 0);
        self.w(WDT_IRQ_CLEAR, 0xffff_ffff);
        self.w(WDT_EN, 0);
        // Барьер перед чтением статуса.
        unsafe { core::arch::asm!("dsb sy", options(nostack)) };

        let status = self.r(WDT_STATUS);
        let enabled_reg = (status & STATUS_ENABLED) != 0 || self.r(WDT_EN) != 0;
        // Сброс «cause» от предыдущей загрузки, чтобы диагностика не путала.
        self.w(WDT_RESET_STATUS, 0xffff_ffff);
        self.disabled = !enabled_reg;
        !enabled_reg
    }

    /// Пнуть watchdog. Безопасно вызывать, даже если он выключен.
    #[inline]
    pub fn kick(&mut self) {
        if self.disabled {
            return;
        }
        self.w(WDT_RST, RST_KICK);
        self.kicks = self.kicks.wrapping_add(1);
    }

    pub fn base(&self) -> usize {
        self.base
    }

    pub fn disabled(&self) -> bool {
        self.disabled
    }

    /// Значения таймеров bark/bite (для лога). На некоторых SoC регистры
    /// могут быть не реализованы и читаться как 0.
    pub fn timeouts(&self) -> (u32, u32) {
        (self.r(WDT_BARK_TIME), self.r(WDT_BITE_TIME))
    }
}

static WATCHDOG: SpinLock<Option<QcomWatchdog>> = SpinLock::new(None);

/// Найти watchdog в FDT, замапить MMIO и попытаться выключить его.
/// Возвращает `Some(disabled)`; `None` — узла нет (например, QEMU virt).
pub fn init(fdt: Option<&Fdt>) -> Option<bool> {
    let fdt = fdt?;
    let mut found = None;
    for compat in COMPATIBLES {
        if let Some((base, size)) = fdt.find_compatible(compat) {
            found = Some((base as usize, size as usize));
            break;
        }
    }
    let (base, size) = found?;
    if base == 0 || size == 0 {
        return None;
    }
    // APPS watchdog живёт в MMIO; маппим как Device-nGnRnE до первого доступа.
    if mmu::map_device(base, size.max(0x1000)).is_err() {
        return None;
    }
    let mut wdt = QcomWatchdog::new(base);
    let disabled = wdt.disable();
    let (bark, bite) = wdt.timeouts();
    crate::kprintln!(
        "watchdog: APPS @ {:#x} {}, bark={} bite={}",
        base,
        if disabled { "disabled" } else { "kept alive by kicks" },
        bark,
        bite
    );
    // Если выключить нельзя — сразу кормим, чтобы дожить до планировщика.
    if !disabled {
        wdt.kick();
    }
    *WATCHDOG.lock() = Some(wdt);
    Some(disabled)
}

/// Периодическое кормление (вызывается из тика на boot-CPU).
/// Быстрый путь: лок берётся только при наличии watchdog.
#[inline]
pub fn kick() {
    if let Some(mut wdt) = WATCHDOG.try_lock() {
        if let Some(w) = wdt.as_mut() {
            w.kick();
        }
    }
}

pub fn present() -> bool {
    WATCHDOG.lock().is_some()
}

/// (адрес, выключен ли) — для самотеста/диагностики.
pub fn info() -> Option<(usize, bool)> {
    WATCHDOG.lock().as_ref().map(|w| (w.base(), w.disabled()))
}

/// Частота кормления: раз в секунду при SCHED_HZ=100 (значение не критично,
/// лишь бы не попасть в окно bark).
pub const KICK_PERIOD_TICKS: u64 = config::SCHED_HZ as u64;
