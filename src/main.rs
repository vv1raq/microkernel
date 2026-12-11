#![no_std]
#![no_main]
#![allow(dead_code)]
// Stylistic Clippy lints that get in the way of low-level code (register/
// constant names, table walks, const initializers with Atomic):
#![allow(
    clippy::collapsible_if,
    clippy::declare_interior_mutable_const,
    clippy::explicit_auto_deref,
    clippy::identity_op,
    clippy::let_and_return,
    clippy::manual_div_ceil,
    clippy::manual_is_multiple_of,
    clippy::manual_memcpy,
    clippy::manual_ok_err,
    clippy::manual_range_contains,
    clippy::module_inception,
    clippy::needless_pass_by_ref_mut,
    clippy::needless_range_loop,
    clippy::precedence,
    clippy::unnecessary_cast,
    clippy::unnecessary_map_or,
    clippy::upper_case_acronyms
)]

mod arch;
mod cap;
mod config;
mod console;
mod drivers;
mod fb;
mod fdt;
mod fs;
mod input;
mod mm;
mod panic;
mod sched;
mod sync;
mod syscall;
mod user;

use crate::arch::aarch64::cpu;
use crate::drivers::{gic, timer};
use crate::fdt::{Fdt, Region};
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

static DIAG_BASE: AtomicUsize = AtomicUsize::new(0);
static DIAG_ON: AtomicBool = AtomicBool::new(false);

fn fb_test_band(base: usize, stride: usize, x0: usize, y0: usize, color: u32) {
    let put = |x: usize, y: usize| unsafe {
        core::ptr::write_volatile((base + y * stride + x * 4) as *mut u32, color);
    };
    // Vertical then horizontal line, plus a filled square.
    for y in 0..900 {
        for x in 0..16 {
            put(x0 + x, y0 + y);
        }
    }
    for y in 0..16 {
        for x in 0..900 {
            put(x0 + x, y0 + y);
        }
    }
    for y in 300..500 {
        for x in 300..500 {
            put(x0 + x, y0 + y);
        }
    }
    let start = base + y0 * stride + x0 * 4;
    crate::arch::aarch64::cache::clean_inval_dcache_range(start, start + 900 * stride);
}

