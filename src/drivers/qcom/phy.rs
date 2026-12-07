//! PHY: UFS, QMP/SS USB, HS USB, DSI.
//!
//! PHY-инициализация зависит от SoC; здесь выполняется поиск, маппинг и
//! регистрация. Для UFS/USB добавлены базовые power_on/off hooks, которые
//! используют reset/clock инфраструктуру, когда конкретные смещения известны.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PhyKind {
    Ufs,
    UsbQmp,
    UsbHs,
    Dsi,
}

#[derive(Clone, Copy)]
pub struct Phy {
    pub kind: PhyKind,
    pub mmio: Mmio,
    pub node: &'static str,
    pub powered: bool,
}

const MAX: usize = 16;
static PHYS: SpinLock<[Option<Phy>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let kind = if node.has_compatible("qcom,ufs-phy") {
            PhyKind::Ufs
        } else if node.has_compatible("qcom,usb-ssphy-qmp-dp-combo")
            || node.has_compatible("qcom,qmp-phy")
        {
            PhyKind::UsbQmp
        } else if node.has_compatible("qcom,usb-hsphy-snps-femto") {
            PhyKind::UsbHs
        } else if node.has_compatible("qcom,dsi-phy-v4.1") {
            PhyKind::Dsi
        } else {
            return true;
        };
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(Phy { kind, mmio, node: node.name, powered: false });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("phy: {} PHY blocks", n);
    }
    *PHYS.lock() = found;
    n
}

pub fn count() -> usize {
    PHYS.lock().iter().filter(|p| p.is_some()).count()
}

pub fn by_kind(kind: PhyKind) -> Option<Phy> {
    PHYS.lock().iter().flatten().copied().find(|p| p.kind == kind)
}

/// Пометить PHY включённым. Конкретные последовательности (PLL lock,
/// калибровка) добавляются платформенным кодом UFS/USB/DSI.
pub fn power_on(kind: PhyKind) -> bool {
    let mut g = PHYS.lock();
    if let Some(p) = g.iter_mut().flatten().find(|p| p.kind == kind) {
        p.powered = true;
        return true;
    }
    false
}

pub fn power_off(kind: PhyKind) {
    let mut g = PHYS.lock();
    if let Some(p) = g.iter_mut().flatten().find(|p| p.kind == kind) {
        p.powered = false;
    }
}

pub fn is_on(kind: PhyKind) -> bool {
    PHYS
        .lock()
        .iter()
        .flatten()
        .any(|p| p.kind == kind && p.powered)
}
