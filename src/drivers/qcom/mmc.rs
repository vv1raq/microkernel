//! Qualcomm SDHCI (SD/eMMC).
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Sdhci {
    pub mmio: Mmio,
    pub version: u16,
    pub caps: u32,
    pub node: &'static str,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Sdhci>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if !node.has_compatible("qcom,sdhci-msm-v5") {
            return true;
        }
        // The node has several reg entries; the first one is the SDHCI core.
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                let caps = mmio.r32(0x40);
                let version = (mmio.r32(0xfc) & 0xff) as u16;
                found[n] = Some(Sdhci { mmio, version, caps, node: node.name });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("mmc: {} SDHCI controller(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn version() -> u16 {
    CTRL.lock().iter().flatten().next().map_or(0, |c| c.version)
}

pub fn capabilities() -> u32 {
    CTRL.lock().iter().flatten().next().map_or(0, |c| c.caps)
}
