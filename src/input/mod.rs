//! Input subsystem: queue of touch events.
pub mod touch;

/// Event format for EL0 (`SYS_INPUT_READ`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TouchEvent {
    pub x: u32,
    pub y: u32,
    pub pressure: u32,
    pub id: u32,
    /// 1 — touch, 0 — release.
    pub down: u32,
    pub reserved: u32,
}
