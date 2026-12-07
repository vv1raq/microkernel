//! Crypto: qcrypto/qcedev и аппаратный RNG.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CryptoKind {
    Rng,
    Qcrypto,
    Qcedev,
}

#[derive(Clone, Copy)]
pub struct Crypto {
    pub kind: CryptoKind,
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 6;
static CTRL: SpinLock<[Option<Crypto>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let kind = if node.has_compatible("qcom,msm-rng") {
            CryptoKind::Rng
        } else if node.has_compatible("qcom,qcrypto") {
            CryptoKind::Qcrypto
        } else if node.has_compatible("qcom,qcedev") {
            CryptoKind::Qcedev
        } else {
            return true;
        };
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(Crypto { kind, mmio, node: node.name });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("crypto: {} blocks", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn rng_present() -> bool {
    CTRL.lock().iter().flatten().any(|c| c.kind == CryptoKind::Rng)
}

/// Сырое чтение регистра RNG (конкретная последовательность инициализации
/// LFSR зависит от версии блока).
pub fn rng_reg(off: usize) -> u32 {
    CTRL
        .lock()
        .iter()
        .flatten()
        .find(|c| c.kind == CryptoKind::Rng)
        .map_or(0, |c| c.mmio.r32(off))
}

pub fn qcrypto_present() -> bool {
    CTRL.lock().iter().flatten().any(|c| c.kind == CryptoKind::Qcrypto)
}
