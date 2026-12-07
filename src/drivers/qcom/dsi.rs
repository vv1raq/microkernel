//! DSI command transport on the bootloader-initialized controller.
//!
//! The bootloader leaves DSI0/MDSS running in continuous-splash mode. This
//! module does not reset the PHY/PLL or the panel; it builds MIPI DSI packets
//! and sends them through the controller's embedded command-DMA path using
//! the SMMU-mapped command buffer allocated by `display::alloc_cmd_buffer()`.
//! A FIFO path (test-pattern generator) is kept as a fallback when no command
//! buffer is available.
//!
//! Actual panel sequencing is gated by `config::BOOT_DSI_PANEL_SEQUENCE` so a
//! normal boot keeps the bootloader splash untouched. `log_status()` and the
//! optional DCS read are safe diagnostics.
use crate::arch::aarch64::cache;
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::display::{self, PanelCmd};
use crate::drivers::timer;
use crate::sync::SpinLock;

// DSI controller registers (dsi_ctrl_reg.h).
const DSI_CTRL: usize = 0x0004;
const DSI_STATUS: usize = 0x0008;
const DSI_FIFO_STATUS: usize = 0x000c;
const DSI_COMMAND_MODE_DMA_CTRL: usize = 0x003c;
const DSI_DMA_CMD_OFFSET: usize = 0x0048;
const DSI_DMA_CMD_LENGTH: usize = 0x004c;
const DSI_DMA_FIFO_CTRL: usize = 0x0050;
const DSI_RDBK_DATA0: usize = 0x006c;
const DSI_RDBK_DATA1: usize = 0x0070;
const DSI_RDBK_DATA2: usize = 0x0074;
const DSI_RDBK_DATA3: usize = 0x0078;
const DSI_CMD_MODE_DMA_SW_TRIGGER: usize = 0x0090;
const DSI_CLK_STATUS: usize = 0x0120;
const DSI_TEST_PATTERN_GEN_CTRL: usize = 0x015c;
const DSI_TEST_PATTERN_GEN_CMD_DMA_INIT_VAL: usize = 0x017c;
const DSI_RDBK_DATA_CTRL: usize = 0x01d4;
const DSI_TPG_DMA_FIFO_RESET: usize = 0x01ec;

// DSI PHY v3.0 / 10nm PLL registers (dsi_phy_hw_v3_0.c, dsi_pll_10nm.c).
const PHY_CMN_CTRL_0: usize = 0x024;
const PHY_CMN_PHY_STATUS: usize = 0x0ec;
const PHY_CMN_LANE_STATUS0: usize = 0x0f4;
const PHY_CMN_LANE_STATUS1: usize = 0x0f8;
const PLL_COMMON_STATUS_ONE: usize = 0x1a0;

const DSI_CTRL_EN: u32 = 1 << 0;
const CMD_MODE_DMA_DONE: u32 = 1 << 0;
const BTA_DONE: u32 = 1 << 5;

const DMA_CTRL_BROADCAST: u32 = 1 << 31;
const DMA_CTRL_MASTER: u32 = 1 << 30;
const DMA_CTRL_EMBEDDED: u32 = 1 << 28;
const DMA_CTRL_LPM: u32 = 1 << 26;
const DMA_CTRL_PKT_TYPE: u32 = 1 << 24;
const DMA_CTRL_WC_SEL: u32 = 1 << 29;

const FIFO_CTRL_DISABLE_WM: u32 = (1 << 20) | (1 << 16);
const TPG_FIFO_MODE: u32 = (1 << 1) | (1 << 2) | (0x3 << 16);

const HDR_LAST: u8 = 1 << 7;
const HDR_BTA: u8 = 1 << 5;
const HDR_PAYLOAD: u8 = 1 << 6;

const MAX_PKT: usize = 512;
const EMBEDDED_MAX: usize = 512;

static DSI_LOCK: SpinLock<()> = SpinLock::new(());

#[derive(Clone, Copy)]
pub struct DsiStatus {
    pub ctrl: u32,
    pub status: u32,
    pub fifo: u32,
    pub clk: u32,
}

#[derive(Clone, Copy)]
pub struct PhyStatus {
    pub phy_status: u32,
    pub pll_lock: u32,
    pub ctrl0: u32,
    pub lane_status0: u32,
    pub lane_status1: u32,
}

