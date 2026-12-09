//! Display: MDSS/SDE, DSI controller/PHY, panel and simple-framebuffer.
//!
//! The bootloader leaves MDSS/DSI running in continuous-splash mode, so the
//! framebuffer console can draw immediately. This module registers the blocks,
//! enables the dispcc branches/GDSC/reset and panel AVDD, and reports the MDSS
//! and DSI PHY revisions. A full modeset/SDE pipe is still a separate port.
use crate::config;
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::{iommu, pinctrl};
use crate::fdt::Fdt;
use crate::mm::pmm;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct DisplayBlock {
    pub name: &'static str,
    pub mmio: Mmio,
    pub kind: DisplayKind,
    /// Additional `reg` regions: DSI `disp_cc_base`/`mdp_intf_base`, PHY
    /// `pll_base`/`gdsc_base`/`dyn_refresh_base`.
    pub extra: [Option<Mmio>; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DisplayKind {
    Mdss,
    DsiCtrl,
    DsiPhy,
    Panel,
}

#[derive(Clone, Copy)]
pub struct Framebuffer {
    pub base: usize,
    pub size: usize,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub format: u32,
}

#[derive(Clone, Copy)]
pub struct PanelInfo {
    pub width: u32,
    pub height: u32,
    pub max_brightness: u32,
    pub name: &'static str,
}

#[derive(Clone, Copy)]
pub struct PanelCmd {
    pub dtype: u8,
    pub last: bool,
    pub vc: u8,
    pub ack: bool,
    pub wait_ms: u16,
    pub off: u16,
    pub len: u16,
}

#[derive(Clone, Copy)]
pub struct PanelTiming {
    pub width: u32,
    pub height: u32,
    pub h_front_porch: u32,
    pub h_back_porch: u32,
    pub h_pulse_width: u32,
    pub h_sync_skew: u32,
    pub v_front_porch: u32,
    pub v_back_porch: u32,
    pub v_pulse_width: u32,
    pub fps: u32,
    pub bpp: u32,
    pub lanes: u8,
    pub phy_timing: [u8; 16],
    pub phy_timing_len: u8,
}

impl PanelTiming {
    const EMPTY: Self = Self {
        width: 0,
        height: 0,
        h_front_porch: 0,
        h_back_porch: 0,
        h_pulse_width: 0,
        h_sync_skew: 0,
        v_front_porch: 0,
        v_back_porch: 0,
        v_pulse_width: 0,
        fps: 0,
        bpp: 0,
        lanes: 0,
        phy_timing: [0; 16],
        phy_timing_len: 0,
    };
}

const MAX_CMDS: usize = 128;
const MAX_CMDBUF: usize = 4096;

pub struct PanelSequence {
    pub buf: [u8; MAX_CMDBUF],
    pub cmds: [PanelCmd; MAX_CMDS],
    pub n: usize,
    pub total: usize,
}

const EMPTY_CMD: PanelCmd = PanelCmd {
    dtype: 0,
    last: false,
    vc: 0,
    ack: false,
    wait_ms: 0,
    off: 0,
    len: 0,
};

static ON_SEQ: SpinLock<PanelSequence> = SpinLock::new(PanelSequence {
    buf: [0; MAX_CMDBUF],
    cmds: [EMPTY_CMD; MAX_CMDS],
    n: 0,
    total: 0,
});
static OFF_SEQ: SpinLock<PanelSequence> = SpinLock::new(PanelSequence {
    buf: [0; MAX_CMDBUF],
    cmds: [EMPTY_CMD; MAX_CMDS],
    n: 0,
    total: 0,
});

const MAX: usize = 8;
static BLOCKS: SpinLock<[Option<DisplayBlock>; MAX]> = SpinLock::new([None; MAX]);
static FB: SpinLock<Option<Framebuffer>> = SpinLock::new(None);
static PANEL: SpinLock<Option<&'static str>> = SpinLock::new(None);
static PANEL_INFO: SpinLock<Option<PanelInfo>> = SpinLock::new(None);
static PANEL_TIMING: SpinLock<Option<PanelTiming>> = SpinLock::new(None);
static DISPCC: SpinLock<Option<Mmio>> = SpinLock::new(None);
static POWERED: SpinLock<bool> = SpinLock::new(false);
static CMD_BUFFER: SpinLock<Option<(usize, usize)>> = SpinLock::new(None);
static BL_INVERTED: SpinLock<bool> = SpinLock::new(false);

/// Parse the Android/techpack panel command blob:
/// `[dtype, last, vc, ack, wait_lo, wait_hi, len, payload...]`.
fn parse_sequence(blob: &[u8], out: &mut PanelSequence) -> usize {
    out.n = 0;
    out.total = 0;
    let mut off = 0usize;
    while off + 7 <= blob.len() && out.n < MAX_CMDS {
        let plen = blob[off + 6] as usize;
        if off + 7 + plen > blob.len() || out.total + plen > MAX_CMDBUF {
            break;
        }
        let dst = out.total;
        out.buf[dst..dst + plen].copy_from_slice(&blob[off + 7..off + 7 + plen]);
        out.cmds[out.n] = PanelCmd {
            dtype: blob[off],
            last: blob[off + 1] != 0,
            vc: blob[off + 2],
            ack: blob[off + 3] != 0,
            wait_ms: u16::from_le_bytes([blob[off + 4], blob[off + 5]]),
            off: dst as u16,
            len: plen as u16,
        };
        out.n += 1;
        out.total += plen;
        off += 7 + plen;
    }
    out.n
}

fn parse_panel_sequences(fdt: &Fdt) {
    let mut on: Option<&'static [u8]> = None;
    let mut off: Option<&'static [u8]> = None;
    fdt.walk(|n| {
        if on.is_none() {
            on = n.prop("qcom,mdss-dsi-on-command");
        }
        if off.is_none() {
            off = n.prop("qcom,mdss-dsi-pre-off-command");
        }
        on.is_none() || off.is_none()
    });
    let mut on_seq = ON_SEQ.lock();
    if let Some(b) = on {
        parse_sequence(b, &mut on_seq);
    }
    drop(on_seq);
    let mut off_seq = OFF_SEQ.lock();
    if let Some(b) = off {
        parse_sequence(b, &mut off_seq);
    }
    drop(off_seq);
}

pub fn probe(fdt: &Fdt) -> usize {
    let mut blocks = [None; MAX];
    let mut n = 0usize;
    let mut panel = None;
    let mut pinfo = PanelInfo { width: 0, height: 0, max_brightness: 0, name: "" };
    let mut timing = PanelTiming::EMPTY;
    let mut timing_found = false;
    let mut dispcc = None;
    fdt.walk(|node| {
        if node.has_compatible("qcom,blair-dispcc") {
            if let Some((base, size)) = node.reg(0) {
                dispcc = Mmio::map(base as usize, size as usize);
            }
        }
        if let Some(w) = node.prop_u32("qcom,mdss-dsi-panel-width") {
            pinfo.width = w;
            if !timing_found {
                timing.width = w;
                timing.height = node.prop_u32("qcom,mdss-dsi-panel-height").unwrap_or(0);
                timing.h_front_porch =
                    node.prop_u32("qcom,mdss-dsi-h-front-porch").unwrap_or(0);
                timing.h_back_porch = node.prop_u32("qcom,mdss-dsi-h-back-porch").unwrap_or(0);
                timing.h_pulse_width =
                    node.prop_u32("qcom,mdss-dsi-h-pulse-width").unwrap_or(0);
                timing.h_sync_skew = node.prop_u32("qcom,mdss-dsi-h-sync-skew").unwrap_or(0);
                timing.v_front_porch =
                    node.prop_u32("qcom,mdss-dsi-v-front-porch").unwrap_or(0);
                timing.v_back_porch = node.prop_u32("qcom,mdss-dsi-v-back-porch").unwrap_or(0);
                timing.v_pulse_width =
                    node.prop_u32("qcom,mdss-dsi-v-pulse-width").unwrap_or(0);
                timing.fps = node.prop_u32("qcom,mdss-dsi-panel-framerate").unwrap_or(0);
                timing.bpp = node.prop_u32("qcom,mdss-dsi-bpp").unwrap_or(24);
                for lane in 0..4 {
                    let name = match lane {
                        0 => "qcom,mdss-dsi-lane-0-state",
                        1 => "qcom,mdss-dsi-lane-1-state",
                        2 => "qcom,mdss-dsi-lane-2-state",
                        _ => "qcom,mdss-dsi-lane-3-state",
                    };
                    if node.prop(name).is_some() {
                        timing.lanes += 1;
                    }
                }
                if let Some(p) = node.prop("qcom,mdss-dsi-panel-phy-timings") {
                    let n = p.len().min(timing.phy_timing.len());
                    timing.phy_timing[..n].copy_from_slice(&p[..n]);
                    timing.phy_timing_len = n as u8;
                }
                timing_found = true;
            }
        } else if pinfo.height == 0 {
            if let Some(h) = node.prop_u32("qcom,mdss-dsi-panel-height") {
                pinfo.height = h;
            }
        }
        if let Some(b) = node.prop_u32("qcom,mdss-brightness-max-level") {
            pinfo.max_brightness = b;
        }
        if node.prop("qcom,mdss-dsi-bl-inverted-dbv").is_some() {
            *BL_INVERTED.lock() = true;
        }
        if node.prop("qcom,mdss-dsi-panel-name").is_some() {
            pinfo.name = node.name;
            if pinfo.height == 0 {
                pinfo.height = node.prop_u32("qcom,mdss-dsi-panel-height").unwrap_or(0);
            }
        }
        // simple-framebuffer (if present in DT/bootloader)
        if node.has_compatible("simple-framebuffer") {
            if let Some((base, size)) = node.reg(0) {
                let w = node.prop_u32("width").unwrap_or(0);
                let h = node.prop_u32("height").unwrap_or(0);
                let stride = node.prop_u32("stride").unwrap_or(w * 4);
                let format = node.prop_u32("format").unwrap_or(0);
                *FB.lock() = Some(Framebuffer {
                    base: base as usize,
                    size: size as usize,
                    width: w,
                    height: h,
                    stride,
                    format,
                });
            }
        }
        if n >= MAX {
            return false;
        }
        let kind = if node.has_compatible("qcom,sde-kms") || node.has_compatible("qcom,mdss_mdp") {
            DisplayKind::Mdss
        } else if node.has_compatible("qcom,dsi-ctrl-hw-v2.4") {
            DisplayKind::DsiCtrl
        } else if node.has_compatible("qcom,dsi-phy-v3.0")
            || node.has_compatible("qcom,dsi-phy-v4.0")
            || node.has_compatible("qcom,dsi-phy-v4.1")
        {
            DisplayKind::DsiPhy
        } else if node.has_compatible("qcom,mdss-dsi-panel") || node.parent == "dsi_panel" {
            DisplayKind::Panel
        } else {
            return true;
        };
        if let Some((base, size)) = node.reg(0) {
            if let Some(mmio) = Mmio::map(base as usize, size as usize) {
                if kind == DisplayKind::Panel {
                    panel = Some(node.name);
                }
                let mut extra = [None; 3];
                for (i, slot) in extra.iter_mut().enumerate() {
                    if let Some((b, s)) = node.reg(i + 1) {
                        *slot = Mmio::map(b as usize, s as usize);
                    }
                }
                blocks[n] = Some(DisplayBlock {
                    name: node.name,
                    mmio,
                    kind,
                    extra,
                });
                n += 1;
            }
        }
        true
    });
    if n != 0 {
        crate::kprintln!("display: {} blocks{}", n, if FB.lock().is_some() { ", simplefb" } else { "" });
    }
    *BLOCKS.lock() = blocks;
    *PANEL.lock() = panel;
    *PANEL_INFO.lock() = Some(pinfo);
    *PANEL_TIMING.lock() = if timing_found { Some(timing) } else { None };
    *DISPCC.lock() = dispcc;
    parse_panel_sequences(fdt);
    if let Some(t) = *PANEL_TIMING.lock() {
        crate::kprintln!(
            "display: timing {}x{} {} Hz {} bpp {} lanes hfp {} hbp {} hpw {} vfp {} vbp {} vpw {}",
            t.width,
            t.height,
            t.fps,
            t.bpp,
            t.lanes,
            t.h_front_porch,
            t.h_back_porch,
            t.h_pulse_width,
            t.v_front_porch,
            t.v_back_porch,
            t.v_pulse_width
        );
    }
    let (on_n, on_bytes) = {
        let s = ON_SEQ.lock();
        (s.n, s.total)
    };
    let off_n = OFF_SEQ.lock().n;
    if on_n != 0 {
        crate::kprintln!(
            "display: panel on-sequence {} cmds / {} bytes, off {} cmds",
            on_n,
            on_bytes,
            off_n
        );
    }
    n
}

pub fn panel_on_commands() -> usize {
    ON_SEQ.lock().n
}

pub fn panel_off_commands() -> usize {
    OFF_SEQ.lock().n
}

/// Return metadata for one parsed panel command.
pub fn panel_on_command(index: usize) -> Option<PanelCmd> {
    let s = ON_SEQ.lock();
    if index >= s.n {
        return None;
    }
    Some(s.cmds[index])
}

pub fn panel_on_payload(cmd: &PanelCmd) -> [u8; 256] {
    let mut out = [0u8; 256];
    let s = ON_SEQ.lock();
    let n = (cmd.len as usize).min(out.len());
    out[..n].copy_from_slice(&s.buf[cmd.off as usize..cmd.off as usize + n]);
    out
}

pub fn panel_off_command(index: usize) -> Option<PanelCmd> {
    let s = OFF_SEQ.lock();
    if index >= s.n {
        return None;
    }
    Some(s.cmds[index])
}

pub fn panel_off_payload(cmd: &PanelCmd) -> [u8; 256] {
    let mut out = [0u8; 256];
    let s = OFF_SEQ.lock();
    let n = (cmd.len as usize).min(out.len());
    out[..n].copy_from_slice(&s.buf[cmd.off as usize..cmd.off as usize + n]);
    out
}

/// DSI host revision (diagnostic).
pub fn dsi_host_revision() -> Option<u32> {
    BLOCKS
        .lock()
        .iter()
        .flatten()
        .find(|b| b.kind == DisplayKind::DsiCtrl)
        .map(|b| b.mmio.r32(0))
}

/// Enable MDSS dispcc branches, MDSS GDSC, deassert the display reset and
/// power the panel AVDD rail. The bootloader's DSI/SDE state is preserved.
pub fn power_on() -> bool {
    let Some(cc) = *DISPCC.lock() else {
        return false;
    };
    // dispcc-holi branches: AHB, MDP, BYTE0, PCLK0, ESC0, VSYNC, ROT.
    for reg in [0x104c, 0x1010, 0x102c, 0x100c, 0x1034, 0x1028, 0x1018, 0x2004] {
        cc.set_bits(reg, 1);
    }
    // MDSS core GDSC: SW_COLLAPSE=0, poll PWR_ON.
    if let Some(gdsc) = Mmio::map(0x5f01_0004, 0x1000) {
        let v = gdsc.r32(0);
        gdsc.w32(0, v & !1);
        for _ in 0..10_000 {
            if gdsc.r32(0) & (1 << 31) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
    // MDSS core reset deassert, then panel AVDD GPIO47.
    cc.w32(0x1000, 0);
    pinctrl::gpio_out(47, true);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
    *POWERED.lock() = true;
    true
}

pub fn powered() -> bool {
    *POWERED.lock()
}

/// Allocate the 4 KiB DSI command buffer and map it into the display SMMU.
/// Returns `(physical, IOVA)`. The buffer is not used by the DSI host yet.
pub fn alloc_cmd_buffer() -> Option<(usize, usize)> {
    if let Some(v) = *CMD_BUFFER.lock() {
        return Some(v);
    }
    let pa = pmm::alloc_page()?;
    let iova = match iommu::map_display_buffer(pa) {
        Some(v) => v,
        None => {
            crate::kprintln!("display: command buffer SMMU mapping unavailable");
            pmm::free_page(pa);
            return None;
        }
    };
    *CMD_BUFFER.lock() = Some((pa, iova));
    Some((pa, iova))
}

pub fn cmd_buffer() -> Option<(usize, usize)> {
    *CMD_BUFFER.lock()
}

pub fn panel_info() -> Option<PanelInfo> {
    *PANEL_INFO.lock()
}

pub fn panel_timing() -> Option<PanelTiming> {
    *PANEL_TIMING.lock()
}

/// `qcom,mdss-dsi-bl-inverted-dbv`: the DCS brightness value is byte-swapped.
pub fn bl_inverted() -> bool {
    *BL_INVERTED.lock()
}

fn block(kind: DisplayKind) -> Option<DisplayBlock> {
    BLOCKS
        .lock()
        .iter()
        .flatten()
        .copied()
        .find(|b| b.kind == kind)
}

pub fn dsi_ctrl_block() -> Option<DisplayBlock> {
    block(DisplayKind::DsiCtrl)
}

pub fn dsi_phy_block() -> Option<DisplayBlock> {
    block(DisplayKind::DsiPhy)
}

/// PLL register window from the PHY node (`reg-names = "pll_base"`).
pub fn dsi_phy_pll() -> Option<Mmio> {
    block(DisplayKind::DsiPhy)?.extra[0]
}

pub fn dispcc_present() -> bool {
    DISPCC.lock().is_some()
}

/// DSI PHY revision register (diagnostic; the stock PHY is v4.1 on veux).
pub fn dsi_phy_revision() -> Option<u32> {
    BLOCKS
        .lock()
        .iter()
        .flatten()
        .find(|b| b.kind == DisplayKind::DsiPhy)
        .map(|b| b.mmio.r32(0))
}

pub fn count() -> usize {
    BLOCKS.lock().iter().filter(|b| b.is_some()).count()
}

pub fn framebuffer() -> Option<Framebuffer> {
    *FB.lock()
}

pub fn panel_name() -> Option<&'static str> {
    *PANEL.lock()
}

/// Read the MDSS version if the block is found.
pub fn mdss_version() -> Option<u32> {
    BLOCKS
        .lock()
        .iter()
        .flatten()
        .find(|b| b.kind == DisplayKind::Mdss)
        .map(|b| b.mmio.r32(0))
}

/// Live configuration of one SDE source pipe (SSPP).
///
/// The bootloader leaves continuous splash enabled, so MDSS keeps scanning a
/// buffer. Its SSPP registers are the ground truth for the buffer the panel is
/// actually showing: base address, stride, size and pixel format. fbcon uses
/// them instead of guessing (a wrong stride turns text into diagonal stripes).
#[derive(Clone, Copy, Default)]
pub struct SplashPipe {
    /// MDSS register window (so callers can re-map it for writes).
    pub mdss_base: usize,
    pub mdss_size: usize,
    /// SSPP offset inside the MDSS window (from `qcom,sde-sspp-off`).
    pub offset: usize,
    /// `SSPP_SRC0_ADDR` — address of the scanned frame.
    pub base: usize,
    /// `SSPP_SRC_YSTRIDE0[15:0]` — line pitch in bytes.
    pub stride: u32,
    /// `SSPP_SRC_SIZE` — fetched width/height.
    pub src_w: u32,
    pub src_h: u32,
    /// `SSPP_SRC_XY` — top-left of the fetched rectangle (in source pixels).
    pub src_x: u32,
    pub src_y: u32,
    /// `SSPP_OUT_SIZE` — destination size on the mixer.
    pub dst_w: u32,
    pub dst_h: u32,
    /// `SSPP_OUT_XY` — top-left of the destination rectangle (panel pixels).
    pub dst_x: u32,
    pub dst_y: u32,
    /// `SSPP_SRC_FORMAT`.
    pub format: u32,
    /// `SSPP_SRC_UNPACK_PATTERN`.
    pub unpack: u32,
    /// `SSPP_SRC_OP_MODE`.
    pub op_mode: u32,
}

// SSPP register offsets (see the stock `sde_hw_sspp.c`).
const SSPP_SRC_SIZE: usize = 0x00;
const SSPP_SRC_XY: usize = 0x08;
const SSPP_OUT_SIZE: usize = 0x0c;
const SSPP_OUT_XY: usize = 0x10;
const SSPP_SRC0_ADDR: usize = 0x14;
const SSPP_SRC_YSTRIDE0: usize = 0x24;
const SSPP_SRC_FORMAT: usize = 0x30;
const SSPP_SRC_UNPACK_PATTERN: usize = 0x34;
const SSPP_SRC_OP_MODE: usize = 0x38;

impl SplashPipe {
    /// Bits per pixel. `SSPP_SRC_FORMAT[10:9]` stores `bytes_per_pixel - 1`.
    pub fn bpp(&self) -> u32 {
        (((self.format >> 9) & 0x3) + 1) * 8
    }

    /// Frame format field: zero is linear; UBWC/other compression is not.
    ///
    /// In `SSPP_SRC_FORMAT` the `FRAME_FORMAT` field is `[17:16]`; bits `[31:30]`
    /// are the tile/UBWC-mode bits. Either being non-zero means the buffer is
    /// not plain linear, so the CPU cannot simply write pixels into it.
    pub fn linear(&self) -> bool {
        ((self.format >> 16) & 0x3) == 0 && ((self.format >> 30) & 0x3) == 0
    }

    /// `SRCC3_EN`: the third channel is blended as alpha instead of ignored.
    pub fn alpha_enabled(&self) -> bool {
        self.format & (1 << 8) != 0
    }

    /// Byte position of the alpha channel (`SSPP_SRC_UNPACK_PATTERN` maps each
    /// source channel to one of the four bytes).
    pub fn alpha_byte(&self) -> u32 {
        for ch in 0..4 {
            if (self.unpack >> (8 * ch)) & 0x3 == 3 {
                return ch;
            }
        }
        3
    }

    /// A pipe that is actually fetching a buffer.
    pub fn active(&self) -> bool {
        self.base != 0 && self.stride != 0 && self.src_w != 0 && self.src_h != 0
    }
}

fn be_cells(data: &[u8], out: &mut [usize]) -> usize {
    let mut n = 0usize;
    while (n + 1) * 4 <= data.len() && n < out.len() {
        let b = &data[n * 4..n * 4 + 4];
        out[n] = u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize;
        n += 1;
    }
    n
}

/// Decode the SDE source pipes the bootloader left running and return the one
/// that scans the splash region. Requires only the FDT; it maps the MDSS
/// window itself so it can be called from fbcon before the driver probe.
pub fn detect_splash(fdt: &Fdt) -> Option<SplashPipe> {
    let mut mdss: Option<(usize, usize)> = None;
    let mut offs = [0usize; 4];
    let mut noffs = 0usize;
    let mut splash: Option<(usize, usize)> = None;
    fdt.walk(|n| {
        if n.has_compatible("qcom,sde-kms") || n.has_compatible("qcom,mdss_mdp") {
            if let Some((b, s)) = n.reg(0) {
                if b != 0 && s != 0 {
                    mdss = Some((b as usize, s as usize));
                }
            }
            if let Some(p) = n.prop("qcom,sde-sspp-off") {
                noffs = be_cells(p, &mut offs);
            }
        }
        if n.parent == "reserved-memory" && n.name.contains("splash") {
            if let Some((b, s)) = n.reg(0) {
                splash = Some((b as usize, (b + s) as usize));
            }
        }
        true
    });
    let (mmio_base, mmio_size) = mdss?;
    if noffs == 0 {
        return None;
    }
    let need = offs[..noffs]
        .iter()
        .map(|o| o + SSPP_SRC_OP_MODE + 4)
        .max()?
        .min(mmio_size);
    let mmio = Mmio::map(mmio_base, need)?;

    let mut best: Option<SplashPipe> = None;
    for &off in &offs[..noffs] {
        let size = mmio.r32(off + SSPP_SRC_SIZE);
        let xyc = mmio.r32(off + SSPP_SRC_XY);
        let out = mmio.r32(off + SSPP_OUT_SIZE);
        let outxy = mmio.r32(off + SSPP_OUT_XY);
        let p = SplashPipe {
            mdss_base: mmio_base,
            mdss_size: mmio_size,
            offset: off,
            base: mmio.r32(off + SSPP_SRC0_ADDR) as usize,
            stride: mmio.r32(off + SSPP_SRC_YSTRIDE0) & 0xffff,
            src_w: size & 0xffff,
            src_h: size >> 16,
            src_x: xyc & 0xffff,
            src_y: xyc >> 16,
            dst_w: out & 0xffff,
            dst_h: out >> 16,
            dst_x: outxy & 0xffff,
            dst_y: outxy >> 16,
            format: mmio.r32(off + SSPP_SRC_FORMAT),
            unpack: mmio.r32(off + SSPP_SRC_UNPACK_PATTERN),
            op_mode: mmio.r32(off + SSPP_SRC_OP_MODE),
        };
        // Only the full-screen pipe is the splash scanout. Service or
        // uninitialized SSPP channels (cursor, overlay, writeback) can report a
        // plausible but unrelated base/stride/bpp; selecting one makes fbcon
        // overwrite the wrong buffer and the panel shows colored "snow".
        let fullscreen = p.src_w == config::FB_DEFAULT_WIDTH
            && p.src_h == config::FB_DEFAULT_HEIGHT
            && p.bpp() == 32
            && p.stride >= p.src_w * 4;
        if !p.active() || !p.linear() || !fullscreen || !pmm::in_ram(p.base) {
            continue;
        }
        // Prefer the pipe that reads the splash region, then the largest one.
        let in_splash = |q: &SplashPipe| {
            splash.map(|(s, e)| q.base >= s && q.base < e).unwrap_or(false)
        };
        let better = match best {
            None => true,
            Some(b) => {
                let (bp, pp) = (in_splash(&b), in_splash(&p));
                if bp != pp {
                    pp
                } else {
                    p.src_w * p.src_h > b.src_w * b.src_h
                }
            }
        };
        if better {
            best = Some(p);
        }
    }
    best
}

/// The 32-bit word that is opaque black for the pipe's current format.
///
/// The bootloader leaves `SRCC3_EN` set (see `alpha_enabled`), so the pixel's
/// alpha byte is blended. `SSPP_SRC_FORMAT` is double-buffered and only latches
/// on a CTL flush/commit that we do not control, so writing the register has no
/// effect on the running pipe. Instead we write pixels whose alpha byte is
/// already `0xFF`. `detect_splash` decodes the real byte position from
/// `SSPP_SRC_UNPACK_PATTERN` (for the live ARGB8888 pipe this is byte 3).
pub fn opaque_black(pipe: Option<SplashPipe>) -> u32 {
    match pipe {
        Some(p) if p.bpp() == 32 && p.alpha_enabled() => 0xffu32 << (p.alpha_byte() * 8),
        // Alpha disabled: the value is plain black in every byte order.
        _ => 0,
    }
}

/// White is opaque for any alpha-byte position, so it is always safe.
pub const OPAQUE_WHITE: u32 = 0xffff_ffff;
