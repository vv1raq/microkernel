//! Консоль: печать под локом и emergency-печать в обход лока.
use super::uart;
use crate::sync::SpinLock;
use core::fmt::{self, Write};

static LOCK: SpinLock<()> = SpinLock::new(());

struct Sink;
impl Write for Sink {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        uart::write_str(s);
        Ok(())
    }
}

pub fn init_early() {
    uart::init_early();
}

pub fn _print(args: fmt::Arguments) {
    let _g = LOCK.lock();
    let _ = Sink.write_fmt(args);
}

/// Вывод байтов из syscall/драйверов под локом и с замаскированными IRQ.
pub fn write_bytes(bytes: &[u8]) {
    let d = crate::sync::irq::irq_save();
    {
        let _g = LOCK.lock();
        uart::write_bytes(bytes);
    }
    crate::sync::irq::irq_restore(d);
}

/// Без лока: для обработчиков исключений и паники.
pub fn emergency_write(s: &str) {
    uart::write_str(s);
}

pub fn _emergency_print(args: fmt::Arguments) {
    let _ = Sink.write_fmt(args);
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => { $crate::console::_print(format_args!($($arg)*)) };
}
#[macro_export]
macro_rules! kprintln {
    () => { $crate::kprint!("\n") };
    ($($arg:tt)*) => { $crate::kprint!("{}\n", format_args!($($arg)*)) };
}
#[macro_export]
macro_rules! emergency_println {
    ($($arg:tt)*) => { $crate::console::_emergency_print(format_args!("{}\n", format_args!($($arg)*))) };
}
