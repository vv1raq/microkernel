//! Qualcomm reset controllers (GCC/DISPCC/GPUCC).
//!
//! In Qualcomm, reset registers usually come in SET/CLEAR pairs at fixed
//! offsets; the device driver (UFS/USB/MDSS) supplies the specific offsets.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct ResetController {
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 8;
static CTRL: SpinLock<[Option<ResetController>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0;
    for (compat, name) in [
        ("qcom,blair-gcc", "gcc"),
        ("qcom,blair-dispcc", "dispcc"),
        ("qcom,blair-gpucc", "gpucc"),
    ] {
        if n >= MAX {
            break;
        }
        if let Some((base, size)) = fdt.find_compatible(compat) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(ResetController { mmio, node: name });
                n += 1;
            }
        }
    }
    if n != 0 {
        crate::kprintln!("reset: {} controllers", n);
    }
    *CTRL.lock() = found;
    n
}

fn ctrl(name: &str) -> Option<ResetController> {
    CTRL.lock().iter().flatten().copied().find(|c| c.node == name)
}

/// Assert/deassert via the `set_off`/`clear_off` register pair and a bit.
pub fn assert(name: &str, set_off: usize, clear_off: usize, bit: u32) {
    if let Some(c) = ctrl(name) {
        c.mmio.w32(clear_off, 1u32 << bit);
        c.mmio.w32(set_off, 1u32 << bit);
    }
}

pub fn deassert(name: &str, set_off: usize, clear_off: usize, bit: u32) {
    if let Some(c) = ctrl(name) {
        c.mmio.w32(set_off, 1u32 << bit);
        c.mmio.w32(clear_off, 1u32 << bit);
    }
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}
