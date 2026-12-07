//! Display: MDSS/SDE, DSI controller/PHY, panel и simple-framebuffer.
//!
//! Полный DRM/KMS для veux требует SMMU, clocks, regulators и panel-таблиц.
//! Здесь регистрируются блоки и, если загрузчик оставил simple-framebuffer,
//! отдаётся готовый кадровый буфер — это позволяет вывести изображение без
//! полноценного MDSS-драйвера.
use crate::drivers::mmio::Mmio;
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

const MAX: usize = 8;
static BLOCKS: SpinLock<[Option<DisplayBlock>; MAX]> = SpinLock::new([None; MAX]);
static FB: SpinLock<Option<Framebuffer>> = SpinLock::new(None);
static PANEL: SpinLock<Option<&'static str>> = SpinLock::new(None);

pub fn probe(fdt: &Fdt) -> usize {
    let mut blocks = [None; MAX];
    let mut n = 0usize;
    let mut panel = None;
    fdt.walk(|node| {
        // simple-framebuffer (если есть в DT/загрузчике)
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
    n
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

/// Прочитать версию MDSS, если блок найден.
pub fn mdss_version() -> Option<u32> {
    BLOCKS
        .lock()
        .iter()
        .flatten()
        .find(|b| b.kind == DisplayKind::Mdss)
        .map(|b| b.mmio.r32(0))
}
