//! Qualcomm GENI SE UART driver (polled TX).
//!
//! A port of the minimal part of Linux `qcom_geni_serial` (earlycon) and
//! `qcom-geni-se`: the bootloader (ABL) has already configured the UART, and
//! the kernel reprograms the FIFO packing, FIFO mode and frame parameters,
//! after which it runs a single TX command through the GENI main sequencer.
//!
//! Interrupts are not used: all events are polled from
//! `SE_GENI_M_IRQ_STATUS`. Registers are described in `include/linux/soc/qcom/geni-se.h`.
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

// ---- GENI SE registers ----
const GENI_FORCE_DEFAULT_REG: usize = 0x20;
const GENI_OUTPUT_CTRL: usize = 0x24;
const SE_GENI_CGC_CTRL: usize = 0x28;
const SE_GENI_BYTE_GRAN: usize = 0x254;
const SE_GENI_DMA_MODE_EN: usize = 0x258;
const SE_UART_TX_TRANS_CFG: usize = 0x25c;
const SE_GENI_TX_PACKING_CFG0: usize = 0x260;
const SE_GENI_TX_PACKING_CFG1: usize = 0x264;
const SE_UART_TX_WORD_LEN: usize = 0x268;
const SE_UART_TX_STOP_BIT_LEN: usize = 0x26c;
const SE_UART_TX_TRANS_LEN: usize = 0x270;
const SE_UART_RX_TRANS_CFG: usize = 0x280;
const SE_GENI_RX_PACKING_CFG0: usize = 0x284;
const SE_GENI_RX_PACKING_CFG1: usize = 0x288;
const SE_UART_RX_WORD_LEN: usize = 0x28c;
const SE_UART_TX_PARITY_CFG: usize = 0x2a4;
const SE_UART_RX_PARITY_CFG: usize = 0x2a8;
const SE_GENI_M_CMD0: usize = 0x600;
const SE_GENI_M_CMD_CTRL_REG: usize = 0x604;
const SE_GENI_M_IRQ_STATUS: usize = 0x610;
const SE_GENI_M_IRQ_CLEAR: usize = 0x618;
const SE_GENI_S_CMD0: usize = 0x630;
const SE_GENI_S_CMD_CTRL_REG: usize = 0x634;
const SE_GENI_S_IRQ_STATUS: usize = 0x640;
const SE_GENI_S_IRQ_EN: usize = 0x644;
const SE_GENI_S_IRQ_CLEAR: usize = 0x648;
const SE_GENI_TX_FIFO: usize = 0x700;
const SE_GENI_RX_FIFO: usize = 0x780;
const SE_GENI_RX_FIFO_STATUS: usize = 0x804;
const SE_GENI_TX_WATERMARK_REG: usize = 0x80c;
const SE_GENI_RX_WATERMARK_REG: usize = 0x810;
const SE_GENI_RX_RFR_WATERMARK_REG: usize = 0x814;
const SE_GSI_EVENT_EN: usize = 0xe18;
const SE_IRQ_EN: usize = 0xe1c;
const DMA_GENERAL_CFG: usize = 0xe30;

// ---- fields ----
const M_CMD_DONE_EN: u32 = 1 << 0;
const S_CMD_DONE_EN: u32 = 1 << 0;
const M_GENI_CMD_ABORT: u32 = 1 << 1;
const S_GENI_CMD_ABORT: u32 = 1 << 1;
const M_CMD_ABORT_EN: u32 = 1 << 5;
const S_CMD_ABORT_EN: u32 = 1 << 5;
const M_TX_FIFO_WATERMARK_EN: u32 = 1 << 30;
const S_RX_FIFO_WATERMARK_EN: u32 = 1 << 27;
const S_RX_FIFO_LAST_EN: u32 = 1 << 26;
const M_OPCODE_SHFT: u32 = 27;
const UART_START_TX: u32 = 1;
const UART_START_READ: u32 = 2;
const UART_CTS_MASK: u32 = 1 << 1;
const FORCE_DEFAULT: u32 = 1 << 0;
const DEFAULT_CGC_EN: u32 = 0x7f;
const DEFAULT_IO_OUTPUT_CTRL: u32 = 0x7f;
/// AHB_SEC | DMA_AHB | DMA_TX | DMA_RX clock gating.
const DMA_CLK_CGC_ON: u32 = 0xf;
const GENI_DMA_MODE_EN: u32 = 1 << 0;
/// DMA_RX | DMA_TX | GENI_M | GENI_S interrupt enable.
const IRQ_EN_ALL: u32 = 0xf;
const DEF_FIFO_DEPTH_WORDS: u32 = 16;
const DEF_TX_WM: u32 = 2;
const BITS_PER_BYTE: u32 = 8;

