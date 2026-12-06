//! UART-приёмник консоли: хранит базу PL011, конвертирует \n в \r\n.
use crate::config;
use crate::drivers::uart::Pl011;
use core::sync::atomic::{AtomicUsize, Ordering};

static BASE: AtomicUsize = AtomicUsize::new(config::QEMU_UART_BASE);

pub fn init_early() {
    Pl011::new(BASE.load(Ordering::Relaxed)).init(0, 0);
}

pub fn base() -> usize {
    BASE.load(Ordering::Relaxed)
}

/// Переключиться на UART из DTB (если адрес отличается от текущего).
pub fn set_base(base: usize) {
    if base != BASE.load(Ordering::Relaxed) {
        BASE.store(base, Ordering::Relaxed);
        Pl011::new(base).init(0, 0);
    }
}

pub fn write_str(s: &str) {
    let p = Pl011::new(BASE.load(Ordering::Relaxed));
    for b in s.bytes() {
        if b == b'\n' {
            p.putc(b'\r');
        }
        p.putc(b);
    }
}

pub fn write_bytes(bytes: &[u8]) {
    let p = Pl011::new(BASE.load(Ordering::Relaxed));
    for &b in bytes {
        if b == b'\n' {
            p.putc(b'\r');
        }
        p.putc(b);
    }
}
