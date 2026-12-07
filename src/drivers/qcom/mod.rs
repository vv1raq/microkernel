//! Платформенная инфраструктура Qualcomm: clock/reset/regulator/pinctrl/mailbox.
//!
//! Это не полный Linux-подобный framework, а минимальные реестры, достаточные
//! для bring-up: драйверы находят контроллеры по FDT, мапят MMIO и получают
//! базовые операции (gate/reset/enable). Дальше эти операции используют UFS,
//! GENI, USB, MDSS и т.д.

pub mod clock;
pub mod mailbox;
pub mod pinctrl;
pub mod regulator;
pub mod reset;

use crate::fdt::Fdt;

/// Пройти все платформенные блоки. Возвращает число найденных контроллеров.
pub fn init(fdt: Option<&Fdt>) -> usize {
    let Some(fdt) = fdt else {
        return 0;
    };
    let mut n = 0;
    n += clock::probe(fdt);
    n += reset::probe(fdt);
    n += regulator::probe(fdt);
    n += pinctrl::probe(fdt);
    n += mailbox::probe(fdt);
    n
}
