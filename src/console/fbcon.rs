//! Framebuffer console.
//!
//! On a real device UART is often unavailable. The Android/Qualcomm bootloader
//! leaves continuous splash enabled and a `splash_region` reserved-memory
//! region: MDSS keeps scanning that buffer. We write text (8x16 font) into it,
//! so the log, panic and shell output are visible on screen.
//!
//! Buffer sources in priority order:
//! 1. a live Qualcomm splash pipe that matches the reserved splash region;
//! 2. a reserved-memory node with `splash` in its name;
//! 3. a supported `simple-framebuffer` node;
//! 4. a bootarg `fbcon=WxH-BPP@HEX[,STRIDE]` override.
//!
//! Writes go to identity-mapped RAM (splash is not no-map); after each
//! glyph/scroll the D-cache is cleaned, otherwise MDSS would read stale pixels.
use super::font8x16::{FONT, FONT_H, FONT_W};
use crate::arch::aarch64::cache;
use crate::config;
use crate::fdt::Fdt;
use crate::mm::mmu;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
struct Fb {
    enabled: bool,
    /// Whether the D-cache must be cleaned (Normal WB mapping).
    cached: bool,
    base: usize,
    width: u32,
    height: u32,
    stride: u32,
    bpp: u32,
    /// Foreground and background pixel values, including alpha where required.
    fg: u32,
    bg: u32,
    cols: u32,
    rows: u32,
    cx: u32,
    cy: u32,
}

const OFF: Fb = Fb {
    enabled: false,
    cached: false,
    base: 0,
    width: 0,
    height: 0,
    stride: 0,
    bpp: 0,
    fg: 0,
    bg: 0,
    cols: 0,
    rows: 0,
    cx: 0,
    cy: 0,
};

static FB: SpinLock<Fb> = SpinLock::new(OFF);

fn align_up(v: u32, a: u32) -> Option<u32> {
    v.checked_add(a - 1).map(|v| v & !(a - 1))
}

