//! GPU: Qualcomm KGSL/Adreno.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Kgsl {
    pub mmio: Mmio,
    pub node: &'static str,
    pub version: u32,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Kgsl>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if !node.has_compatible("qcom,kgsl-3d0") {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                // KGSL: the first registers contain the block version/ID.
                found[n] = Some(Kgsl { mmio, node: node.name, version: mmio.r32(0) });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("gpu: {} KGSL block(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn version() -> u32 {
    CTRL.lock().iter().flatten().next().map_or(0, |g| g.version)
}
