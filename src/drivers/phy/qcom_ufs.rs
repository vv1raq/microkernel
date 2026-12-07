//! Qualcomm UFS PHY QMP v4 (Yupik) для SM6375/veux.
//!
//! Калибровочные таблицы сгенерированы из
//! `drivers/phy/qualcomm/phy-qcom-ufs-qmp-v4-yupik.h` (GPL-2.0) из stock
//! kernel source. Последовательность повторяет `ufs_qcom_phy_qmp_v4_phy_calibrate`:
//! SW reset → таблица → SERDES start → poll PCS_READY.
use super::qcom_ufs_qmp_v4_yupik as regs;
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct UfsPhy {
    pub mmio: Mmio,
    pub base: usize,
    pub ready: bool,
}

static PHY: SpinLock<Option<UfsPhy>> = SpinLock::new(None);

const COMPATIBLES: &[&str] = &[
    "qcom,ufs-phy-qmp-v4-yupik",
    "qcom,ufs-phy-qmp-v4",
    "qcom,ufs-phy",
];

pub fn probe(fdt: &Fdt) -> bool {
    for c in COMPATIBLES {
        if let Some((base, size)) = fdt.find_compatible(c) {
            if base == 0 || size == 0 {
                continue;
            }
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                *PHY.lock() = Some(UfsPhy { mmio, base: base as usize, ready: false });
                crate::kprintln!("ufs-phy: qmp-v4-yupik @ {:#x}", base);
                return true;
            }
        }
    }
    false
}

fn write_table(mmio: &Mmio, table: &[(usize, u32)]) {
    for &(off, val) in table {
        mmio.w32(off, val);
    }
    // wmb()
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

fn start_serdes(mmio: &Mmio) {
    let mut v = mmio.r32(regs::UFS_PHY_PHY_START);
    v &= !1;
    v |= 1;
    mmio.w32(regs::UFS_PHY_PHY_START, v);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

fn pcs_ready(mmio: &Mmio) -> bool {
    for _ in 0..2_000_000 {
        if mmio.r32(regs::UFS_PHY_PCS_READY_STATUS) & 1 != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Инициализировать PHY: rate A (non-G4) + опционально rate B.
/// `g4` соответствует `limit-phy-submode`; на veux он равен 0.
pub fn calibrate(g4: bool, rate_b: bool) -> bool {
    let Some(mut p) = *PHY.lock() else {
        return false;
    };
    let mmio = p.mmio;
    mmio.w32(regs::UFS_PHY_SW_RESET, 1);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };

    if g4 {
        write_table(&mmio, regs::PHY_CAL_TABLE_RATE_A);
        // 1 lane — вторая таблица не нужна.
    } else {
        write_table(&mmio, regs::PHY_CAL_TABLE_RATE_A_NO_G4);
    }
    if rate_b {
        write_table(&mmio, regs::PHY_CAL_TABLE_RATE_B);
    }
    mmio.w32(regs::UFS_PHY_SW_RESET, 0);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };

    start_serdes(&mmio);
    let ok = pcs_ready(&mmio);
    // Включить RX LineCfg.
    let v = mmio.r32(regs::UFS_PHY_LINECFG_DISABLE) & !(1 << 1);
    mmio.w32(regs::UFS_PHY_LINECFG_DISABLE, v);

    p.ready = ok;
    *PHY.lock() = Some(p);
    ok
}

pub fn power_down() {
    if let Some(p) = *PHY.lock() {
        p.mmio.w32(regs::UFS_PHY_POWER_DOWN_CONTROL, 0);
    }
}

pub fn ready() -> bool {
    PHY.lock().map_or(false, |p| p.ready)
}

pub fn present() -> bool {
    PHY.lock().is_some()
}

pub fn base() -> usize {
    PHY.lock().map_or(0, |p| p.base)
}
