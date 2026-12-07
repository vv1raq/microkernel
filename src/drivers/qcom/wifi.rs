//! Wi-Fi/BT: Qualcomm ICNSS + WCN remoteproc.
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::remoteproc::{self, Remote};
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Icnss {
    pub mmio: Mmio,
    pub node: &'static str,
    pub fw_base: usize,
    pub fw_size: usize,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Icnss>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    let fw = remoteproc::find(Remote::Wcn);
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if !node.has_compatible("qcom,icnss") {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(Icnss {
                    mmio,
                    node: node.name,
                    fw_base: fw.map_or(0, |r| r.base),
                    fw_size: fw.map_or(0, |r| r.size),
                });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("wifi: {} ICNSS block(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn present() -> bool {
    count() != 0
}
