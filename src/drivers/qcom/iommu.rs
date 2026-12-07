//! Qualcomm IOMMU/SMMU: probe ARM SMMU and qcom,qsmmu-v500.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SmmuKind {
    ArmSmmu,
    QsmmuV500,
    QsmmuV2,
}

#[derive(Clone, Copy)]
pub struct Smmu {
    pub kind: SmmuKind,
    pub mmio: Mmio,
    pub idr0: u64,
    pub idr1: u64,
    pub node: &'static str,
}

const MAX: usize = 8;
static SMMUS: SpinLock<[Option<Smmu>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let kind = if node.has_compatible("qcom,qsmmu-v500") {
            SmmuKind::QsmmuV500
        } else if node.has_compatible("qcom,smmu-v2") {
            SmmuKind::QsmmuV2
        } else if node.has_compatible("arm,smmu-v3") || node.has_compatible("arm,mmu-500") {
            SmmuKind::ArmSmmu
        } else {
            return true;
        };
        if let Some((base, size)) = node.reg(0) {
            if base == 0 || size == 0 {
                return true;
            }
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                // ARM SMMU: IDR0 @ 0x20, IDR1 @ 0x24.
                let idr0 = mmio.r32(0x20) as u64;
                let idr1 = mmio.r32(0x24) as u64;
                found[n] = Some(Smmu { kind, mmio, idr0, idr1, node: node.name });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("iommu: {} SMMU blocks", n);
    }
    *SMMUS.lock() = found;
    n
}

pub fn count() -> usize {
    SMMUS.lock().iter().filter(|s| s.is_some()).count()
}

pub fn first() -> Option<Smmu> {
    SMMUS.lock().iter().flatten().copied().next()
}