/// Fill the whole visible framebuffer with one colour and halt. If the screen
/// is not uniformly white, the display is not reading this buffer as linear
/// 32-bit RGB (or the SDE/DSI link is not what we think it is).
fn fb_fill(dtb: usize, color: u32) {
    let base = diag_fb_base(dtb);
    let stride = config::DIAG_FB_WIDTH * 4;
    for y in 0..config::FB_DEFAULT_HEIGHT as usize {
        for x in 0..config::DIAG_FB_WIDTH {
            unsafe {
                core::ptr::write_volatile((base + y * stride + x * 4) as *mut u32, color);
            }
        }
    }
    crate::arch::aarch64::cache::clean_inval_dcache_range(
        base,
        base + stride * config::FB_DEFAULT_HEIGHT as usize,
    );
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Framebuffer stride calibration: red band uses 4320, green uses 4352.
/// The straight one identifies the real stride.
fn fb_test(dtb: usize) {
    let base = diag_fb_base(dtb);
    unsafe { core::ptr::write_bytes(base as *mut u8, 0, config::FB_FALLBACK_SIZE) };
    crate::arch::aarch64::cache::clean_inval_dcache_range(
        base,
        base + config::FB_FALLBACK_SIZE,
    );
    fb_test_band(base, 1080 * 4, 80, 100, 0x00ff_0000);
    fb_test_band(base, 1088 * 4, 80, 1300, 0x0000_ff00);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Diagnostic marker written before the MMU/fbcon exist. It proves that the
/// bootloader actually entered this image at the expected address.
fn diag_fb_base(dtb: usize) -> usize {
    if dtb != 0 {
        if let Ok(fdt) = unsafe { Fdt::from_ptr(dtb) } {
            let mut base = 0usize;
            fdt.walk(|n| {
                if n.parent == "reserved-memory" && n.name.contains("splash") {
                    if let Some((b, _)) = n.reg(0) {
                        if b != 0 {
                            base = b as usize;
                        }
                    }
                }
                true
            });
            if base != 0 {
                return base;
            }
        }
    }
    config::DIAG_FB_BASE
}

fn diag_fill_base(base: usize, color: u32, x0: usize, y0: usize, w: usize, h: usize) {
    fill_at(
        base,
        config::DIAG_FB_WIDTH * config::DIAG_FB_BPP / 8,
        color,
        x0,
        y0,
        w,
        h,
    );
}

/// Fill a rectangle at an explicit base/stride and flush the whole rectangle.
/// Used by the display probe, which must use the real hardware stride.
fn fill_at(base: usize, stride: usize, color: u32, x0: usize, y0: usize, w: usize, h: usize) {
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            unsafe {
                core::ptr::write_volatile((base + y * stride + x * 4) as *mut u32, color);
            }
        }
    }
    let start = base + y0 * stride + x0 * 4;
    let end = start + (h.saturating_sub(1)) * stride + w * 4;
    crate::arch::aarch64::cache::clean_inval_dcache_range(start, end);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

const HEX: &[u8; 16] = b"0123456789ABCDEF";

fn push_hex(buf: &mut [u8], pos: &mut usize, v: usize, digits: usize) {
    for i in (0..digits).rev() {
        buf[*pos] = HEX[(v >> (i * 4)) & 0xf];
        *pos += 1;
    }
}

fn push_str(buf: &mut [u8], pos: &mut usize, s: &[u8]) {
    buf[*pos..*pos + s.len()].copy_from_slice(s);
    *pos += s.len();
}

/// Draw one scaled 8x16 text line at base/stride.
fn fb_text_at(
    base: usize,
    stride: usize,
    x0: usize,
    y0: usize,
    scale: usize,
    color: u32,
    text: &[u8],
) {
    let mut pen = x0;
    for &ch in text {
        let idx = if (32..127).contains(&ch) {
            (ch - 32) as usize
        } else {
            (b'?' - 32) as usize
        };
        let glyph = &crate::console::font8x16::FONT[idx];
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..8 {
                if bits & (1 << col) != 0 {
                    for dy in 0..scale {
                        for dx in 0..scale {
                            let x = pen + col * scale + dx;
                            let y = y0 + row * scale + dy;
                            unsafe {
                                core::ptr::write_volatile(
                                    (base + y * stride + x * 4) as *mut u32,
                                    color,
                                );
                            }
                        }
                    }
                }
            }
        }
        pen += 8 * scale;
    }
}

/// One `KEY VALUE` line in hexadecimal.
fn kv_line(base: usize, stride: usize, y: usize, color: u32, key: &[u8], v: usize, digits: usize) {
    let mut buf = [0u8; 48];
    let mut n = 0;
    push_str(&mut buf, &mut n, key);
    push_hex(&mut buf, &mut n, v, digits);
    fb_text_at(base, stride, 8, y, 2, color, &buf[..n]);
}

#[allow(clippy::too_many_arguments)]
fn kv_line2(
    base: usize,
    stride: usize,
    y: usize,
    color: u32,
    key: &[u8],
    a: usize,
    ad: usize,
    b: usize,
    bd: usize,
) {
    let mut buf = [0u8; 64];
    let mut n = 0;
    push_str(&mut buf, &mut n, key);
    push_hex(&mut buf, &mut n, a, ad);
    push_str(&mut buf, &mut n, b" ");
    push_hex(&mut buf, &mut n, b, bd);
    fb_text_at(base, stride, 8, y, 2, color, &buf[..n]);
}

