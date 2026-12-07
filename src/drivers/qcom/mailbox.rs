//! Mailbox IPCC (Inter-Processor Communication Controller).
//!
//! IPCC is used to communicate with ADSP/CDSP/MPSS/WCN. The full protocol
//! (mbox channels, signal bits) is built on top of the registers; here the
//! controller is found and mapped, and raw send/recv over a channel is implemented.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Ipcc {
    pub mmio: Mmio,
    pub node: &'static str,
}

const MAX: usize = 2;
static CTRL: SpinLock<[Option<Ipcc>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut n = 0;
    let mut found = [None; MAX];
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if node.has_compatible("qcom,ipcc") {
            if let Some((base, size)) = node.reg(0) {
                if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                    found[n] = Some(Ipcc { mmio, node: node.name });
                    n += 1;
                }
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("ipcc: {} controller(s)", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

/// Raw write to an IPCC register (the offset is defined by the channel protocol).
pub fn write_reg(off: usize, v: u32) {
    if let Some(c) = CTRL.lock().iter().flatten().copied().next() {
        c.mmio.w32(off, v);
    }
}

pub fn read_reg(off: usize) -> u32 {
    CTRL
        .lock()
        .iter()
        .flatten()
        .copied()
        .next()
        .map_or(0, |c| c.mmio.r32(off))
}
