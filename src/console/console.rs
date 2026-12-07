//! Консоль: печать под локом и emergency-печать в обход лока.
use super::uart;
use crate::sync::SpinLock;
use core::fmt::{self, Write};

static LOCK: SpinLock<()> = SpinLock::new(());

struct Sink;
impl Write for Sink {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        uart::write_str(s);
        super::fbcon::write_str(s);
        Ok(())
    }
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
        super::fbcon::write_bytes(bytes);
    }
    crate::sync::irq::irq_restore(d);
}

/// Без лока: для обработчиков исключений и паники.
pub fn emergency_write(s: &str) {
    uart::write_str(s);
    super::fbcon::emergency_write(s);
}

pub fn _emergency_print(args: fmt::Arguments) {
    // Не используем Sink: panic может произойти, когда console lock уже
    // удерживается. fbcon::emergency_write работает через try_lock.
    let mut buf = [0u8; 512];
    let mut w = EmergencySink { buf: &mut buf, n: 0 };
    let _ = w.write_fmt(args);
    let n = w.n;
    let s = core::str::from_utf8(&buf[..n]).unwrap_or("");
    uart::write_str(s);
    super::fbcon::emergency_write(s);
}

struct EmergencySink<'a> {
    buf: &'a mut [u8],
    n: usize,
}

impl Write for EmergencySink<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let n = s.len().min(self.buf.len().saturating_sub(self.n));
        self.buf[self.n..self.n + n].copy_from_slice(&s.as_bytes()[..n]);
        self.n += n;
        Ok(())
    }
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
