//! Платформенная инфраструктура Qualcomm: clock/reset/regulator/pinctrl/mailbox.
//!
//! Это не полный Linux-подобный framework, а минимальные реестры, достаточные
//! для bring-up: драйверы находят контроллеры по FDT, мапят MMIO и получают
//! базовые операции (gate/reset/enable). Дальше эти операции используют UFS,
//! GENI, USB, MDSS и т.д.

pub mod audio;
pub mod camera;
pub mod clock;
pub mod cpufreq;
pub mod crypto;
pub mod display;
pub mod dma;
pub mod geni_bus;
pub mod geni_i2c;
pub mod gpu;
pub mod idle;
pub mod iommu;
pub mod mmc;
pub mod modem;
pub mod mailbox;
pub mod nvmem;
pub mod phy;
pub mod pinctrl;
pub mod regulator;
pub mod remoteproc;
pub mod reset;
pub mod sensors;
pub mod spmi;
pub mod thermal;
pub mod touch;
pub mod usb;
pub mod wifi;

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
    n += dma::probe(fdt);
    n += phy::probe(fdt);
    n += nvmem::probe(fdt);
    n += iommu::probe(fdt);
    n += remoteproc::probe(fdt);
    n += spmi::probe(fdt);
    n += geni_bus::probe(fdt);
    n += touch::probe(fdt);
    n += display::probe(fdt);
    n += usb::probe(fdt);
    n += thermal::probe(fdt);
    n += cpufreq::probe(fdt);
    n += idle::probe(fdt);
    n += wifi::probe(fdt);
    n += audio::probe(fdt);
    n += camera::probe(fdt);
    n += gpu::probe(fdt);
    n += modem::probe(fdt);
    n += mmc::probe(fdt);
    n += crypto::probe(fdt);
    n += sensors::probe(fdt);
    n
}
