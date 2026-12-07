//! Audio: LPASS/ADSP регионы для будущего Q6/WCD драйвера.
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::remoteproc::{self, Remote};
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Lpass {
    pub mmio: Mmio,
    pub node: &'static str,
    pub adsp_base: usize,
    pub adsp_size: usize,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Lpass>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    let adsp = remoteproc::find(Remote::Adsp);
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let audio = node.has_compatible("qcom,lpass")
            || node.has_compatible("qcom,q6core-audio")
            || node.has_compatible("qcom,msm-audio-apr");
        if !audio {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(Lpass {
                    mmio,
                    node: node.name,
                    adsp_base: adsp.map_or(0, |r| r.base),
                    adsp_size: adsp.map_or(0, |r| r.size),
                });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("audio: {} LPASS/APR block(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}
