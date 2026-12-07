//! Qualcomm GENI I2C (QUP) in FIFO mode.
//!
//! The registers and sequence are taken from `i2c-qcom-geni.c` and
//! `qcom-geni-se.h`: SER clock config, SCL counters, M_CMD I2C_WRITE/READ,
//! TX/RX FIFO. DMA is not used — FIFO is enough for the touchscreen.
use crate::drivers::mmio::Mmio;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

const SE_GENI_M_CMD0: usize = 0x600;
const SE_GENI_M_CMD_CTRL: usize = 0x604;
const SE_GENI_M_IRQ_STATUS: usize = 0x610;
const SE_GENI_M_IRQ_EN: usize = 0x614;
const SE_GENI_M_IRQ_CLEAR: usize = 0x618;
const SE_GENI_TX_FIFO: usize = 0x700;
const SE_GENI_RX_FIFO: usize = 0x780;
const SE_GENI_TX_FIFO_STATUS: usize = 0x800;
const SE_GENI_RX_FIFO_STATUS: usize = 0x804;
const SE_GENI_TX_WATERMARK: usize = 0x80c;
const SE_GENI_DMA_MODE_EN: usize = 0x258;
const SE_I2C_TX_TRANS_LEN: usize = 0x26c;
const SE_I2C_RX_TRANS_LEN: usize = 0x270;
const SE_I2C_SCL_COUNTERS: usize = 0x278;
const SE_GENI_CLK_SEL: usize = 0x7c;
const GENI_SER_M_CLK_CFG: usize = 0x48;

const M_CMD_DONE: u32 = 1 << 0;
const M_CMD_FAILURE: u32 = 1 << 3;
const M_CMD_ABORT: u32 = 1 << 5;
const M_GP_IRQ_1: u32 = 1 << 10; // NACK
const M_CMD_ABORT_BIT: u32 = 1 << 1;
const M_OPCODE_SHFT: u32 = 27;
const I2C_WRITE: u32 = 0x1;
const I2C_READ: u32 = 0x2;
const STOP_STRETCH: u32 = 1 << 2;
const SLV_ADDR_SHFT: u32 = 9;
const SLV_ADDR_MSK: u32 = 0x7f << SLV_ADDR_SHFT;
const RX_FIFO_WC_MSK: u32 = 0x1ff_ffff;

#[derive(Clone, Copy)]
pub struct GeniI2c {
    pub mmio: Mmio,
    pub base: usize,
    pub irq: u32,
    pub ready: bool,
}

static BUS: SpinLock<Option<GeniI2c>> = SpinLock::new(None);