/// Upper bound for polling a register (independent of the timer).
const SPIN_LIMIT: u32 = 2_000_000;
/// If the TX FIFO does not drain quickly, the UART is not wired/clocked:
/// disable TX logging instead of blocking the boot.
const TX_SPIN_LIMIT: u32 = 50_000;
static TX_DEAD: AtomicBool = AtomicBool::new(false);

pub struct Geni {
    base: usize,
}

impl Geni {
    pub const fn new(base: usize) -> Self {
        Self { base }
    }

    #[inline]
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    #[inline]
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    fn wait_set(&self, off: usize, mask: u32) -> bool {
        for _ in 0..SPIN_LIMIT {
            if self.r(off) & mask != 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    fn wait_clear(&self, off: usize, mask: u32) -> bool {
        for _ in 0..SPIN_LIMIT {
            if self.r(off) & mask == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    /// SE setup based on `qcom_geni_serial_earlycon_setup`.
    pub fn init(&self) {
        // unconditionally abort the active TX command
        if !self.wait_set(SE_GENI_M_IRQ_STATUS, M_CMD_DONE_EN) {
            self.w(SE_GENI_M_CMD_CTRL_REG, M_GENI_CMD_ABORT);
            self.wait_set(SE_GENI_M_IRQ_STATUS, M_CMD_ABORT_EN);
            self.w(SE_GENI_M_IRQ_CLEAR, M_CMD_ABORT_EN);
        }
        // abort reception
        self.w(SE_GENI_S_CMD_CTRL_REG, S_GENI_CMD_ABORT);
        self.wait_clear(SE_GENI_S_CMD_CTRL_REG, S_GENI_CMD_ABORT);
        self.w(SE_GENI_S_IRQ_CLEAR, S_CMD_DONE_EN | S_CMD_ABORT_EN);
        self.w(GENI_FORCE_DEFAULT_REG, FORCE_DEFAULT);

        // FIFO packing: 4 x 8 bits per word, least significant byte first
        // (cfg0/cfg1 computed for bpw = 8, pack_words = 4, msb_to_lsb = false)
        let cfg0: u32 = 0x0004_380e;
        let cfg1: u32 = 0x000c_3e0e;
        self.w(SE_GENI_TX_PACKING_CFG0, cfg0);
        self.w(SE_GENI_TX_PACKING_CFG1, cfg1);
        self.w(SE_GENI_RX_PACKING_CFG0, cfg0);
        self.w(SE_GENI_RX_PACKING_CFG1, cfg1);
        self.w(SE_GENI_BYTE_GRAN, 0);

        // SE core clocking
        self.w(SE_GENI_CGC_CTRL, self.r(SE_GENI_CGC_CTRL) | DEFAULT_CGC_EN);
        self.w(DMA_GENERAL_CFG, self.r(DMA_GENERAL_CFG) | DMA_CLK_CGC_ON);
        self.w(GENI_OUTPUT_CTRL, DEFAULT_IO_OUTPUT_CTRL);
        self.w(GENI_FORCE_DEFAULT_REG, FORCE_DEFAULT);

        // clear interrupts
        self.w(SE_GSI_EVENT_EN, 0);
        self.w(SE_GENI_M_IRQ_CLEAR, 0xffff_ffff);
        self.w(SE_GENI_S_IRQ_CLEAR, 0xffff_ffff);
        self.w(SE_IRQ_EN, 0xffff_ffff);

        // FIFO mode instead of DMA
        self.w(SE_IRQ_EN, self.r(SE_IRQ_EN) | IRQ_EN_ALL);
        self.w(SE_GENI_DMA_MODE_EN, self.r(SE_GENI_DMA_MODE_EN) & !GENI_DMA_MODE_EN);
        self.w(SE_GSI_EVENT_EN, 0);

        // receive watermarks
        self.w(SE_GENI_RX_WATERMARK_REG, DEF_FIFO_DEPTH_WORDS / 2);
        self.w(SE_GENI_RX_RFR_WATERMARK_REG, DEF_FIFO_DEPTH_WORDS - 2);

        // UART frame: 8N1, no flow control
        self.w(SE_UART_TX_TRANS_CFG, UART_CTS_MASK);
        self.w(SE_UART_TX_PARITY_CFG, 0);
        self.w(SE_UART_RX_TRANS_CFG, 0);
        self.w(SE_UART_RX_PARITY_CFG, 0);
        self.w(SE_UART_TX_WORD_LEN, BITS_PER_BYTE);
        self.w(SE_UART_RX_WORD_LEN, BITS_PER_BYTE);
        self.w(SE_UART_TX_STOP_BIT_LEN, 0);
    }

    /// Short TX-only poll. A live UART drains the FIFO in a few iterations;
    /// a dead one must not stall the boot.
    fn wait_set_tx(&self, off: usize, mask: u32) -> bool {
        for _ in 0..TX_SPIN_LIMIT {
            if self.r(off) & mask != 0 {
                return true;
            }
            core::hint::spin_loop();
        }
        false
    }

    /// Send bytes with a single TX command (polled).
    pub fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() || TX_DEAD.load(Ordering::Relaxed) {
            return;
        }
        self.w(SE_GENI_TX_WATERMARK_REG, DEF_TX_WM);
        self.w(SE_GENI_M_IRQ_CLEAR, M_CMD_DONE_EN);
        self.w(SE_UART_TX_TRANS_LEN, bytes.len() as u32);
        self.w(SE_GENI_M_CMD0, UART_START_TX << M_OPCODE_SHFT);

        let mut i = 0;
        while i < bytes.len() {
            if !self.wait_set_tx(SE_GENI_M_IRQ_STATUS, M_TX_FIFO_WATERMARK_EN) {
                TX_DEAD.store(true, Ordering::Relaxed);
                break;
            }
            let n = core::cmp::min(bytes.len() - i, 8);
            let words = n / 4;
            for wi in 0..words {
                let b = &bytes[i + wi * 4..i + wi * 4 + 4];
                let word =
                    (b[0] as u32) << 24 | (b[1] as u32) << 16 | (b[2] as u32) << 8 | b[3] as u32;
                self.w(SE_GENI_TX_FIFO, word);
            }
            let rem = n % 4;
            if rem > 0 && i + n == bytes.len() {
                // the last incomplete group is right-aligned
                let mut word = 0u32;
                for k in 0..rem {
                    word |= (bytes[i + words * 4 + k] as u32) << (8 * k);
                }
                self.w(SE_GENI_TX_FIFO, word);
            }
            self.w(SE_GENI_M_IRQ_CLEAR, M_TX_FIFO_WATERMARK_EN);
            i += n;
        }
        if !self.wait_set_tx(SE_GENI_M_IRQ_STATUS, M_CMD_DONE_EN) {
            TX_DEAD.store(true, Ordering::Relaxed);
        }
        self.w(SE_GENI_M_IRQ_CLEAR, M_CMD_DONE_EN);
    }

    /// False after TX was disabled because the FIFO never drained.
    pub fn tx_alive() -> bool {
        !TX_DEAD.load(Ordering::Relaxed)
    }

    /// Disable TX logging entirely (veux without a debug UART).
    pub fn disable_tx() {
        TX_DEAD.store(true, Ordering::Relaxed);
    }

    /// Enable interrupt-driven reception. In FIFO mode the GENI UART receives
    /// continuously: it is enough to start a READ command and enable the watermark IRQ.
    pub fn enable_rx_irq(&self) {
        self.w(SE_GENI_RX_WATERMARK_REG, 1);
        self.w(SE_GENI_RX_RFR_WATERMARK_REG, DEF_FIFO_DEPTH_WORDS - 2);
        self.w(SE_GENI_S_IRQ_CLEAR, 0xffff_ffff);
        self.w(SE_GENI_S_IRQ_EN, self.r(SE_GENI_S_IRQ_EN) | S_RX_FIFO_WATERMARK_EN);
        // Start continuous reading.
        self.w(SE_GENI_S_CMD0, UART_START_READ << M_OPCODE_SHFT);
    }

    pub fn disable_rx_irq(&self) {
        self.w(SE_GENI_S_IRQ_EN, self.r(SE_GENI_S_IRQ_EN) & !S_RX_FIFO_WATERMARK_EN);
        self.w(SE_GENI_S_CMD_CTRL_REG, S_GENI_CMD_ABORT);
        self.w(SE_GENI_S_IRQ_CLEAR, 0xffff_ffff);
    }

    /// IRQ handler: drain words from the RX FIFO. Returns the number of bytes.
    /// Byte layout within a word: least significant byte first (as in TX packing).
    pub fn handle_irq(&self) -> usize {
        let status = self.r(SE_GENI_S_IRQ_STATUS);
        if status == 0 {
            return 0;
        }
        let words = (self.r(SE_GENI_RX_FIFO_STATUS) & 0x1ff) as usize;
        let mut n = 0;
        for _ in 0..words.min(64) {
            let w = self.r(SE_GENI_RX_FIFO);
            for k in 0..4 {
                crate::console::input::push((w >> (8 * k)) as u8);
                n += 1;
            }
        }
        self.w(SE_GENI_S_IRQ_CLEAR, status);
        // On error/overrun, restart the READ command.
        if status & S_RX_FIFO_LAST_EN != 0 {
            self.w(SE_GENI_S_CMD0, UART_START_READ << M_OPCODE_SHFT);
        }
        n
    }
}
