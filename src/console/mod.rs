pub mod console;
pub mod input;
pub mod uart;
pub use console::{_emergency_print, _print, emergency_write, write_bytes};

/// Прочитать один байт ввода (неблокирующе).
pub fn read_byte() -> Option<u8> {
    input::pop()
}

/// Есть ли ввод в буфере.
pub fn input_available() -> usize {
    input::available()
}
