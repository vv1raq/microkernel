//! Display: MDSS/SDE, DSI controller/PHY, panel and simple-framebuffer.
//!
//! The bootloader leaves MDSS/DSI running in continuous-splash mode, so the
//! framebuffer console can draw immediately. This module registers the blocks,
//! enables the dispcc branches/GDSC/reset and panel AVDD, and reports the MDSS
//! and DSI PHY revisions. A full modeset/SDE pipe is still a separate port.
use crate::drivers::mmio::Mmio;
use crate::drivers::qcom::pinctrl;
use crate::fdt::Fdt;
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

const MAX: usize = 8;
static BLOCKS: SpinLock<[Option<DisplayBlock>; MAX]> = SpinLock::new([None; MAX]);
static FB: SpinLock<Option<Framebuffer>> = SpinLock::new(None);
static PANEL: SpinLock<Option<&'static str>> = SpinLock::new(None);
static PANEL_INFO: SpinLock<Option<PanelInfo>> = SpinLock::new(None);
static DISPCC: SpinLock<Option<Mmio>> = SpinLock::new(None);
static POWERED: SpinLock<bool> = SpinLock::new(false);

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
    n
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