/// Dump the live SDE pipe registers as text at one base/stride.
fn probe_dump(
    base: usize,
    stride: usize,
    y0: usize,
    color: u32,
    pipe: Option<crate::drivers::qcom::display::SplashPipe>,
    tag: &[u8],
) {
    let mut y = y0;
    fb_text_at(base, stride, 8, y, 2, color, tag);
    y += 40;
    kv_line(base, stride, y, color, b"PIPE ", pipe.is_some() as usize, 1);
    y += 40;
    if let Some(p) = pipe {
        kv_line(base, stride, y, color, b"OFF ", p.offset, 5);
        y += 40;
        kv_line(base, stride, y, color, b"BASE ", p.base, 8);
        y += 40;
        kv_line2(base, stride, y, color, b"SIZ ", p.src_w as usize, 4, p.src_h as usize, 4);
        y += 40;
        kv_line(base, stride, y, color, b"STRD ", p.stride as usize, 4);
        y += 40;
        kv_line(base, stride, y, color, b"BPP ", p.bpp() as usize, 2);
        y += 40;
        kv_line(base, stride, y, color, b"FMT ", p.format as usize, 8);
        y += 40;
        kv_line(base, stride, y, color, b"UNP ", p.unpack as usize, 8);
        y += 40;
        kv_line(base, stride, y, color, b"ALPHA ", p.alpha_enabled() as usize, 1);
        y += 40;
        kv_line2(base, stride, y, color, b"SXY ", p.src_x as usize, 4, p.src_y as usize, 4);
        y += 40;
        kv_line2(base, stride, y, color, b"DXY ", p.dst_x as usize, 4, p.dst_y as usize, 4);
        y += 40;
        kv_line2(base, stride, y, color, b"DSZ ", p.dst_w as usize, 4, p.dst_h as usize, 4);
    } else {
        kv_line(base, stride, y, color, b"BASE ", config::DIAG_FB_BASE, 8);
        y += 40;
        kv_line(base, stride, y, color, b"STRD ", config::DIAG_FB_WIDTH * 4, 4);
    }
}

