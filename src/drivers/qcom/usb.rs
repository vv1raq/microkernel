//! USB: DWC3 controller + QMP/HS PHY.
//!
//! Реализовано обнаружение, маппинг и чтение идентификаторов DWC3, включение
//! PHY. Gadget/host роль, xHCI/UDC и class-драйверы — следующий этап.
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::phy;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Dwc3 {
    pub mmio: Mmio,
    pub snpsid: u32,
    pub guid: u32,
    pub node: &'static str,
    pub phy_ready: bool,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Dwc3>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if !node.has_compatible("snps,dwc3") {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                // DWC3 global registers: GSNPSID @ 0xc100, GUID @ 0xc104.
                let snpsid = mmio.r32(0xc100);
                let guid = mmio.r32(0xc104);
                let phy_ready = phy::power_on(phy::PhyKind::UsbQmp)
                    && phy::power_on(phy::PhyKind::UsbHs);
                found[n] = Some(Dwc3 { mmio, snpsid, guid, node: node.name, phy_ready });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("usb: {} DWC3 controller(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn first() -> Option<Dwc3> {
    CTRL.lock().iter().flatten().copied().next()
}

/// Есть ли контроллер и включены ли оба PHY.
pub fn ready() -> bool {
    first().map_or(false, |d| d.phy_ready)
}
