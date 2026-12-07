//! GPI DMA (Generic Packet Interface) for GENI QUP.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct GpiDma {
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 4;
static DMA: SpinLock<[Option<GpiDma>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut n = 0;
    let mut found = [None; MAX];
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if node.has_compatible("qcom,gpi-dma") {
            if let Some((base, size)) = node.reg(0) {
                if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                    found[n] = Some(GpiDma { mmio, node: node.name });
                    n += 1;
                }
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("dma: {} GPI controllers", n);
    }
    *DMA.lock() = found;
    n
}

pub fn count() -> usize {
    DMA.lock().iter().filter(|d| d.is_some()).count()
}
