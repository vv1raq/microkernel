//! Display: MDSS/SDE, DSI controller/PHY, panel and simple-framebuffer.
//!
//! The bootloader leaves MDSS/DSI running in continuous-splash mode, so the
//! framebuffer console can draw immediately. This module registers the blocks,
//! enables the dispcc branches/GDSC/reset and panel AVDD, and reports the MDSS
//! and DSI PHY revisions. A full modeset/SDE pipe is still a separate port.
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
static DISPCC: SpinLock<Option<Mmio>> = SpinLock::new(None);
static POWERED: SpinLock<bool> = SpinLock::new(false);
static CMD_BUFFER: SpinLock<Option<(usize, usize)>> = SpinLock::new(None);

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
    let mut dispcc = None;
    fdt.walk(|node| {
        if node.has_compatible("qcom,blair-dispcc") {
            if let Some((base, size)) = node.reg(0) {
                dispcc = Mmio::map(base as usize, size as usize);
            }
        }
        if let Some(w) = node.prop_u32("qcom,mdss-dsi-panel-width") {
            pinfo.width = w;
        }
        if let Some(h) = node.prop_u32("qcom,mdss-dsi-panel-height") {
            pinfo.height = h;
        }
        if let Some(b) = node.prop_u32("qcom,mdss-brightness-max-level") {
            pinfo.max_brightness = b;
        }
        if node.prop("qcom,mdss-dsi-panel-name").is_some() {
            pinfo.name = node.name;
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
        } else if node.has_compatible("qcom,dsi-phy-v4.1") {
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
                blocks[n] = Some(DisplayBlock { name: node.name, mmio, kind });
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
    *DISPCC.lock() = dispcc;
    parse_panel_sequences(fdt);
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

pub fn panel_on_payload(cmd: &PanelCmd) -> [u8; 64] {
    let mut out = [0u8; 64];
    let s = ON_SEQ.lock();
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
