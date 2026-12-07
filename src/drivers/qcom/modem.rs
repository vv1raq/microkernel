//! Modem: MSS + IPA.
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::remoteproc::{self, Remote};
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Modem {
    pub mmio: Mmio,
    pub node: &'static str,
    pub fw_base: usize,
    pub fw_size: usize,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Modem>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    let mss = remoteproc::find(Remote::Mpss);
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let is_modem = node.has_compatible("qcom,ipa")
            || node.has_compatible("qcom,mss")
            || node.has_compatible("qcom,pil-tz-generic");
        if !is_modem {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(Modem {
                    mmio,
                    node: node.name,
                    fw_base: mss.map_or(0, |r| r.base),
                    fw_size: mss.map_or(0, |r| r.size),
                });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("modem: {} MSS/IPA block(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}
