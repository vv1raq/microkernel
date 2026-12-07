//! Input-подсистема: очередь touch-событий.
pub mod touch;

/// Формат события для EL0 (`SYS_INPUT_READ`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TouchEvent {
    pub x: u32,
    pub y: u32,
    pub pressure: u32,
    pub id: u32,
    /// 1 — касание, 0 — отпускание.
    pub down: u32,
    pub reserved: u32,
}
