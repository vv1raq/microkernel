//! Idle/suspend: MPM (MSM Power Manager) and the PDC wakeup controller.
//!
//! Full suspend requires RPMh, PDC configuration and firmware. Here the
//! controllers needed for wakeup interrupts are registered.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct WakeCtrl {
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 4;
static CTRL: SpinLock<[Option<WakeCtrl>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let wake = node.has_compatible("qcom,mpm-gic-blair")
            || node.has_compatible("qcom,mpm")
            || node.has_compatible("qcom,pdc");
        if !wake {
            return true;
        }
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                found[n] = Some(WakeCtrl { mmio, node: node.name });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("idle: {} MPM/PDC blocks", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

/// Whether wakeup interrupts are enabled (diagnostics).
pub fn available() -> bool {
    count() != 0
}
