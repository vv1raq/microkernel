//! Small helper for driver MMIO registers.
use crate::mm::mmu;
use core::ptr::{read_volatile, write_volatile};

#[derive(Clone, Copy)]
pub struct Mmio {
    base: usize,
    size: usize,
}

impl Mmio {
    /// Map the window as Device-nGnRnE. An existing device mapping is fine:
    /// several drivers decode the same MDSS/GIC window.
    pub fn map(base: usize, size: usize) -> Option<Self> {
        let size = size.max(0x1000);
        match mmu::map_device(base, size) {
            Ok(()) | Err(mmu::MapError::Exists) => Some(Self { base, size }),
            Err(_) => None,
        }
    }

    #[inline]
    pub fn base(&self) -> usize {
        self.base
    }

    #[inline]
    pub fn size(&self) -> usize {
        self.size
    }

    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        if off + 4 > self.size {
            return 0;
        }
        unsafe { read_volatile((self.base + off) as *const u32) }
    }

    #[inline]
    pub fn w32(&self, off: usize, v: u32) {
        if off + 4 > self.size {
            return;
        }
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    #[inline]
    pub fn r64(&self, off: usize) -> u64 {
        (self.r32(off) as u64) | ((self.r32(off + 4) as u64) << 32)
    }

    #[inline]
    pub fn w64(&self, off: usize, v: u64) {
        self.w32(off, v as u32);
        self.w32(off + 4, (v >> 32) as u32);
    }

    #[inline]
    pub fn set_bits(&self, off: usize, bits: u32) {
        self.w32(off, self.r32(off) | bits);
    }

    #[inline]
    pub fn clear_bits(&self, off: usize, bits: u32) {
        self.w32(off, self.r32(off) & !bits);
    }
}
