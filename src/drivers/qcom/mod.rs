//! Qualcomm platform infrastructure: clock/reset/regulator/pinctrl/mailbox.
//!
//! This is not a full Linux-like framework, but minimal registries sufficient
//! for bring-up: drivers find controllers via FDT, map MMIO and get
//! basic operations (gate/reset/enable). UFS, GENI, USB, MDSS, etc. then use
//! these operations.

pub mod audio;
pub mod camera;
pub mod clock;
pub mod cpufreq;
pub mod crypto;
pub mod display;
pub mod dsi;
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

/// Walk all platform blocks. Returns the number of controllers found.
pub fn init(fdt: Option<&Fdt>) -> usize {
    let Some(fdt) = fdt else {
        return 0;
    };
    macro_rules! probe {
        ($name:expr, $call:expr) => {{
            if crate::config::BOOT_VERBOSE_PROBES {
                crate::kprintln!("qcom: {}", $name);
            }
            $call
        }};
    }

    let mut n = 0;
    n += probe!("clock", clock::probe(fdt));
    n += probe!("reset", reset::probe(fdt));
    n += probe!("regulator", regulator::probe(fdt));
    n += probe!("pinctrl", pinctrl::probe(fdt));
    n += probe!("mailbox", mailbox::probe(fdt));
    n += probe!("dma", dma::probe(fdt));
    n += probe!("phy", phy::probe(fdt));
    n += probe!("nvmem", nvmem::probe(fdt));
    n += probe!("iommu", iommu::probe(fdt));
    n += probe!("remoteproc", remoteproc::probe(fdt));
    n += probe!("spmi", spmi::probe(fdt));
    n += probe!("geni_bus", geni_bus::probe(fdt));
    n += probe!("touch", touch::probe(fdt));
    n += probe!("display", display::probe(fdt));
    n += probe!("usb", usb::probe(fdt));
    n += probe!("thermal", thermal::probe(fdt));
    n += probe!("cpufreq", cpufreq::probe(fdt));
    n += probe!("idle", idle::probe(fdt));
    n += probe!("wifi", wifi::probe(fdt));
    n += probe!("audio", audio::probe(fdt));
    n += probe!("camera", camera::probe(fdt));
    n += probe!("gpu", gpu::probe(fdt));
    n += probe!("modem", modem::probe(fdt));
    n += probe!("mmc", mmc::probe(fdt));
    n += probe!("crypto", crypto::probe(fdt));
    n += probe!("sensors", sensors::probe(fdt));
    n
}
