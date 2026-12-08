//! Console UART: PL011 (QEMU virt) or Qualcomm GENI (SM6375).
//!
//! The UART address and type are only known from the DTB, so before it is
//! parsed the console stays silent: writing "blindly" to the QEMU PL011 address
//! on a real device is unacceptable. `init_from_fdt` picks the enabled node by
//! compatible.
use crate::config;
use crate::drivers::uart::{Geni, Pl011};
use crate::fdt::Fdt;
use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicU32, AtomicU8, AtomicUsize, Ordering};

/// Serializes RX FIFO access between IRQ and fallback polling. Without this,
/// two consumers can "steal" bytes from each other and lose characters.
static RX_LOCK: SpinLock<()> = SpinLock::new(());

#[derive(Clone, Copy, PartialEq)]
#[repr(u8)]
enum Kind {
    None = 0,
    Pl011 = 1,
    Geni = 2,
}

static KIND: AtomicU8 = AtomicU8::new(Kind::None as u8);
static BASE: AtomicUsize = AtomicUsize::new(0);
static SIZE: AtomicUsize = AtomicUsize::new(0);
static RX_IRQ: AtomicU32 = AtomicU32::new(0);

fn kind() -> Kind {
    match KIND.load(Ordering::Acquire) {
        1 => Kind::Pl011,
        2 => Kind::Geni,
        _ => Kind::None,
    }
}

fn install(k: Kind, base: usize, size: usize) {
    BASE.store(base, Ordering::Relaxed);
    SIZE.store(size, Ordering::Relaxed);
    KIND.store(k as u8, Ordering::Release);
    match k {
        Kind::Pl011 => Pl011::new(base).init(0, 0),
        Kind::Geni => {
            let geni = Geni::new(base);
            geni.init();
            if !config::BOOT_GENI_TX {
                Geni::disable_tx();
            }
        }
        Kind::None => {}
    }
}

/// First enabled (status not "disabled") node with the given compatible.
fn find(fdt: &Fdt, compat: &str) -> Option<(u64, u64)> {
    let mut r = None;
    fdt.walk(|n| {
        if n.has_compatible(compat) {
            let enabled = match n.prop_str("status") {
                Some(s) => s == "okay" || s == "ok",
                None => true,
            };
            if enabled {
                r = n.reg(0);
                return false;
            }
        }
        true
    });
    r
}

/// Select the console from the DTB. Without a DTB, QEMU virt compatibility is kept.
pub fn init_from_fdt(fdt: Option<&Fdt>) {
    let Some(fdt) = fdt else {
        install(Kind::Pl011, config::QEMU_UART_BASE, 0x1000);
        return;
    };
    if let Some((base, size)) = find(fdt, "arm,pl011") {
        install(Kind::Pl011, base as usize, size as usize);
        return;
    }
    // msm-geni-console is the console node on veux (0x4c8c000); serial-hs may
    // be enabled for another port, so it comes last.
    for compat in [
        "qcom,msm-geni-console",
        "qcom,geni-debug-uart",
        "qcom,geni-uart",
        "qcom,msm-geni-serial-hs",
    ] {
        if let Some((base, size)) = find(fdt, compat) {
            install(Kind::Geni, base as usize, size as usize);
            return;
        }
    }
    // The DTB exists, but UART is not enabled in it: stay silent (the node must be enabled in the DTB).
    install(Kind::None, 0, 0);
}

pub fn present() -> bool {
    kind() != Kind::None
}

pub fn base() -> usize {
    BASE.load(Ordering::Relaxed)
}

pub fn size() -> usize {
    SIZE.load(Ordering::Relaxed)
}

pub fn name() -> &'static str {
    match kind() {
        Kind::Pl011 => "PL011",
        Kind::Geni => "GENI",
        Kind::None => "none",
    }
}

fn geni_write(g: &Geni, bytes: &[u8]) {
    // \n → \r\n with a stack buffer (no allocations in the kernel).
    let mut buf = [0u8; 64];
    let mut n = 0usize;
    for &b in bytes {
        if b == b'\n' {
            if n == buf.len() {
                g.write_bytes(&buf[..n]);
                n = 0;
            }
            buf[n] = b'\r';
            n += 1;
        }
        if n == buf.len() {
            g.write_bytes(&buf[..n]);
            n = 0;
        }
        buf[n] = b;
        n += 1;
    }
    if n > 0 {
        g.write_bytes(&buf[..n]);
    }
}

pub fn write_str(s: &str) {
    write_bytes(s.as_bytes());
}

pub fn write_bytes(bytes: &[u8]) {
    match kind() {
        Kind::None => {}
        Kind::Pl011 => {
            let p = Pl011::new(base());
            for &b in bytes {
                if b == b'\n' {
                    p.putc(b'\r');
                }
                p.putc(b);
            }
        }
        Kind::Geni => geni_write(&Geni::new(base()), bytes),
    }
}

/// Enable interrupt-driven reception. Returns the INTID that must be enabled
/// in the GIC, or `None` if the UART or its IRQ is missing from the DTB.
pub fn init_rx(fdt: Option<&Fdt>) -> Option<u32> {
    let fdt = fdt?;
    let (k, compat) = match kind() {
        Kind::Pl011 => (Kind::Pl011, "arm,pl011"),
        Kind::Geni => {
            let mut found = "";
            for c in [
                "qcom,msm-geni-console",
                "qcom,geni-debug-uart",
                "qcom,geni-uart",
                "qcom,msm-geni-serial-hs",
            ] {
                if find(fdt, c).is_some() {
                    found = c;
                    break;
                }
            }
            (Kind::Geni, found)
        }
        Kind::None => return None,
    };
    if compat.is_empty() {
        return None;
    }
    let irq = fdt.interrupt_for_compatible(compat)?;
    match k {
        Kind::Pl011 => Pl011::new(base()).enable_rx_irq(),
        Kind::Geni => Geni::new(base()).enable_rx_irq(),
        Kind::None => return None,
    }
    RX_IRQ.store(irq, Ordering::Release);
    Some(irq)
}

/// INTID on which reception is enabled (0 — reception not configured).
pub fn rx_irq() -> Option<u32> {
    match RX_IRQ.load(Ordering::Acquire) {
        0 => None,
        v => Some(v),
    }
}

/// Emergency/fallback RX polling (for example, if the GIC did not deliver the IRQ).
/// Returns the number of bytes received.
fn drain_rx() -> usize {
    let d = irq_save();
    let _g = RX_LOCK.lock();
    let n = match kind() {
        Kind::None => 0,
        Kind::Pl011 => Pl011::new(base()).handle_irq(),
        Kind::Geni => Geni::new(base()).handle_irq(),
    };
    irq_restore(d);
    n
}

pub fn poll_rx() -> usize {
    drain_rx()
}

/// UART IRQ handler (registered in `arch::irq`).
pub fn irq_handler() {
    drain_rx();
}
