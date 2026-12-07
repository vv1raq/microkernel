//! Pinctrl/GPIO: registration of TLMM controllers and raw access.
//!
//! Full pin-muxing depends on the function table of a specific SoC. Here
//! `gpio-controller` nodes are registered with their base/size and GPIO count, and
//! drivers can configure specific registers through `mmio()`.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Pinctrl {
    pub mmio: Mmio,
    pub npins: u32,
    pub node: &'static str,
}

const MAX: usize = 8;
static CTRL: SpinLock<[Option<Pinctrl>; MAX]> = SpinLock::new([None; MAX]);

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if node.prop("gpio-controller").is_none() {
            return true;
        }
        let Some((base, size)) = node.reg(0) else {
            return true;
        };
        if base == 0 || size == 0 {
            return true;
        }
        if let Some(mmio) = Mmio::map(base as usize, size as usize) {
            let npins = node.prop_u32("gpio-ranges")
                .or_else(|| node.prop_u32("ngpios"))
                .unwrap_or(0);
            found[n] = Some(Pinctrl { mmio, npins, node: node.name });
            n += 1;
        }
        true
    });
    if n != 0 {
        crate::kprintln!("pinctrl: {} controllers", n);
    }
    *CTRL.lock() = found;
    n
}

pub fn count() -> usize {
    CTRL.lock().iter().filter(|c| c.is_some()).count()
}

pub fn first() -> Option<Pinctrl> {
    CTRL.lock().iter().flatten().copied().next()
}

pub fn raw_write(off: usize, v: u32) {
    if let Some(c) = first() {
        c.mmio.w32(off, v);
    }
}

pub fn raw_read(off: usize) -> u32 {
    first().map_or(0, |c| c.mmio.r32(off))
}

/// Qualcomm TLMM: one GPIO occupies 0x1000, `GPIO_IN_OUT` = +0x4
/// (bit0 is the value, bit1 is output enable).
pub fn gpio_out(pin: u32, value: bool) {
    if let Some(c) = first() {
        let off = pin as usize * 0x1000 + 0x4;
        let mut v = c.mmio.r32(off);
        v |= 1 << 1;
        if value {
            v |= 1;
        } else {
            v &= !1;
        }
        c.mmio.w32(off, v);
        unsafe { core::arch::asm!("dsb sy", options(nostack)) };
    }
}

pub fn gpio_in(pin: u32) -> Option<bool> {
    first().map(|c| c.mmio.r32(pin as usize * 0x1000 + 0x4) & 1 != 0)
}

pub fn gpio_set_direction(pin: u32, output: bool) {
    if let Some(c) = first() {
        let off = pin as usize * 0x1000 + 0x4;
        let mut v = c.mmio.r32(off);
        if output {
            v |= 1 << 1;
        } else {
            v &= !(1 << 1);
        }
        c.mmio.w32(off, v);
    }
}
