//! GENI I2C/SPI controllers (QUP).
//!
//! On SM6375 I2C/SPI live in two QUP wrappers (`qupv3_0/1`). The driver
//! registers the enabled `qcom,i2c-geni`/`qcom,spi-geni` nodes, their MMIO and
//! IRQs. GENI I2C transfer adds the transport code on top (SE + GPI DMA);
//! this is the base for touchscreen, sensors and PMIC peripherals.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BusKind {
    I2c,
    Spi,
}

#[derive(Clone, Copy)]
pub struct GeniBus {
    pub kind: BusKind,
    pub mmio: Mmio,
    pub irq: u32,
    pub node: &'static str,
}

const MAX: usize = 16;
static BUSES: SpinLock<[Option<GeniBus>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let enabled = match node.prop_str("status") {
            Some(s) => s == "okay" || s == "ok",
            None => true,
        };
        if !enabled {
            return true;
        }
        let kind = if node.has_compatible("qcom,i2c-geni") {
            BusKind::I2c
        } else if node.has_compatible("qcom,spi-geni") {
            BusKind::Spi
        } else {
            return true;
        };
        let Some((base, size)) = node.reg(0) else {
            return true;
        };
        if let Some(mmio) = Mmio::map(base as usize, size as usize) {
            let irq = node
                .prop("interrupts")
                .and_then(Fdt::interrupts_first)
                .unwrap_or(0);
            found[n] = Some(GeniBus { kind, mmio, irq, node: node.name });
            n += 1;
        }
        true
    });
    if n != 0 {
        crate::kprintln!("geni: {} I2C/SPI buses", n);
    }
    *BUSES.lock() = found;
    n
}

pub fn count() -> usize {
    BUSES.lock().iter().filter(|b| b.is_some()).count()
}

pub fn count_kind(kind: BusKind) -> usize {
    BUSES.lock().iter().flatten().filter(|b| b.kind == kind).count()
}

pub fn find(kind: BusKind, index: usize) -> Option<GeniBus> {
    BUSES
        .lock()
        .iter()
        .flatten()
        .copied()
        .filter(|b| b.kind == kind)
        .nth(index)
}
