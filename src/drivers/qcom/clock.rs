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

/// UFS GCC branch registers from gcc-holi.c.
pub const UFS_GCC_BRANCHES: &[(usize, &str)] = &[
    (0x8c000, "ufs_mem_clkref"),
    (0x45098, "sys_noc_ufs_phy_axi"),
    (0x45014, "ufs_phy_ahb"),
    (0x45010, "ufs_phy_axi"),
    (0x45044, "ufs_phy_ice_core"),
    (0x45078, "ufs_phy_phy_aux"),
    (0x45040, "ufs_phy_unipro_core"),
    (0x4501c, "ufs_phy_rx_symbol_0"),
    (0x45018, "ufs_phy_tx_symbol_0"),
];

/// Enable the UFS GCC branch clocks. RCG rates are normally left configured by
/// the bootloader; this only gates the branches and reports their state.
pub fn enable_ufs() -> bool {
    let Some(c) = find(ClockKind::Gcc) else {
        return false;
    };
    let mut ok = true;
    for &(reg, _name) in UFS_GCC_BRANCHES {
        c.mmio.set_bits(reg, 1);
        if c.mmio.r32(reg) & 1 == 0 {
            ok = false;
        }
    }
    // UFS PHY GDSC: SW_COLLAPSE=0, poll PWR_ON (BIT(31)).
    let gdsc = 0x145_8004usize;
    if let Some(io) = crate::drivers::mmio::Mmio::map(gdsc, 0x1000) {
        let v = io.r32(0);
        io.w32(0, v & !1);
        for _ in 0..10_000 {
            if io.r32(0) & (1 << 31) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
    ok
}

/// Deassert UFS PHY reset: GCC_UFS_PHY_BCR @ 0x45000, bit 0.
pub fn ufs_reset_deassert() {
    if let Some(c) = find(ClockKind::Gcc) {
        c.mmio.w32(0x45000, 0);
        unsafe { core::arch::asm!("dsb sy", options(nostack)) };
    }
}