/// Display probe: print the live SDE SSPP parameters with the font at the buffer
/// we already know MDSS scans (0x8520_0000, stride 4320 -> the early stage
/// markers are visible there), then repeat the dump on the *detected* buffer.
/// The image is left on screen, so a single photo reveals the real registers
/// even if fbcon output is otherwise unreadable.
fn fb_probe(fdt: Option<&Fdt>) {
    let pipe = fdt.and_then(crate::drivers::qcom::display::detect_splash);
    let bg = crate::drivers::qcom::display::opaque_black(pipe);
    let fbase = config::DIAG_FB_BASE;
    let fstride = config::DIAG_FB_WIDTH * 4;

    // Opaque black background for the report on the proven buffer.
    fill_at(fbase, fstride, bg, 0, 0, config::DIAG_FB_WIDTH, 620);
    // Horizontal colour bars at the bottom: if these are straight and touch the
    // panel edges, the proven base/stride is exactly what SDE scans.
    fill_at(fbase, fstride, 0xffff_ffff, 0, 2180, config::DIAG_FB_WIDTH, 50);
    fill_at(fbase, fstride, 0x00ff_0000, 0, 2230, config::DIAG_FB_WIDTH, 50);
    fill_at(fbase, fstride, 0x0000_ff00, 0, 2280, config::DIAG_FB_WIDTH, 50);
    fill_at(fbase, fstride, 0x0000_00ff, 0, 2330, config::DIAG_FB_WIDTH, 50);
    probe_dump(fbase, fstride, 8, 0xffff_ffff, pipe, b"PROVEN BASE 85200000 STRIDE 4320");

    // Second copy on the detected buffer, in red, so we can tell whether the
    // detected base is what the panel shows.
    if let Some(p) = pipe {
        let sane = p.base >= 0x8000_0000 && p.base < 0xa000_0000 && p.stride >= 1024;
        if sane && (p.base != fbase || p.stride as usize != fstride) {
            fill_at(p.base, p.stride as usize, bg, 0, 700, config::DIAG_FB_WIDTH, 620);
            probe_dump(p.base, p.stride as usize, 708, 0x00ff_4040, pipe, b"DETECTED BUFFER");
        }
    }
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// Identify how the SDE treats the source alpha byte, without ever relying on
/// an "opaque" background that might itself be transparent.
///
/// The whole screen is first filled with `0xFFFFFFFF`: white is opaque for *
/// any* alpha-byte position, so if the screen is not white afterwards the
/// write path (not alpha) is broken. Then four bands are drawn over it, each
/// with exactly one byte set to `0xFF` and the other three `0`. Whatever the
/// alpha byte is, exactly one band has alpha `0xFF` with RGB `0` and therefore
/// renders as solid black; the other three have alpha `0` and stay white.
fn fb_alpha_test(fdt: Option<&Fdt>) {
    // Use the hard-coded splash base that all readable text was drawn at, not
    // the value decoded from the live pipe: if `detect_splash` picks the wrong
    // pipe, this test must not inherit that mistake.
    let _ = fdt;
    let base = config::DIAG_FB_BASE;
    let stride = config::DIAG_FB_WIDTH * 4;
    let (w, h) = (config::DIAG_FB_WIDTH, 2400usize);

    fill_at(base, stride, 0xffff_ffff, 0, 0, w, h);

    let cands: [u32; 4] = [0xFF00_0000, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF];
    let names: [&[u8]; 4] = [
        b"A FF000000",
        b"B 00FF0000",
        b"C 0000FF00",
        b"D 000000FF",
    ];
    let band_h = 400usize;
    for i in 0..4 {
        let y0 = 700 + i * band_h;
        fill_at(base, stride, cands[i], 0, y0, w, band_h - 24);
        fb_text_at(base, stride, 24, y0 + 24, 4, 0xffff_ffff, names[i]);
    }
    // Header in black over the white area: black-on-white proves that an
    // alpha-0xFF black really is black (in the correct byte position).
    fb_text_at(
        base,
        stride,
        24,
        24,
        4,
        0xff00_0000,
        b"ALPHA TEST: WHITE SCREEN + ONE BLACK BAND",
    );
    // Flush everything (including the text) to DRAM for the display engine.
    crate::arch::aarch64::cache::clean_inval_dcache_range(base, base + stride * h);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

/// A/B test that answers "why did the early squares look fine, but everything
/// drawn after `mm::init` looks like noise".
///
/// The early markers are drawn with the MMU and D-cache *off*, so their stores
/// go straight to DRAM. After `mm::init` the MMU and D-cache are on, so a store
/// only reaches DRAM after a cache clean. This draws the same bands on the same
/// proven address both before and after `mm::init`:
/// * top bands (PRE) survive if `mm::init` does not clobber the splash buffer;
/// * lower bands (POST) show whether post-MMU stores reach the display.
///
/// Both use the hard-coded splash base, never `detect_splash`, so a wrong pipe
/// cannot be the explanation here.
fn fb_compare_pre(dtb: usize) {
    let base = diag_fb_base(dtb);
    let stride = config::DIAG_FB_WIDTH * 4;
    let w = config::DIAG_FB_WIDTH;
    fill_at(base, stride, 0xffff_ffff, 0, 0, w, 150);
    fb_text_at(base, stride, 16, 40, 4, 0xff00_0000, b"PRE-MMU WHITE");
    fill_at(base, stride, 0xffff_0000, 0, 150, w, 150);
    fb_text_at(base, stride, 16, 190, 4, 0xffff_ffff, b"PRE-MMU RED");
    fill_at(base, stride, 0xff00_ff00, 0, 300, w, 150);
    fb_text_at(base, stride, 16, 340, 4, 0xffff_ffff, b"PRE-MMU GREEN");
    crate::arch::aarch64::cache::clean_inval_dcache_range(base, base + stride * 450);
}

fn fb_compare_post(dtb: usize) {
    let base = diag_fb_base(dtb);
    let stride = config::DIAG_FB_WIDTH * 4;
    let w = config::DIAG_FB_WIDTH;
    fill_at(base, stride, 0xffff_ffff, 0, 500, w, 150);
    fb_text_at(base, stride, 16, 540, 4, 0xff00_0000, b"POST-MMU WHITE");
    fill_at(base, stride, 0xffff_0000, 0, 650, w, 150);
    fb_text_at(base, stride, 16, 690, 4, 0xffff_ffff, b"POST-MMU RED");
    fill_at(base, stride, 0xff00_ff00, 0, 800, w, 150);
    fb_text_at(base, stride, 16, 840, 4, 0xffff_ffff, b"POST-MMU GREEN");
    // Opaque black (ARGB8888 alpha byte) vs white: both must be flat.
    fill_at(base, stride, 0xff00_0000, 0, 1000, w, 300);
    fb_text_at(base, stride, 16, 1080, 4, 0xffff_ffff, b"BLACK 0xFF000000");
    fill_at(base, stride, 0xffff_ffff, 0, 1350, w, 300);
    fb_text_at(base, stride, 16, 1430, 4, 0xff00_0000, b"WHITE 0xFFFFFFFF");
    crate::arch::aarch64::cache::clean_inval_dcache_range(base, base + stride * 1650);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
}

fn diag_fill(dtb: usize, color: u32, x0: usize, y0: usize, w: usize, h: usize) {
    diag_fill_base(diag_fb_base(dtb), color, x0, y0, w, h);
}

/// Post-MMU write-path and scanout-span test, drawn entirely with the proven
/// `fill_at` path (never through fbcon).
///
/// It answers three questions in one flash:
/// * does a full-screen post-MMU fill cover the whole panel (dark blue);
/// * are bands at y = 0, 440, 1180 and 2320 (top, 2 MiB, middle, bottom) shown,
///   so the display really reads all 10.4 MiB of the buffer;
/// * does the page allocator hand out pages inside the splash region: 16 MiB of
///   allocated pages are painted magenta, so any overlap shows as bright blocks
///   on top of the blue.
///
/// A final white square is drawn after that to prove writes still land.
fn fb_span(dtb: usize) {
    let base = diag_fb_base(dtb);
    let stride = config::DIAG_FB_WIDTH * 4;
    let w = config::DIAG_FB_WIDTH;
    let h = config::FB_DEFAULT_HEIGHT as usize;
    fill_at(base, stride, 0xff20_1000, 0, 0, w, h);
    fill_at(base, stride, 0xffff_ffff, 0, 0, w, 40);
    fill_at(base, stride, 0xffff_ff00, 0, 440, w, 40);
    fill_at(base, stride, 0xffff_0000, 0, 1180, w, 40);
    fill_at(base, stride, 0xff00_ff00, 0, 2320, w, 40);
    fb_text_at(base, stride, 16, 60, 4, 0xffff_ffff, b"TOP Y0");
    fb_text_at(base, stride, 16, 500, 4, 0xffff_ffff, b"2MB Y480");
    fb_text_at(base, stride, 16, 1240, 4, 0xffff_ffff, b"MID Y1200");
    fb_text_at(base, stride, 16, 2340, 4, 0xffff_ffff, b"BOTTOM Y2360");
    // Allocator guard: paint 16 MiB of freshly allocated pages magenta. If the
    // splash region is still in the PMM pool, bright blocks appear in the blue.
    let mut n = 0usize;
    for _ in 0..4096 {
        if let Some(p) = mm::pmm::alloc_page() {
            let q = p as *mut u32;
            for i in 0..1024 {
                unsafe { core::ptr::write_volatile(q.add(i), 0xffff_00ff) };
            }
            crate::arch::aarch64::cache::clean_inval_dcache_range(p, p + 0x1000);
            n += 1;
        }
    }
    // A final proven-path write *after* the allocator run.
    fill_at(base, stride, 0xffff_ffff, 64, 2000, 300, 300);
    crate::arch::aarch64::cache::clean_inval_dcache_range(base, base + stride * h);
    unsafe { core::arch::asm!("dsb sy", options(nostack)) };
    let _ = n;
}


fn diag_marker(dtb: usize) {
    let base = diag_fb_base(dtb);
    DIAG_BASE.store(base, Ordering::Relaxed);
    DIAG_ON.store(true, Ordering::Relaxed);
    // A white band plus R/G/B squares is easy to spot on any splash.
    diag_fill_base(base, 0xffff_ffff, 0, 0, config::DIAG_FB_WIDTH, 64);
    diag_fill_base(base, 0x00ff_0000, 0, 64, 96, 96);
    diag_fill_base(base, 0x0000_ff00, 96, 64, 96, 96);
    diag_fill_base(base, 0x0000_00ff, 192, 64, 96, 96);
}

/// One small square per completed early stage. If fbcon never appears, the
/// rightmost square identifies the last stage that was reached.
pub(crate) fn diag_stage(dtb: usize, stage: usize, color: u32) {
    if !config::BOOT_DIAG_MARKER {
        return;
    }
    let y = if stage >= 16 {
        300
    } else if stage >= 10 {
        240
    } else {
        180
    };
    diag_fill(dtb, color, 8 + stage * 36, y, 32, 32);
}

/// Stage marker using the base recorded by `diag_marker` (usable from mm/MMU
/// code that does not have the DTB pointer).
pub(crate) fn diag_stage_abs(stage: usize, color: u32) {
    if !config::BOOT_DIAG_MARKER || !DIAG_ON.load(Ordering::Relaxed) {
        return;
    }
    let base = DIAG_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    let y = if stage >= 16 {
        300
    } else if stage >= 10 {
        240
    } else {
        180
    };
    diag_fill_base(base, color, 8 + stage * 36, y, 32, 32);
}

#[no_mangle]
pub extern "C" fn kernel_main(dtb: usize) -> ! {
    if config::BOOT_DIAG_MARKER {
        diag_marker(dtb);
    }
    // The DTB is parsed before the console: on real hardware the UART address
    // is known only from it, and writing to the QEMU PL011 address is not allowed.
    let fdt = match unsafe { Fdt::from_ptr(dtb) } {
        Ok(fdt) => Some(fdt),
        Err(_) => None,
    };
    // The framebuffer geometry must be known kernel-wide before the screen is
    // initialized and before EL0 can ask for the region.
    fb::init(fdt.as_ref());
    diag_stage(dtb, 1, 0x00ff_ff00); // DTB parsed
    console::uart::init_from_fdt(fdt.as_ref());
    diag_stage(dtb, 2, 0x0000_ffff); // UART initialized

    diag_stage(dtb, 3, 0x00ff_ffff); // before mm::init
    if config::BOOT_FB_COMPARE {
        fb_compare_pre(dtb);
    }
    match mm::init(fdt.as_ref(), dtb) {
        Ok(()) => {
            if config::BOOT_FB_COMPARE {
                fb_compare_post(dtb);
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if config::BOOT_FB_SPAN {
                fb_span(dtb);
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if config::BOOT_FB_ALPHA {
                fb_alpha_test(fdt.as_ref());
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if config::BOOT_FB_PROBE {
                fb_probe(fdt.as_ref());
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if config::BOOT_FB_TEST {
                fb_test(dtb);
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if config::BOOT_FB_FILL {
                fb_fill(dtb, 0xffff_ffff);
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if config::BOOT_FB_CONSOLE && console::fbcon::init(fdt.as_ref()) {
                kprintln!("fbcon: screen output enabled");
                kprintln!("fb-halt: console initialized, stopping before probes");
            }
            if config::BOOT_FB_HALT {
                // Prove whether fbcon itself works before the rest of the boot.
                // The same readout is drawn with the *proven* probe path below
                // the fbcon text: if the top is noise but this block is clean,
                // the bug is in fbcon's draw path, not in the display state.
                let pipe = fdt
                    .as_ref()
                    .and_then(crate::drivers::qcom::display::detect_splash);
                let bg = crate::drivers::qcom::display::opaque_black(pipe);
                let fbase = config::DIAG_FB_BASE;
                let fstride = config::DIAG_FB_WIDTH * 4;
                fill_at(fbase, fstride, bg, 0, 1200, config::DIAG_FB_WIDTH, 620);
                probe_dump(
                    fbase,
                    fstride,
                    1208,
                    0xffff_ffff,
                    pipe,
                    b"PROVEN PATH AFTER FBCON INIT",
                );
                fill_at(fbase, fstride, 0xffff_ffff, 0, 2180, config::DIAG_FB_WIDTH, 50);
                fill_at(fbase, fstride, 0x00ff_0000, 0, 2230, config::DIAG_FB_WIDTH, 50);
                fill_at(fbase, fstride, 0x0000_ff00, 0, 2280, config::DIAG_FB_WIDTH, 50);
                fill_at(fbase, fstride, 0x0000_00ff, 0, 2330, config::DIAG_FB_WIDTH, 50);
                drivers::watchdog::qcom::init(fdt.as_ref());
                loop {
                    core::hint::spin_loop();
                }
            }
            if !console::fbcon::enabled() {
                diag_stage(dtb, 4, 0x00ff_00ff); // mm done, fbcon unavailable
            }
            let (total, free) = mm::pmm::stats();
            kprintln!("MMU enabled, PMM: {} / {} pages free", free, total);
        }
        Err(e) => panic!("memory init failed: {}", e),
    }

    // Logs are intentionally emitted after mm/fbcon: on veux without UART the
    // screen is the only console, and printing earlier can stall on a dead
    // GENI TX FIFO.
    kprintln!("{} (stage 7: EL0, IPC, capabilities)", config::KERNEL_NAME);
    kprintln!("CPU {} at EL{}, DTB at {:#x}", cpu::cpu_id(), cpu::current_el(), dtb);
    match fdt.as_ref() {
        Some(fdt) => report_fdt(fdt),
        None => kprintln!("FDT: unavailable, using defaults"),
    }

    // Device registry: FDT nodes are matched against built-in drivers.
    // It also serves as the allow-list for device_create.
    let ndev = drivers::registry::discover(fdt.as_ref());
    let (ndrv, _) = drivers::registry::counts();
    kprintln!("drivers: {} devices, {} drivers registered", ndev, ndrv);
    if !console::fbcon::enabled() {
        diag_stage(dtb, 5, 0x00ff_8000); // platform init starting
    }
    if config::BOOT_SAFE_MODE {
        kprintln!("safe mode: Qualcomm/UFS/FS probes skipped");
    } else {
        let nplat = drivers::qcom::init(fdt.as_ref());
        if nplat != 0 {
            kprintln!("platform: {} Qualcomm blocks initialized", nplat);
        }
        input::touch::init(fdt.as_ref());
        if drivers::qcom::display::dispcc_present() {
            let ok = drivers::qcom::display::power_on();
            if let Some(p) = drivers::qcom::display::panel_info() {
                kprintln!(
                    "display: {} {}x{} max-br {} power {}",
                    p.name,
                    p.width,
                    p.height,
                    p.max_brightness,
                    ok
                );
            }
            if let Some((pa, iova)) = drivers::qcom::display::alloc_cmd_buffer() {
                kprintln!("display: DSI cmd buffer pa {:#x} iova {:#x}", pa, iova);
            }
            if let Some(rev) = drivers::qcom::display::dsi_phy_revision() {
                kprintln!("display: DSI PHY revision {:#x}", rev);
            }
            drivers::qcom::dsi::log_status();
            if config::BOOT_DSI_READ_POWER {
                match drivers::qcom::dsi::panel_power_mode() {
                    Some(v) => kprintln!("dsi: panel power mode {:#x}", v),
                    None => kprintln!("dsi: panel did not answer DCS read"),
                }
            }
            if config::BOOT_DSI_PANEL_SEQUENCE {
                let total = drivers::qcom::display::panel_on_commands();
                let sent = drivers::qcom::dsi::send_panel_on();
                kprintln!("dsi: panel on-sequence {}/{} commands sent", sent, total);
                if sent != 0 {
                    let level = drivers::qcom::display::panel_info()
                        .map(|p| p.max_brightness / 2)
                        .unwrap_or(1023)
                        .max(1);
                    let bl = drivers::qcom::dsi::set_brightness(level);
                    kprintln!("dsi: backlight {} set {}", level, bl);
                }
            }
        }
        // virtio-blk is needed before FS/init: without -drive QEMU simply won't find a block device.
        if let Some(f) = fdt.as_ref() {
            drivers::phy::qcom_ufs::probe(f);
        }
        let _ = drivers::block::init(fdt.as_ref());
        if drivers::ufs::init() {
            drivers::block::use_ufs();
        }
        if drivers::block::present() {
            drivers::block::select_rootfs(fdt.as_ref().and_then(|f| f.bootargs()));
            drivers::block::selftest();
        }
        fs::init();
        fs::selftest();
    }
    if !console::fbcon::enabled() {
        diag_stage(dtb, 6, 0x0080_00ff); // platform/FS init finished
    }

    if mm::mmu::pan_enabled() {
        kprintln!("hardening: PAN enabled");
    }
    // The APPS watchdog on a real SM6375 reboots the device if it is not
    // disabled/fed. On QEMU virt the node is absent, so the call is safe.
    drivers::watchdog::qcom::init(fdt.as_ref());

    if !mm::selftest::run() {
        panic!("mm selftest failed");
    }
    if drivers::qcom::iommu::selftest() {
        kprintln!("iommu: LPAE walker selftest PASSED");
    } else {
        panic!("iommu LPAE selftest failed");
    }
    if drivers::qcom::dsi::selftest() {
        kprintln!("dsi: MIPI packet builder selftest PASSED");
    } else {
        panic!("dsi packet builder selftest failed");
    }

    if config::BOOT_SELFTEST_EXCEPTION {
        kprintln!("selftest: executing brk #0");
        unsafe { asm!("brk #0") };
    }

    // ---- stage 3: interrupts, timer, scheduler, SMP ----
    sched::smp::init_boot_cpu(fdt.as_ref());
    let cpu = sched::smp::this_id();
    let (gicd, gicr) = match fdt.as_ref().and_then(|f| f.gic_v3()) {
        Some((d, ds, r, rs)) => {
            mm::mmu::map_device(d as usize, ds as usize).expect("map GICD");
            mm::mmu::map_device(r as usize, rs as usize).expect("map GICR");
            (d as usize, r as usize)
        }
        None => panic!("GICv3 not found in DTB"),
    };
    if let Some(irq) = fdt.as_ref().and_then(|f| f.timer_irq()) {
        timer::set_irq(irq);
    }
    gic::init_distributor(gicd, gicr, sched::smp::cpu_count());
    if !gic::init_cpu(cpu, sched::smp::cpu_mpidr(cpu)) {
        panic!("GIC redistributor for boot CPU not found");
    }
    gic::enable_percpu(cpu, timer::irq(), config::GIC_DEFAULT_PRIORITY);
    // UART RX: the handler moves bytes from the FIFO into the console ring buffer.
    if let Some(irq) = console::uart::init_rx(fdt.as_ref()) {
        arch::aarch64::irq::register(irq, console::uart::irq_handler);
        gic::enable_spi(irq, config::GIC_DEFAULT_PRIORITY, sched::smp::cpu_mpidr(cpu));
        kprintln!("UART RX ready on IRQ {}", irq);
    }
    if let Some(irq) = drivers::qcom::iommu::init_irqs() {
        kprintln!("iommu: fault IRQ {}", irq);
    }
    sched::init_cpu_idle(cpu, 0);
    kprintln!("GICv3 up, timer IRQ {}, {} CPUs described", timer::irq(), sched::smp::cpu_count());

    let started = sched::smp::bring_up_secondaries();
    kprintln!("SMP: {} secondary CPUs online", started);

    let cntfrq = timer::ensure_freq();
    if cntfrq == 0 {
        panic!("CNTFRQ_EL0 is zero: timer unusable");
    }
    kprintln!("timer: CNTFRQ = {} Hz", cntfrq);
    timer::init_cpu();
    if sched::spawn("ktest", sched::selftest::ktest_main, 0, config::DEFAULT_PRIORITY).is_none() {
        panic!("cannot spawn ktest");
    }
    if config::BOOT_SHELL {
        // init/shell — the first interactive EL0 program. Selftests run in
        // parallel; the shell waits 2 s, so the log does not interleave.
        if let Err(e) = user::spawn(9) {
            kprintln!("shell: cannot spawn (errno {})", e);
        }
    }
    kprintln!("entering scheduler (Ctrl-A X to quit QEMU)");
    sched::run_idle()
}

fn report_fdt(fdt: &Fdt) {
    kprintln!("FDT: {} bytes", fdt.total_size());

    let mut regs = [Region::default(); config::FDT_MAX_REGIONS];
    let n = fdt.memory(&mut regs);
    for r in &regs[..n] {
        kprintln!("  RAM  [{:#012x}, {:#012x}) {} MiB", r.base, r.base + r.size, r.size >> 20);
    }
    let n = fdt.reserved(&mut regs);
    for r in &regs[..n] {
        kprintln!(
            "  RSVD [{:#012x}, {:#012x}){}",
            r.base,
            r.base + r.size,
            if r.no_map { " no-map" } else { "" }
        );
    }
    if console::uart::present() {
        kprintln!("  UART {} at {:#x}", console::uart::name(), console::uart::base());
    } else {
        kprintln!("  UART: none enabled in DTB");
    }
    if let Some((s, e)) = fdt.initrd() {
        kprintln!("  initrd [{:#x}, {:#x})", s, e);
    }
    if let Some(args) = fdt.bootargs() {
        kprintln!("  bootargs: {}", args);
    }
    match fb::info() {
        Some(f) => kprintln!(
            "  FB   [{:#x}, {:#x}) {}x{} stride {} format {} bpp {}",
            f.pa,
            f.pa + f.size,
            f.width,
            f.height,
            f.stride,
            f.format as u32,
            f.format.bpp().unwrap_or(0)
        ),
        None => kprintln!("  FB: no simple-framebuffer"),
    }
}
