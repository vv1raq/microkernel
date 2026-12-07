//! Qualcomm APPS watchdog (SM6375: `qcom,msm-watchdog` @ `0x0f41_0000`).
//!
//! The bootloader (ABL) leaves the watchdog enabled. If it is not disabled and
//! not "fed", the device reboots a few seconds after the kernel starts — this
//! is exactly what is described in `docs/sm6375.md`.
//!
//! The driver is minimal: it first tries to disable the WDT (`WDT_EN = 0`), and
//! if the hardware does not allow it (secure watchdog), it starts periodically
//! kicking `WDT_RST`. Feeding is invoked from the timer tick on the boot CPU
//! (`watchdog::kick`).
use crate::config;
use crate::fdt::Fdt;
use crate::mm::mmu;
use crate::sync::SpinLock;
use core::ptr::{read_volatile, write_volatile};

// ---- APPS watchdog registers (compatible with linux qcom-wdt) ----
const WDT_RST: usize = 0x00;
const WDT_EN: usize = 0x08;
const WDT_BARK_TIME: usize = 0x1c;
const WDT_BITE_TIME: usize = 0x24;
const WDT_STATUS: usize = 0x28;
const WDT_RESET_STATUS: usize = 0x2c;
const WDT_IRQ_STATUS: usize = 0x30;
const WDT_IRQ_EN: usize = 0x34;
const WDT_IRQ_CLEAR: usize = 0x38;

/// Bit in `WDT_STATUS` indicating that the watchdog is enabled.
const STATUS_ENABLED: u32 = 1;
/// `WDT_RST` register — "kick" the watchdog.
const RST_KICK: u32 = 1;

/// Compatible strings found in Qualcomm DTBs (from older SoCs to
/// SM6375). More specific nodes come first.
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
    /// After a successful disable there is no need to feed it.
    disabled: bool,
    /// How many ticks ago it was last fed (diagnostics).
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

    /// Unmask the IRQ, disable the WDT and verify the result.
    /// Returns `true` if the watchdog was successfully disabled.
    pub fn disable(&mut self) -> bool {
        // Mask and clear interrupts: the bark-IRQ must not reach the GIC.
        self.w(WDT_IRQ_EN, 0);
        self.w(WDT_IRQ_CLEAR, 0xffff_ffff);
        self.w(WDT_EN, 0);
        // Barrier before reading the status.
        unsafe { core::arch::asm!("dsb sy", options(nostack)) };

        let status = self.r(WDT_STATUS);
        let enabled_reg = (status & STATUS_ENABLED) != 0 || self.r(WDT_EN) != 0;
        // Clear the "cause" from the previous boot so diagnostics are not confused.
        self.w(WDT_RESET_STATUS, 0xffff_ffff);
        self.disabled = !enabled_reg;
        !enabled_reg
    }

    /// Kick the watchdog. Safe to call even if it is disabled.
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

    /// Bark/bite timer values (for logging). On some SoCs the registers
    /// may not be implemented and read as 0.
    pub fn timeouts(&self) -> (u32, u32) {
        (self.r(WDT_BARK_TIME), self.r(WDT_BITE_TIME))
    }
}

static WATCHDOG: SpinLock<Option<QcomWatchdog>> = SpinLock::new(None);

/// Find the watchdog in the FDT, map its MMIO and try to disable it.
/// Returns `Some(disabled)`; `None` means there is no node (e.g. QEMU virt).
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
    // The APPS watchdog lives in MMIO; map it as Device-nGnRnE before the first access.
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
    // If it cannot be disabled, feed it right away so we survive until the scheduler starts.
    if !disabled {
        wdt.kick();
    }
    *WATCHDOG.lock() = Some(wdt);
    Some(disabled)
}

/// Periodic feeding (called from the tick on the boot CPU).
/// Fast path: the lock is taken only if a watchdog is present.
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

/// (address, whether disabled) — for self-tests/diagnostics.
pub fn info() -> Option<(usize, bool)> {
    WATCHDOG.lock().as_ref().map(|w| (w.base(), w.disabled()))
}

/// Feed rate: once per second with SCHED_HZ=100 (the exact value does not
/// matter, as long as we stay out of the bark window).
pub const KICK_PERIOD_TICKS: u64 = config::SCHED_HZ as u64;
