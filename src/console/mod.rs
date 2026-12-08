pub mod console;
pub mod fbcon;
pub(crate) mod font8x16;
pub mod input;
pub mod uart;
pub use console::{_emergency_print, _print, write_bytes};

/// Read a single input byte (non-blocking).
pub fn read_byte() -> Option<u8> {
    input::pop()
}

/// Whether there is input in the buffer.
pub fn input_available() -> usize {
    input::available()
}
