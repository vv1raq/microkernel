//! Драйвер ARM PL011 UART (polled).
use core::ptr::{read_volatile, write_volatile};

const DR: usize = 0x00;
const FR: usize = 0x18;
const IBRD: usize = 0x24;
const FBRD: usize = 0x28;
const LCR_H: usize = 0x2c;
const CR: usize = 0x30;
const IMSC: usize = 0x38;
const ICR: usize = 0x44;

const FR_RXFE: u32 = 1 << 4;
const FR_TXFF: u32 = 1 << 5;

#[derive(Clone, Copy)]
pub struct Pl011 {
    base: usize,
}

impl Pl011 {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn read(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    #[inline]
    fn write(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// `clock_hz == 0` или `baud == 0` — скорость не трогаем (QEMU / прошивка).
    pub fn init(&self, clock_hz: u32, baud: u32) {
        self.write(CR, 0);
        self.write(ICR, 0x7ff);
        if clock_hz != 0 && baud != 0 {
            let div = (clock_hz as u64 * 4) / baud as u64;
            self.write(IBRD, (div >> 6) as u32);
            self.write(FBRD, (div & 0x3f) as u32);
        }
        self.write(LCR_H, 0x70); // 8N1, FIFO
        self.write(IMSC, 0);
        self.write(CR, 0x301); // UARTEN | TXE | RXE
    }

    pub fn putc(&self, b: u8) {
        while self.read(FR) & FR_TXFF != 0 {
            core::hint::spin_loop();
        }
        self.write(DR, b as u32);
    }

    pub fn try_getc(&self) -> Option<u8> {
        if self.read(FR) & FR_RXFE != 0 {
            None
        } else {
            Some(self.read(DR) as u8)
        }
    }
}
