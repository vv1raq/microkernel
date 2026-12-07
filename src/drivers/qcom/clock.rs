//! Clock controllers (GCC/DISPCC/GPUCC) and generic branch gating.
use crate::config;
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClockKind {
    Gcc,
    Dispcc,
    Gpucc,
}

#[derive(Clone, Copy)]
pub struct ClockController {
    pub kind: ClockKind,
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX_CTRL: usize = 8;

static CONTROLLERS: SpinLock<[Option<ClockController>; MAX_CTRL]> = SpinLock::new([None; MAX_CTRL]);

/// Find clock controllers by compatible. Returns the number found.
pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX_CTRL];
    let mut n = 0usize;
    let mut visit = |compat: &str, kind: ClockKind, name: &'static str| {
        if n < MAX_CTRL {
            if let Some((base, size)) = fdt.find_compatible(compat) {
                if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                    found[n] = Some(ClockController { kind, mmio, node: name });
                    n += 1;
                }
            }
        }
    };
    // The FDT helper returns the first node; for GCC/DISPCC/GPUCC that is enough.
    visit("qcom,blair-gcc", ClockKind::Gcc, "gcc");
    visit("qcom,blair-dispcc", ClockKind::Dispcc, "dispcc");
    visit("qcom,blair-gpucc", ClockKind::Gpucc, "gpucc");
    if n != 0 {
        crate::kprintln!("clk: {} Qualcomm controllers", n);
    }
    *CONTROLLERS.lock() = found;
    n
}

pub fn count() -> usize {
    CONTROLLERS.lock().iter().filter(|c| c.is_some()).count()
}

pub fn find(kind: ClockKind) -> Option<ClockController> {
    CONTROLLERS
        .lock()
        .iter()
        .flatten()
        .copied()
        .find(|c| c.kind == kind)
}

/// Generic branch clock gate: write CLK_ENABLE to CBCR and wait.
/// `reg` is the offset of the branch register in the controller (the platform driver
/// knows it for a specific clock ID).
pub fn enable_branch(kind: ClockKind, reg: usize, halt_bit: u32) -> bool {
    let Some(c) = find(kind) else {
        return false;
    };
    let halt = 1u32 << halt_bit;
    c.mmio.set_bits(reg, 1); // CLK_ENABLE
    for _ in 0..100_000 {
        if c.mmio.r32(reg) & halt == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

pub fn disable_branch(kind: ClockKind, reg: usize, halt_bit: u32) {
    if let Some(c) = find(kind) {
        c.mmio.clear_bits(reg, 1);
        let halt = 1u32 << halt_bit;
        for _ in 0..100_000 {
            if c.mmio.r32(reg) & halt != 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Diagnostics: whether the branch is enabled (via CLK_ENABLE).
pub fn branch_enabled(kind: ClockKind, reg: usize) -> bool {
    find(kind).map_or(false, |c| c.mmio.r32(reg) & 1 != 0)
}

pub const MAX_CONTROLLERS: usize = MAX_CTRL;
pub const _: usize = config::MAX_DRIVERS; // driver bounds are used by the registry
