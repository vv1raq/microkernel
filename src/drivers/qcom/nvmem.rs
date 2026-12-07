//! NVMEM: qfprom/qfprom-efuse.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Nvmem {
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 4;
static NVMEM: SpinLock<[Option<Nvmem>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if node.has_compatible("qcom,qfprom") || node.has_compatible("qcom,sec-qfprom") {
            if let Some((base, size)) = node.reg(0) {
                if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                    found[n] = Some(Nvmem { mmio, node: node.name });
                    n += 1;
                }
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("nvmem: {} qfprom blocks", n);
    }
    *NVMEM.lock() = found;
    n
}

pub fn count() -> usize {
    NVMEM.lock().iter().filter(|n| n.is_some()).count()
}

/// Прочитать fuse-байты (для калибровки TSENS/GPU/CPR).
pub fn read(off: usize, out: &mut [u8]) -> bool {
    let Some(nv) = NVMEM.lock().iter().flatten().copied().next() else {
        return false;
    };
    for (i, b) in out.iter_mut().enumerate() {
        *b = (nv.mmio.r32(off + i * 4) & 0xff) as u8;
    }
    true
}

pub fn read32(off: usize) -> Option<u32> {
    NVMEM.lock().iter().flatten().copied().next().map(|nv| nv.mmio.r32(off))
}
