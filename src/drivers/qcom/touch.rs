//! Touchscreen: discovery of the I2C node and its resources.
//!
//! A complete driver requires I2C transactions and knowledge of the vendor
//! protocol (Focaltech/Novatek/Goodix). Here the node, the I2C address and the IRQ
//! are registered so that, once GENI I2C is available, a specific
//! panel can be brought up without modifying the rest of the kernel.
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Touch {
    pub name: &'static str,
    pub compatible: &'static str,
    pub i2c_addr: u32,
    pub irq: u32,
}

const MAX: usize = 4;
static TOUCH: SpinLock<[Option<Touch>; MAX]> = SpinLock::new([None; MAX]);

fn is_touch(compat: &str) -> bool {
    compat.contains("focaltech")
        || compat.contains("novatek")
        || compat.contains("goodix")
        || compat.contains("synaptics")
        || compat.contains("touchscreen")
}

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let Some(compat) = node.prop_str("compatible") else {
            return true;
        };
        if !is_touch(compat) {
            return true;
        }
        let addr = node.reg(0).map_or(0, |(a, _)| a as u32);
        let irq = node.prop("interrupts").and_then(Fdt::interrupts_first).unwrap_or(0);
        found[n] = Some(Touch { name: node.name, compatible: compat, i2c_addr: addr, irq });
        n += 1;
        true
    });
    if n != 0 {
        crate::kprintln!("touch: {} panel(s)", n);
    }
    *TOUCH.lock() = found;
    n
}

pub fn count() -> usize {
    TOUCH.lock().iter().filter(|t| t.is_some()).count()
}

pub fn first() -> Option<Touch> {
    TOUCH.lock().iter().flatten().copied().next()
}
