//! SPMI PMIC arbiter and child PMIC nodes.
//!
//! SPMI transaction registers require the PMIC channel table; here the
//! controller and its windows are found and the PMIC nodes are enumerated (PM6150/PM6150L etc.).
//! The regulator/charger/PON drivers use this registry.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Spmi {
    pub mmio: Mmio,
    pub node: &'static str,
}

#[derive(Clone, Copy)]
pub struct Pmic {
    pub name: &'static str,
    pub compatible: &'static str,
}

const MAX_CTRL: usize = 2;
const MAX_PMIC: usize = 8;
static CTRL: SpinLock<[Option<Spmi>; MAX_CTRL]> = SpinLock::new([None; MAX_CTRL]);
static PMICS: SpinLock<[Option<Pmic>; MAX_PMIC]> = SpinLock::new([None; MAX_PMIC]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut ctrl = [None; MAX_CTRL];
    let mut pmics = [None; MAX_PMIC];
    let mut nc = 0usize;
    let mut np = 0usize;
    fdt.walk(|node| {
        if node.has_compatible("qcom,spmi-pmic-arb") && nc < MAX_CTRL {
            if let Some((base, size)) = node.reg(0) {
                if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                    ctrl[nc] = Some(Spmi { mmio, node: node.name });
                    nc += 1;
                }
            }
        }
        // PMIC nodes are children of SPMI or nodes with qcom,spmi-pmic / pm6150.
        let is_pmic = node.has_compatible("qcom,spmi-pmic")
            || node.has_compatible("qcom,pm6150")
            || node.has_compatible("qcom,pm6150l")
            || node.has_compatible("qcom,pmi632");
        if is_pmic && np < MAX_PMIC {
            pmics[np] = Some(Pmic {
                name: node.name,
                compatible: node.prop_str("compatible").unwrap_or(""),
            });
            np += 1;
        }
        true
    });
    if nc != 0 || np != 0 {
        crate::kprintln!("spmi: {} arbiters, {} PMIC nodes", nc, np);
    }
    *CTRL.lock() = ctrl;
    *PMICS.lock() = pmics;
    nc + np
}

pub fn arbiter_count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn pmic_count() -> usize {
    PMICS.lock().iter().filter(|p| p.is_some()).count()
}

pub fn pmic(index: usize) -> Option<Pmic> {
    PMICS.lock().get(index).and_then(|p| *p)
}
