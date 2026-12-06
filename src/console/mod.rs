pub mod console;
pub mod uart;
pub use console::{_emergency_print, _print, emergency_write, write_bytes};
