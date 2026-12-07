//! Camera: CCI, CSIPHY, CSID/TFE, cam-cpas.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CamKind {
    Cci,
    Csiphy,
    Cpas,
    Csid,
    Tfe,
}

#[derive(Clone, Copy)]
pub struct CamBlock {
    pub kind: CamKind,
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 12;
static BLOCKS: SpinLock<[Option<CamBlock>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let kind = if node.has_compatible("qcom,cci") {
            CamKind::Cci
        } else if node.has_compatible("qcom,csiphy-v1.2.1") {
            CamKind::Csiphy
        } else if node.has_compatible("qcom,cam-cpas") {
            CamKind::Cpas
        } else if node.has_compatible("qcom,csid530") {
            CamKind::Csid
        } else if node.has_compatible("qcom,tfe530") {
            CamKind::Tfe
        } else {
            return true;
        };
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(CamBlock { kind, mmio, node: node.name });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("camera: {} blocks", n);
    }
    *BLOCKS.lock() = found;
    n
}

pub fn count() -> usize {
    BLOCKS.lock().iter().filter(|b| b.is_some()).count()
}
