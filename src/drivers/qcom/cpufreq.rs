//! CPU frequency: Qualcomm EPSS (Energy Performance State Scaling).
//!
//! EPSS provides performance states via MMIO. Domain discovery and version
//! reading are implemented; OPP tables and frequency switching will come after
//! integration with the clock framework and thermal.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Epss {
    pub mmio: Mmio,
    pub node: &'static str,
    pub version: u32,
}

const MAX: usize = 4;
static CTRL: SpinLock<[Option<Epss>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if !node.has_compatible("qcom,cpufreq-hw-epss") {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(Epss { mmio, node: node.name, version: mmio.r32(0) });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("cpufreq: {} EPSS domains", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn version(index: usize) -> u32 {
    CTRL.lock().get(index).and_then(|c| *c).map_or(0, |c| c.version)
}

pub fn read_reg(index: usize, off: usize) -> u32 {
    CTRL.lock().get(index).and_then(|c| *c).map_or(0, |c| c.mmio.r32(off))
}