impl GeniI2c {
    fn wait_done(&self, timeout_ms: u64) -> bool {
        let end = crate::drivers::timer::counter()
            + crate::drivers::timer::freq() / 1000 * timeout_ms;
        while crate::drivers::timer::counter() < end {
            let st = self.mmio.r32(SE_GENI_M_IRQ_STATUS);
            if st & (M_CMD_DONE | M_CMD_FAILURE | M_CMD_ABORT | M_GP_IRQ_1) != 0 {
                return st & M_CMD_DONE != 0;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn abort(&self) {
        self.mmio.w32(SE_GENI_M_CMD_CTRL, M_CMD_ABORT_BIT);
        for _ in 0..100_000 {
            if self.mmio.r32(SE_GENI_M_IRQ_STATUS) & M_CMD_ABORT != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        self.mmio.w32(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
    }

    pub fn init(&mut self) -> bool {
        self.mmio.w32(SE_GENI_DMA_MODE_EN, 0);
        self.mmio.w32(SE_GENI_M_IRQ_EN, 0);
        self.mmio.w32(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
        self.mmio.w32(SE_GENI_CLK_SEL, 0);
        // 400 kHz with a 19.2 MHz source: div=2, high=5, low=12, cycle=24.
        self.mmio.w32(GENI_SER_M_CLK_CFG, (2 << 4) | 1);
        self.mmio.w32(SE_I2C_SCL_COUNTERS, (5 << 20) | (12 << 10) | 24);
        self.ready = true;
        true
    }

    fn start_write(&mut self, addr: u8, data: &[u8], stretch: bool) -> bool {
        self.mmio.w32(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
        self.mmio.w32(SE_I2C_TX_TRANS_LEN, data.len() as u32);
        let mut i = 0;
        while i < data.len() {
            let mut w = 0u32;
            for k in 0..4 {
                if i + k < data.len() {
                    w |= (data[i + k] as u32) << (8 * k);
                }
            }
            self.mmio.w32(SE_GENI_TX_FIFO, w);
            i += 4;
        }
        self.mmio.w32(SE_GENI_TX_WATERMARK, 1);
        let param = ((addr as u32) << SLV_ADDR_SHFT) & SLV_ADDR_MSK
            | if stretch { STOP_STRETCH } else { 0 };
        self.mmio.w32(SE_GENI_M_CMD0, (I2C_WRITE << M_OPCODE_SHFT) | param);
        if self.wait_done(100) {
            self.mmio.w32(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
            true
        } else {
            self.abort();
            false
        }
    }

    fn start_read(&mut self, addr: u8, out: &mut [u8]) -> bool {
        self.mmio.w32(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
        self.mmio.w32(SE_I2C_RX_TRANS_LEN, out.len() as u32);
        let param = ((addr as u32) << SLV_ADDR_SHFT) & SLV_ADDR_MSK;
        self.mmio.w32(SE_GENI_M_CMD0, (I2C_READ << M_OPCODE_SHFT) | param);
        if !self.wait_done(100) {
            self.abort();
            return false;
        }
        let words = (self.mmio.r32(SE_GENI_RX_FIFO_STATUS) & RX_FIFO_WC_MSK) as usize;
        let mut done = 0;
        for _ in 0..words.min(64) {
            let w = self.mmio.r32(SE_GENI_RX_FIFO);
            for k in 0..4 {
                if done < out.len() {
                    out[done] = (w >> (8 * k)) as u8;
                    done += 1;
                }
            }
            if done >= out.len() {
                break;
            }
        }
        self.mmio.w32(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
        done == out.len()
    }

    pub fn write(&mut self, addr: u8, data: &[u8]) -> bool {
        self.ready && self.start_write(addr, data, false)
    }

    pub fn read(&mut self, addr: u8, out: &mut [u8]) -> bool {
        self.ready && self.start_read(addr, out)
    }

    /// Write a register (2 bytes BE) and read the response — Goodix protocol.
    pub fn write_read(&mut self, addr: u8, reg: u16, out: &mut [u8]) -> bool {
        let b = [(reg >> 8) as u8, reg as u8];
        if !self.start_write(addr, &b, true) {
            return false;
        }
        self.start_read(addr, out)
    }
}

pub fn probe(fdt: &Fdt, bus_base: usize) -> bool {
    let mut found = None;
    fdt.walk(|n| {
        if n.has_compatible("qcom,i2c-geni") {
            if let Some((base, size)) = n.reg(0) {
                if base as usize == bus_base {
                    let irq = n.prop("interrupts").and_then(Fdt::interrupts_first).unwrap_or(0);
                    if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                        found = Some(GeniI2c { mmio, base: base as usize, irq, ready: false });
                    }
                }
            }
        }
        true
    });
    let Some(mut bus) = found else {
        return false;
    };
    let ok = bus.init();
    crate::kprintln!("geni-i2c: {:#x} irq {} {}", bus.base, bus.irq, if ok { "ready" } else { "FAILED" });
    *BUS.lock() = Some(bus);
    ok
}

pub fn present() -> bool {
    BUS.lock().as_ref().map_or(false, |b| b.ready)
}

pub fn irq() -> u32 {
    BUS.lock().as_ref().map_or(0, |b| b.irq)
}

pub fn write_read(addr: u8, reg: u16, out: &mut [u8]) -> bool {
    BUS.lock().as_mut().map_or(false, |b| b.write_read(addr, reg, out))
}

pub fn write(addr: u8, data: &[u8]) -> bool {
    BUS.lock().as_mut().map_or(false, |b| b.write(addr, data))
}

pub fn read(addr: u8, out: &mut [u8]) -> bool {
    BUS.lock().as_mut().map_or(false, |b| b.read(addr, out))
}