fn controller() -> Option<Mmio> {
    display::dsi_ctrl_block().map(|b| b.mmio)
}

fn dsb() {
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

fn delay_ms(ms: u32) {
    if ms == 0 {
        return;
    }
    let freq = timer::freq().max(1);
    let start = timer::counter();
    let ticks = freq.saturating_mul(ms as u64) / 1000;
    while timer::counter().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

fn delay_us(us: u32) {
    let freq = timer::freq().max(1);
    let start = timer::counter();
    let ticks = (freq.saturating_mul(us as u64) / 1_000_000).max(1);
    while timer::counter().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
}

/// Read-only snapshot of the live controller state.
pub fn status() -> Option<DsiStatus> {
    let c = controller()?;
    Some(DsiStatus {
        ctrl: c.r32(DSI_CTRL),
        status: c.r32(DSI_STATUS),
        fifo: c.r32(DSI_FIFO_STATUS),
        clk: c.r32(DSI_CLK_STATUS),
    })
}

pub fn phy_status() -> Option<PhyStatus> {
    let phy = display::dsi_phy_block()?.mmio;
    let pll = display::dsi_phy_pll()?;
    Some(PhyStatus {
        phy_status: phy.r32(PHY_CMN_PHY_STATUS),
        pll_lock: pll.r32(PLL_COMMON_STATUS_ONE),
        ctrl0: phy.r32(PHY_CMN_CTRL_0),
        lane_status0: phy.r32(PHY_CMN_LANE_STATUS0),
        lane_status1: phy.r32(PHY_CMN_LANE_STATUS1),
    })
}

pub fn log_status() {
    if let Some(s) = status() {
        crate::kprintln!(
            "dsi: ctrl {:#x} status {:#x} fifo {:#x} clk {:#x}{}",
            s.ctrl,
            s.status,
            s.fifo,
            s.clk,
            if s.ctrl & DSI_CTRL_EN != 0 { "" } else { " (controller disabled)" }
        );
    }
    if let Some(p) = phy_status() {
        crate::kprintln!(
            "dsi: phy {:#x} pll-lock {:#x} ctrl0 {:#x} lanes {:#x}/{:#x}",
            p.phy_status,
            p.pll_lock,
            p.ctrl0,
            p.lane_status0,
            p.lane_status1
        );
    }
}

fn is_long(dtype: u8) -> bool {
    matches!(dtype, 0x09 | 0x19 | 0x29 | 0x39)
}

fn is_read(dtype: u8) -> bool {
    matches!(dtype, 0x04 | 0x06 | 0x14 | 0x24)
}

/// Build the MSM-specific command buffer layout:
/// `[wc/param0, wc/param1, dtype|vc, flags, payload...]`.
/// Returns the padded packet length.
fn build_packet(buf: &mut [u8], dtype: u8, payload: &[u8], vc: u8, last: bool) -> usize {
    let mut size;
    if is_long(dtype) {
        let len = payload.len().min(buf.len().saturating_sub(4));
        buf[0] = (len & 0xff) as u8;
        buf[1] = ((len >> 8) & 0xff) as u8;
        buf[2] = ((vc & 3) << 6) | (dtype & 0x3f);
        buf[3] = HDR_PAYLOAD;
        buf[4..4 + len].copy_from_slice(&payload[..len]);
        size = 4 + len;
        while size & 3 != 0 {
            buf[size] = 0xff;
            size += 1;
        }
    } else {
        buf[0] = payload.first().copied().unwrap_or(0);
        buf[1] = payload.get(1).copied().unwrap_or(0);
        buf[2] = ((vc & 3) << 6) | (dtype & 0x3f);
        buf[3] = 0;
        size = 4;
    }
    if last {
        buf[3] |= HDR_LAST;
    }
    if is_read(dtype) {
        buf[3] |= HDR_BTA;
    }
    size
}

fn wait_status(c: &Mmio, mask: u32, timeout_ms: u32) -> u32 {
    let freq = timer::freq().max(1);
    let start = timer::counter();
    let ticks = freq.saturating_mul(timeout_ms as u64) / 1000;
    loop {
        let s = c.r32(DSI_STATUS);
        if s & mask == mask {
            c.w32(DSI_STATUS, s & mask);
            return s;
        }
        if timer::counter().wrapping_sub(start) > ticks {
            return s;
        }
        core::hint::spin_loop();
    }
}

fn kick_embedded(c: &Mmio, pkt: &[u8], lpm: bool) -> bool {
    let Some((pa, iova)) = display::cmd_buffer() else {
        return false;
    };
    if pkt.len() > EMBEDDED_MAX || iova > u32::MAX as usize {
        return false;
    }
    // The DSI controller is a DMA master: make the packet visible to it.
    unsafe {
        core::ptr::copy_nonoverlapping(pkt.as_ptr(), pa as *mut u8, pkt.len());
    }
    cache::clean_inval_dcache_range(pa, pa + 4096);
    dsb();

    let mut reg = c.r32(DSI_COMMAND_MODE_DMA_CTRL);
    reg &= !(DMA_CTRL_BROADCAST | DMA_CTRL_MASTER | DMA_CTRL_PKT_TYPE | DMA_CTRL_WC_SEL);
    reg |= DMA_CTRL_EMBEDDED;
    if lpm {
        reg |= DMA_CTRL_LPM;
    } else {
        reg &= !DMA_CTRL_LPM;
    }
    c.w32(DSI_COMMAND_MODE_DMA_CTRL, reg);

    let mut fifo = c.r32(DSI_DMA_FIFO_CTRL);
    fifo |= FIFO_CTRL_DISABLE_WM;
    c.w32(DSI_DMA_FIFO_CTRL, fifo);

    c.w32(DSI_DMA_CMD_OFFSET, iova as u32);
    c.w32(DSI_DMA_CMD_LENGTH, pkt.len() as u32);
    dsb();
    c.w32(DSI_CMD_MODE_DMA_SW_TRIGGER, 1);
    true
}

fn kick_fifo(c: &Mmio, pkt: &[u8], lpm: bool) -> bool {
    // Reset the TPG FIFO first (stock dsi_ctrl_hw_cmn_reset_cmd_fifo).
    c.w32(DSI_TEST_PATTERN_GEN_CTRL, 0);
    c.w32(DSI_TPG_DMA_FIFO_RESET, 1);
    delay_us(1);
    c.w32(DSI_TPG_DMA_FIFO_RESET, 0);

    c.w32(DSI_TEST_PATTERN_GEN_CTRL, TPG_FIFO_MODE);
    let words = (pkt.len() + 3) / 4;
    for i in 0..words {
        let mut w = [0xffu8; 4];
        let n = (pkt.len() - i * 4).min(4);
        w[..n].copy_from_slice(&pkt[i * 4..i * 4 + n]);
        c.w32(
            DSI_TEST_PATTERN_GEN_CMD_DMA_INIT_VAL,
            u32::from_le_bytes(w),
        );
    }
    if words & 1 != 0 {
        c.w32(DSI_TEST_PATTERN_GEN_CMD_DMA_INIT_VAL, 0);
    }

    let mut reg = c.r32(DSI_COMMAND_MODE_DMA_CTRL);
    reg &= !(DMA_CTRL_BROADCAST | DMA_CTRL_MASTER);
    reg |= DMA_CTRL_EMBEDDED;
    if lpm {
        reg |= DMA_CTRL_LPM;
    } else {
        reg &= !DMA_CTRL_LPM;
    }
    c.w32(DSI_COMMAND_MODE_DMA_CTRL, reg);
    c.w32(DSI_DMA_CMD_LENGTH, pkt.len() as u32);
    dsb();
    c.w32(DSI_CMD_MODE_DMA_SW_TRIGGER, 1);
    true
}

/// Send one MIPI DSI packet. `payload` is the command/parameter bytes (the
/// DCS command itself is `payload[0]`).
pub fn send(dtype: u8, payload: &[u8], lpm: bool, last: bool, vc: u8) -> bool {
    let Some(c) = controller() else {
        return false;
    };
    if c.r32(DSI_CTRL) & DSI_CTRL_EN == 0 {
        return false;
    }

    let _g = DSI_LOCK.lock();
    let mut pkt = [0xffu8; MAX_PKT];
    let size = build_packet(&mut pkt, dtype, payload, vc, last);
    let pkt = &pkt[..size];

    let mut kicked = kick_embedded(&c, pkt, lpm);
    if !kicked {
        kicked = kick_fifo(&c, pkt, lpm);
    }
    if !kicked {
        return false;
    }

    let mask = CMD_MODE_DMA_DONE | if is_read(dtype) { BTA_DONE } else { 0 };
    let st = wait_status(&c, mask, 100);
    st & CMD_MODE_DMA_DONE != 0
}

fn send_cmd(cmd: &PanelCmd, payload: &[u8]) -> bool {
    let n = (cmd.len as usize).min(payload.len());
    send(cmd.dtype, &payload[..n], true, cmd.last, cmd.vc)
}

/// Send the parsed `qcom,mdss-dsi-on-command` sequence.
pub fn send_panel_on() -> usize {
    let n = display::panel_on_commands();
    let mut sent = 0;
    for i in 0..n {
        let Some(cmd) = display::panel_on_command(i) else {
            break;
        };
        let payload = display::panel_on_payload(&cmd);
        if send_cmd(&cmd, &payload) {
            sent += 1;
        }
        if cmd.wait_ms != 0 {
            delay_ms(cmd.wait_ms as u32);
        }
    }
    sent
}

/// Send the parsed `qcom,mdss-dsi-pre-off-command` sequence.
pub fn send_panel_off() -> usize {
    let n = display::panel_off_commands();
    let mut sent = 0;
    for i in 0..n {
        let Some(cmd) = display::panel_off_command(i) else {
            break;
        };
        let payload = display::panel_off_payload(&cmd);
        if send_cmd(&cmd, &payload) {
            sent += 1;
        }
        if cmd.wait_ms != 0 {
            delay_ms(cmd.wait_ms as u32);
        }
    }
    sent
}

/// DCS read (e.g. 0x0A = get power mode, 0xDA = get panel ID).
pub fn read_dcs(cmd: u8) -> Option<u8> {
    let c = controller()?;
    if c.r32(DSI_CTRL) & DSI_CTRL_EN == 0 {
        return None;
    }
    c.w32(DSI_RDBK_DATA_CTRL, 1);
    dsb();
    c.w32(DSI_RDBK_DATA_CTRL, 0);
    dsb();

    if !send(0x06, &[cmd], true, true, 0) {
        return None;
    }
    let ctrl = c.r32(DSI_RDBK_DATA_CTRL);
    if (ctrl >> 16) & 0xffff == 0 {
        return None;
    }
    let data = c.r32(DSI_RDBK_DATA0);
    Some((u32::from_be(data) & 0xff) as u8)
}

pub fn panel_power_mode() -> Option<u8> {
    read_dcs(0x0a)
}

/// DCS 0x51 set-display-brightness. Handles the `bl-inverted-dbv` byte swap.
pub fn set_brightness(level: u32) -> bool {
    let mut lvl = level & 0xffff;
    if display::bl_inverted() {
        lvl = ((lvl & 0xff) << 8) | (lvl >> 8);
    }
    // The panel does not set qcom,bl-dsc-cmd-state, so stock uses HS mode.
    send(
        0x39,
        &[0x51, (lvl >> 8) as u8, (lvl & 0xff) as u8],
        false,
        true,
        0,
    )
}

/// Validate the MSM packet layout without touching hardware.
pub fn selftest() -> bool {
    let mut ok = true;
    let mut buf = [0u8; 64];

    // DCS short write: [param0, param1, dtype, last].
    let n = build_packet(&mut buf, 0x05, &[0x11], 0, true);
    ok &= n == 4;
    ok &= buf[0] == 0x11 && buf[1] == 0 && buf[2] == 0x05;
    ok &= buf[3] & HDR_LAST != 0 && buf[3] & HDR_BTA == 0;

    // DCS long write: [wc_lo, wc_hi, dtype, payload|last, data...].
    let n = build_packet(&mut buf, 0x39, &[0x9e, 0x01, 0x02, 0x03], 0, false);
    ok &= n == 8;
    ok &= buf[0] == 4 && buf[1] == 0 && buf[2] == 0x39;
    ok &= buf[3] & HDR_PAYLOAD != 0 && buf[3] & HDR_LAST == 0;
    ok &= buf[4] == 0x9e;

    // DCS read: BTA bit must be set.
    let n = build_packet(&mut buf, 0x06, &[0x0a], 0, true);
    ok &= n == 4 && buf[3] & HDR_BTA != 0;

    // Long packet padding to a 32-bit boundary.
    let n = build_packet(&mut buf, 0x39, &[0x01, 0x02, 0x03], 0, true);
    ok &= n == 8 && buf[7] == 0xff && buf[3] & HDR_LAST != 0;
    ok
}