/// Drain the CPU write buffer. Normal NC memory needs no cache clean, but the
/// buffered stores must reach the point of coherency before MDSS fetches the
/// next frame. `dsb sy` covers both store and system visibility.
#[inline(always)]
fn flush_wc() {
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Parse `fbcon=WxH-BPP@HEX[,STRIDE]` / `fbcon=off`.
fn parse_bootarg(args: Option<&str>) -> Option<(u32, u32, u32, usize, Option<u32>, bool)> {
    let args = args?;
    let pos = args.find("fbcon=")?;
    let s = &args[pos + 6..];
    let end = s.find([' ', '\0']).unwrap_or(s.len());
    let s = &s[..end];
    if s == "off" {
        return Some((0, 0, 0, 0, None, true));
    }
    let (dims, addr_part) = s.split_once('@')?;
    let (wh, bpp_s) = dims.split_once('-')?;
    let (w_s, h_s) = wh.split_once('x')?;
    let (addr_s, stride_s) = addr_part.split_once(',').map_or((addr_part, None), |(a, s)| (a, Some(s)));
    let w = w_s.parse().ok()?;
    let h = h_s.parse().ok()?;
    let bpp = bpp_s.parse().ok()?;
    let addr = usize::from_str_radix(addr_s.trim_start_matches("0x"), 16).ok()?;
    let stride = stride_s.and_then(|s| s.parse().ok());
    Some((w, h, bpp, addr, stride, false))
}

fn panel_dims(fdt: &Fdt) -> (u32, u32) {
    let mut w = 0u32;
    let mut h = 0u32;
    fdt.walk(|n| {
        if w == 0 {
            w = n.prop_u32("qcom,mdss-dsi-panel-width").unwrap_or(0);
        }
        if h == 0 {
            h = n.prop_u32("qcom,mdss-dsi-panel-height").unwrap_or(0);
        }
        true
    });
    (w, h)
}

/// Initialize the framebuffer console. Returns `true` if a screen is available.
pub fn init(fdt: Option<&Fdt>) -> bool {
    let Some(fdt) = fdt else {
        return false;
    };
    let user = parse_bootarg(fdt.bootargs());
    if let Some((_, _, _, _, _, true)) = user {
        return false; // fbcon=off
    }

    // Make the registered boot framebuffer Normal NC during screen init even
    // when the live splash pipe wins the selection below: a leftover cacheable
    // alias of these pages would violate the ARMv8 mismatched-attribute rule
    // once EL0 maps them NC. The later path redoes this for the chosen buffer.
    if let Some(f) = crate::fb::info() {
        let _ = mmu::remap_normal_nc(f.pa, f.size);
    }

    #[derive(Clone, Copy)]
    struct SimpleFb {
        base: usize,
        size: usize,
        width: u32,
        height: u32,
        stride: u32,
        bpp: u32,
        fg: u32,
    }
    // The framebuffer registrar already validated and normalized the
    // `simple-framebuffer` node. Use exactly that region here so fbcon and the
    // EL0 capability cannot disagree about what may be mapped Normal NC.
    let simple = crate::fb::info().map(|f| SimpleFb {
        base: f.pa,
        size: f.size,
        width: f.width,
        height: f.height,
        stride: f.stride,
        bpp: f.format.bpp().unwrap_or(0),
        fg: f.format.default_fg(),
    });
    let mut splash: Option<(usize, usize)> = None;
    let mut has_mdss = false;
    fdt.walk(|n| {
        if n.has_compatible("qcom,sde-kms") || n.has_compatible("qcom,mdss_mdp") {
            has_mdss = true;
        }
        if n.parent == "reserved-memory" && n.name.contains("splash") {
            if let Some((base, size)) = n.reg(0) {
                if base != 0 && size != 0 {
                    splash = Some((base as usize, size as usize));
                }
            }
        }
        true
    });

    let (mut w, mut h, mut bpp, mut base, mut size, mut stride_override) =
        (0u32, 0u32, 32u32, 0usize, 0usize, None);
    let mut fg_override = None;
    // Non-zero when the chosen buffer is exactly the registered framebuffer:
    // the whole `reg` range is then remapped Normal NC, not just the visible
    // rows (the bootloader may still scan padding at the bottom).
    let mut remap_region = 0usize;
    // Ground truth: the DT splash region is the buffer the bootloader really
    // scanned — the early stage squares at 0x8520_0000 prove it. The live SSPP
    // is trusted only when it agrees with that proven base and pitch; on this
    // device it sometimes reports a different address (or another SSPP channel)
    // and writing there leaves the panel full of fine colored "snow".
    let proven_base = splash.map(|(b, _)| b).unwrap_or(config::FB_FALLBACK_BASE);
    let proven_stride = config::FB_DEFAULT_WIDTH * config::FB_DEFAULT_BPP / 8;
    let pipe = crate::drivers::qcom::display::detect_splash(fdt).filter(|p| {
        (16..=32).contains(&p.bpp()) && p.base == proven_base && p.stride >= proven_stride
    });
    if let Some(p) = pipe {
        base = p.base;
        w = p.src_w;
        h = p.src_h;
        bpp = p.bpp();
        stride_override = Some(p.stride);
        size = usize::MAX / 2;
    } else if let Some((b, s)) = splash {
        // veux: the bootloader's `simple-framebuffer` (when present) can carry
        // a different stride than the buffer SDE actually scans. The splash
        // calibration proved 1080x2400x32 with a 4320-byte stride.
        base = b;
        size = s;
        w = config::FB_DEFAULT_WIDTH;
        h = config::FB_DEFAULT_HEIGHT;
        bpp = config::FB_DEFAULT_BPP;
        stride_override = Some(proven_stride);
    } else if let Some(simple) = simple {
        base = simple.base;
        size = simple.size;
        w = simple.width;
        h = simple.height;
        bpp = simple.bpp;
        fg_override = Some(simple.fg);
        stride_override = if simple.stride != 0 {
            Some(simple.stride)
        } else {
            None
        };
        remap_region = simple.size;
    } else if let Some((uw, uh, ubpp, uaddr, ustride, _)) = user {
        w = uw;
        h = uh;
        bpp = ubpp;
        base = uaddr;
        fg_override = None;
        stride_override = ustride;
        size = usize::MAX / 2;
    }

    if let Some((uw, uh, ubpp, uaddr, ustride, _)) = user {
        // Bootarg override takes priority over auto-detection.
        if uaddr != 0 {
            w = uw;
            h = uh;
            bpp = ubpp;
            base = uaddr;
            stride_override = ustride;
            // A bootarg override no longer describes the registered region.
            remap_region = 0;
            if size == 0 {
                size = usize::MAX / 2;
            }
        }
    }

    if base == 0 && has_mdss {
        // veux: the bootloader keeps continuous splash at 0x8520_0000 even
        // when the boot DTB does not expose a `splash_region` node. The diag
        // marker has proven that this buffer is on-screen.
        base = config::FB_FALLBACK_BASE;
        size = config::FB_FALLBACK_SIZE;
        w = config::FB_DEFAULT_WIDTH;
        h = config::FB_DEFAULT_HEIGHT;
        bpp = config::FB_DEFAULT_BPP;
        stride_override = Some(w * bpp / 8);
        crate::kprintln!(
            "fbcon: using veux splash fallback {:#x} ({}x{})",
            base,
            w,
            h
        );
    }
    if base == 0 {
        return false;
    }
    // On Qualcomm a splash region exists, but the panel props in the DTB may
    // be missing — fall back to the veux default dimensions.
    if w == 0 {
        w = config::FB_DEFAULT_WIDTH;
    }
    if h == 0 {
        h = config::FB_DEFAULT_HEIGHT;
    }
    if w < FONT_W as u32 || h < FONT_H as u32 || !matches!(bpp, 16 | 24 | 32) {
        return false;
    }

    let Some(row_bytes) = w.checked_mul(bpp / 8) else {
        return false;
    };
    let mut stride = stride_override.unwrap_or(row_bytes);
    if stride < row_bytes {
        stride = row_bytes;
    }
    let Some(mut need) = (stride as usize).checked_mul(h as usize) else {
        return false;
    };
    if size != usize::MAX / 2 && need > size {
        if stride_override.is_some() {
            return false;
        }
        // The bootloader may have used an aligned stride.
        let Some(aligned) = align_up(row_bytes, 128) else {
            return false;
        };
        let Some(aligned_need) = (aligned as usize).checked_mul(h as usize) else {
            return false;
        };
        if aligned_need <= size {
            stride = aligned;
            need = aligned_need;
        } else {
            return false;
        }
    }

    // MDSS is a non-coherent DMA master: it reads DRAM, so a Normal WB mapping
    // only works if every dirty line is cleaned, and a Device-nGnRnE mapping
    // rejects the unaligned/vector stores that memcpy/byte fills emit (the
    // panel then shows garbage). Map the whole framebuffer Normal NC so stores
    // reach DRAM in order and unaligned access stays legal. For the registered
    // `simple-framebuffer` use its full `reg` range, which also cleans and
    // invalidates any dirty cache lines the bootloader left behind.
    let remap_len = if remap_region != 0 {
        remap_region
    } else {
        need.max(0x1000)
    };
    if mmu::remap_normal_nc(base, remap_len).is_err() {
        return false;
    }
    // Keep explicit D-cache cleaning as well. On hardware the NC remap alone
    // did not remove the snow, which means the old WB mapping was still in
    // effect for some writes; cleaning covers that case and is harmless (a
    // no-op) when the mapping really is Non-Cacheable.
    let cached = true;

    let mut fb = Fb {
        enabled: true,
        cached,
        base,
        width: w,
        height: h,
        stride,
        bpp,
        fg: fg_override.unwrap_or(match bpp {
            32 => 0xff00_00ff,
            24 => 0x00ff_ffff,
            _ => 0xffff,
        }),
        bg: if bpp == 32 { 0xffff_ffff } else { 0 },
        cols: w / FONT_W as u32,
        rows: h / FONT_H as u32,
        cx: 0,
        cy: 0,
    };
    // The SDE path renders large dark areas as fine "snow" while saturated
    // colours come out clean. Use a white background with blue text for its
    // 32-bit splash path; simple-framebuffer uses the foreground encoding for
    // its declared channel order.
    // Clear the screen.
    clear_fb(&fb);
    fb.cy = 0;
    fb.cx = 0;
    *FB.lock() = fb;
    // Screen-visible proof of the detection result (row y=300):
    // yellow = live SSPP agrees with the proven splash base/pitch, red = using
    // the DT splash region / veux fallback instead.
    crate::diag_stage_abs(20, if pipe.is_some() { 0x00ff_ff00 } else { 0x00ff_0000 });
    if let Some(p) = pipe {
        crate::kprintln!(
            "fbcon: sde pipe +{:#x} base {:#x} {}x{} stride {} bpp {} format {:#x} unpack {:#x} op {:#x} alpha {}",
            p.offset,
            p.base,
            p.src_w,
            p.src_h,
            p.stride,
            p.bpp(),
            p.format,
            p.unpack,
            p.op_mode,
            p.alpha_enabled()
        );
    }
    true
}

fn draw_pixel(fb: &Fb, x: u32, y: u32, on: bool) {
    if x >= fb.width || y >= fb.height {
        return;
    }
    let off = y as usize * fb.stride as usize + x as usize * (fb.bpp as usize / 8);
    let addr = fb.base + off;
    unsafe {
        match fb.bpp {
            32 => core::ptr::write_unaligned(
                addr as *mut u32,
                if on { fb.fg } else { fb.bg },
            ),
            24 => {
                let c = if on { 0xffu32 } else { 0 };
                core::ptr::write_unaligned(addr as *mut u8, c as u8);
                core::ptr::write_unaligned((addr + 1) as *mut u8, c as u8);
                core::ptr::write_unaligned((addr + 2) as *mut u8, c as u8);
            }
            _ => core::ptr::write_unaligned(addr as *mut u16, if on { 0xffff } else { 0 }),
        }
    }
}

fn clean_rect(fb: &Fb, x0: u32, y0: u32, w: u32, h: u32) {
    if !fb.cached {
        return;
    }
    let start = fb.base + y0 as usize * fb.stride as usize + x0 as usize * (fb.bpp as usize / 8);
    let end = start + (h.saturating_sub(1)) as usize * fb.stride as usize + w as usize * (fb.bpp as usize / 8);
    cache::clean_inval_dcache_range(start, end);
}

/// Fill `len` bytes at `addr` with the background colour.
fn fill_bg(fb: &Fb, addr: usize, len: usize) {
    if fb.bpp == 32 && fb.bg != 0 {
        let p = addr as *mut u32;
        for i in 0..len / 4 {
            unsafe { core::ptr::write_volatile(p.add(i), fb.bg) };
        }
    } else {
        unsafe { core::ptr::write_bytes(addr as *mut u8, 0, len) };
    }
    flush_wc();
}

fn clear_fb(fb: &Fb) {
    fill_bg(fb, fb.base, fb.stride as usize * fb.height as usize);
    if fb.cached {
        cache::clean_inval_dcache_range(fb.base, fb.base + fb.stride as usize * fb.height as usize);
    }
}

fn scroll(g: &mut Fb) {
    let row = g.stride as usize * FONT_H;
    let total = g.stride as usize * g.height as usize;
    unsafe {
        core::ptr::copy(fb_ptr(g.base + row), g.base as *mut u8, total - row);
    }
    fill_bg(g, g.base + total - row, row);
    if g.cached {
        cache::clean_inval_dcache_range(g.base, g.base + total);
    }
    flush_wc();
    g.cy = g.rows.saturating_sub(1);
}

fn fb_ptr(p: usize) -> *const u8 {
    p as *const u8
}

fn putc(g: &mut Fb, c: u8) {
    match c {
        b'\n' => {
            g.cx = 0;
            g.cy += 1;
        }
        b'\r' => g.cx = 0,
        b'\t' => {
            g.cx = (g.cx + 4) & !3;
        }
        0x08 => {
            if g.cx > 0 {
                g.cx -= 1;
            }
            draw_glyph(g, b' ');
        }
        b'\0' => {}
        _ => draw_glyph(g, c),
    }
    if g.cx >= g.cols {
        g.cx = 0;
        g.cy += 1;
    }
    while g.cy >= g.rows {
        scroll(g);
    }
}

fn draw_glyph(g: &mut Fb, c: u8) {
    let idx = if (32..127).contains(&c) { (c - 32) as usize } else { (b'?' - 32) as usize };
    let glyph = &FONT[idx];
    let x0 = g.cx * FONT_W as u32;
    let y0 = g.cy * FONT_H as u32;
    for (row, bits) in glyph.iter().enumerate() {
        for col in 0..FONT_W {
            draw_pixel(g, x0 + col as u32, y0 + row as u32, bits & (1 << col) != 0);
        }
    }
    g.cx += 1;
}

fn clean_rows(g: &Fb, y0: u32, y1: u32) {
    if !g.cached || y1 <= y0 {
        return;
    }
    let start = g.base + y0 as usize * g.stride as usize;
    let end = g.base + y1 as usize * g.stride as usize;
    cache::clean_inval_dcache_range(start, end);
}

/// Regular output (under the shared console lock).
pub fn write_bytes(bytes: &[u8]) {
    let mut g = FB.lock();
    if !g.enabled {
        return;
    }
    let y0 = g.cy;
    for &b in bytes {
        putc(&mut g, b);
    }
    let y1 = (g.cy + 1).min(g.rows);
    clean_rows(&g, y0, y1);
    flush_wc();
}

pub fn write_str(s: &str) {
    write_bytes(s.as_bytes());
}

/// Output from panic/exception: does not block if fbcon is already busy.
pub fn emergency_write(s: &str) {
    if let Some(mut g) = FB.try_lock() {
        if !g.enabled {
            return;
        }
        let y0 = g.cy;
        for &b in s.as_bytes() {
            putc(&mut g, b);
        }
        let y1 = (g.cy + 1).min(g.rows);
        clean_rows(&g, y0, y1);
        flush_wc();
    }
}

pub fn enabled() -> bool {
    FB.lock().enabled
}

/// Redraw the screen (for example, after the shell).
pub fn clear() {
    let mut g = FB.lock();
    if g.enabled {
        clear_fb(&g);
        g.cx = 0;
        g.cy = 0;
    }
}
