//! User-space (EL0) framebuffer driver and demo.
//!
//! This file is a self-contained `#![no_std]` AArch64 program: it uses no
//! libc, no allocator and no runtime, and reaches the kernel only through
//! `svc #0`. The first part is a small reusable `ulib`; `_start` at the bottom
//! is only the demonstration driver.
//!
//! The safe display path is:
//!
//! * `fb_create` obtains a capability for the exact framebuffer registered from
//!   the DTB `simple-framebuffer` node;
//! * `fb_info` reads the `FbInfo` geometry and pixel format;
//! * `fb_map` maps that physical region `Normal Non-Cacheable`;
//! * every primitive is drawn into a **Normal Write-Back shadow buffer**
//!   allocated with anonymous `mmap`, never into the uncached scanout buffer.
//!   Read-modify-write (alpha blending, lines, glyphs) therefore runs at cache
//!   speed and cannot disturb the display while a frame is being composed;
//! * `present` copies the finished shadow frame to the framebuffer row by row
//!   using `FbInfo.stride` and never assumes `stride == width * bpp / 8`;
//! * `dsb sy` at the end of `present` guarantees that every Normal-NC store is
//!   visible to the display DMA engine before the next scanout starts.
//!
//! The demo draws a smooth gradient, a checkerboard along all four edges (so a
//! wrong stride shows up immediately as a diagonal skew) and a coloured bar
//! that sweeps across a status band to make frame updates obvious. It exits
//! with status 0 when no framebuffer is registered (`-ENODEV`), so a headless
//! boot is not an error.
#![no_std]
#![no_main]
#![allow(dead_code)] // the file is also a reusable user-space library

use core::panic::PanicInfo;

// ---------------------------------------------------------------------------
// System call ABI (see docs/abi.md and src/syscall/abi.rs)
// ---------------------------------------------------------------------------

const SYS_MMAP: u64 = 68;
const SYS_MUNMAP: u64 = 69;
const SYS_WRITE: u64 = 70;
const SYS_EXIT_GROUP: u64 = 88;
const SYS_NANOSLEEP: u64 = 115;
const SYS_FB_CREATE: u64 = 138;
const SYS_FB_INFO: u64 = 139;
const SYS_FB_MAP: u64 = 140;

const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;

const MAP_PRIVATE: u64 = 0x02;
const MAP_ANONYMOUS: u64 = 0x20;

/// `ENODEV` as returned by the kernel (the syscall layer negates it).
const ENODEV: isize = 19;

/// `svc #0` with six arguments. The kernel preserves `x1..x30` and returns the
/// result (or `-errno`) in `x0`.
#[inline(always)]
pub fn syscall6(nr: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> isize {
    let ret: isize;
    unsafe {
        core::arch::asm!(
            "svc #0",
            inlateout("x0") a0 as isize => ret,
            in("x1") a1,
            in("x2") a2,
            in("x3") a3,
            in("x4") a4,
            in("x5") a5,
            in("x8") nr,
            options(nostack),
        );
    }
    ret
}

/// Write all bytes to a file descriptor, retrying short writes.
pub fn write_all(fd: u64, bytes: &[u8]) -> isize {
    let mut off = 0usize;
    while off < bytes.len() {
        let n = syscall6(
            SYS_WRITE,
            fd,
            bytes[off..].as_ptr() as u64,
            (bytes.len() - off) as u64,
            0,
            0,
            0,
        );
        if n <= 0 {
            return n;
        }
        off += n as usize;
    }
    bytes.len() as isize
}

/// Write a UTF-8 string to the console.
pub fn puts(s: &str) {
    let _ = write_all(1, s.as_bytes());
}

/// Terminate the whole process. Never returns.
pub fn exit(status: i32) -> ! {
    let _ = syscall6(SYS_EXIT_GROUP, status as u64, 0, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

/// Anonymous, writable, cacheable memory.
pub fn mmap(len: usize) -> isize {
    syscall6(
        SYS_MMAP,
        0,
        len as u64,
        PROT_READ | PROT_WRITE,
        MAP_PRIVATE | MAP_ANONYMOUS,
        0,
        0,
    )
}

pub fn munmap(va: usize, len: usize) -> isize {
    syscall6(SYS_MUNMAP, va as u64, len as u64, 0, 0, 0, 0)
}

#[repr(C)]
struct Timespec {
    sec: i64,
    nsec: i64,
}

/// Sleep for at least `ms` milliseconds (scheduler-tick accuracy).
pub fn sleep_ms(ms: u64) {
    let ts = Timespec {
        sec: (ms / 1000) as i64,
        nsec: ((ms % 1000) * 1_000_000) as i64,
    };
    let _ = syscall6(SYS_NANOSLEEP, &ts as *const Timespec as u64, 0, 0, 0, 0, 0);
}

// ---------------------------------------------------------------------------
// Framebuffer ABI
// ---------------------------------------------------------------------------

/// EL0 view of `simple-framebuffer` (40 bytes, little-endian, C layout).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FbInfo {
    /// Physical base; page-aligned.
    pub pa: u64,
    /// Mapped byte length; page-aligned and >= `stride * height`.
    pub size: u64,
    pub width: u32,
    pub height: u32,
    /// Bytes per visible row; may exceed `width * bpp / 8`.
    pub stride: u32,
    /// `FB_FMT_*`; matches `PixelFormat`.
    pub format: u32,
    pub bpp: u32,
    pub flags: u32,
}

impl FbInfo {
    /// Reject geometry that would make `present` read or write out of bounds.
    pub fn valid(&self) -> bool {
        let Some(fmt) = PixelFormat::from_abi(self.format) else {
            return false;
        };
        if self.width == 0 || self.height == 0 || self.stride == 0 || self.flags != 0 {
            return false;
        }
        if self.bpp != fmt.bpp() {
            return false;
        }
        let row = self.width as usize * (fmt.bpp() / 8) as usize;
        if (self.stride as usize) < row {
            return false;
        }
        match (self.stride as usize).checked_mul(self.height as usize) {
            Some(need) => need as u64 <= self.size,
            None => false,
        }
    }
}

const _: () = assert!(core::mem::size_of::<FbInfo>() == 40);

/// Pixel formats from the `format` property, mirrored in the kernel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum PixelFormat {
    A8R8G8B8 = 1,
    X8R8G8B8 = 2,
    A8B8G8R8 = 3,
    X8B8G8R8 = 4,
    R5G6B5 = 5,
    X1R5G5B5 = 6,
    A1R5G5B5 = 7,
    R8G8B8 = 8,
}

impl PixelFormat {
    pub fn from_abi(value: u32) -> Option<PixelFormat> {
        Some(match value {
            1 => PixelFormat::A8R8G8B8,
            2 => PixelFormat::X8R8G8B8,
            3 => PixelFormat::A8B8G8R8,
            4 => PixelFormat::X8B8G8R8,
            5 => PixelFormat::R5G6B5,
            6 => PixelFormat::X1R5G5B5,
            7 => PixelFormat::A1R5G5B5,
            8 => PixelFormat::R8G8B8,
            _ => return None,
        })
    }

    pub fn bpp(self) -> u32 {
        match self {
            PixelFormat::A8R8G8B8
            | PixelFormat::X8R8G8B8
            | PixelFormat::A8B8G8R8
            | PixelFormat::X8B8G8R8 => 32,
            PixelFormat::R5G6B5 | PixelFormat::X1R5G5B5 | PixelFormat::A1R5G5B5 => 16,
            PixelFormat::R8G8B8 => 24,
        }
    }

    /// Pack 8-bit R/G/B into the native little-endian pixel value of this
    /// format. For `*8r8g8b8` the value is `0xAARRGGBB` (memory bytes
    /// B, G, R, A); `a8b8g8r8` is the byte-reversed `0xAABBGGRR`. The 24-bit
    /// `r8g8b8` value is `0x00RRGGBB`, written as B, G, R in memory.
    pub fn pack(self, r: u8, g: u8, b: u8) -> u32 {
        let (r, g, b) = (r as u32, g as u32, b as u32);
        match self {
            PixelFormat::A8R8G8B8 | PixelFormat::X8R8G8B8 => 0xff00_0000 | (r << 16) | (g << 8) | b,
            PixelFormat::A8B8G8R8 | PixelFormat::X8B8G8R8 => 0xff00_0000 | (b << 16) | (g << 8) | r,
            PixelFormat::R5G6B5 => ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3),
            PixelFormat::X1R5G5B5 => ((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3),
            PixelFormat::A1R5G5B5 => 0x8000 | ((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3),
            PixelFormat::R8G8B8 => (r << 16) | (g << 8) | b,
        }
    }
}

// ---------------------------------------------------------------------------
// Cached shadow surface
// ---------------------------------------------------------------------------

/// A write-back shadow buffer in the framebuffer's native layout. Row
/// addressing always uses `stride`, so a padded pitch never shears the image.
pub struct Surface<'a> {
    buf: &'a mut [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per row (the framebuffer's pitch, not `width * bpp / 8`).
    pub stride: usize,
    pub format: PixelFormat,
}

impl<'a> Surface<'a> {
    pub fn new(buf: &'a mut [u8], info: &FbInfo, format: PixelFormat) -> Option<Surface<'a>> {
        let stride = info.stride as usize;
        let need = stride.checked_mul(info.height as usize)?;
        if stride == 0 || buf.len() < need {
            return None;
        }
        Some(Surface {
            buf,
            width: info.width,
            height: info.height,
            stride,
            format,
        })
    }

    /// Borrow the packed image for `present`.
    pub fn bytes(&self) -> &[u8] {
        self.buf
    }

    #[inline]
    pub fn put(&mut self, x: u32, y: u32, r: u8, g: u8, b: u8) {
        let px = self.format.pack(r, g, b);
        self.put_packed(x, y, px);
    }

    /// Write an already packed pixel, clipped to the visible area.
    #[inline]
    pub fn put_packed(&mut self, x: u32, y: u32, px: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        let bytes = (self.format.bpp() / 8) as usize;
        let off = y as usize * self.stride + x as usize * bytes;
        if off + bytes > self.buf.len() {
            return;
        }
        match bytes {
            4 => unsafe {
                core::ptr::write_unaligned(self.buf.as_mut_ptr().add(off) as *mut u32, px)
            },
            3 => {
                self.buf[off] = px as u8;
                self.buf[off + 1] = (px >> 8) as u8;
                self.buf[off + 2] = (px >> 16) as u8;
            }
            2 => unsafe {
                core::ptr::write_unaligned(self.buf.as_mut_ptr().add(off) as *mut u16, px as u16)
            },
            _ => {}
        }
    }

    /// Fill a clipped rectangle with one colour.
    pub fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, r: u8, g: u8, b: u8) {
        let px = self.format.pack(r, g, b);
        let x1 = x.saturating_add(w).min(self.width);
        let y1 = y.saturating_add(h).min(self.height);
        let mut yy = y;
        while yy < y1 {
            let mut xx = x;
            while xx < x1 {
                self.put_packed(xx, yy, px);
                xx += 1;
            }
            yy += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Frame presentation
// ---------------------------------------------------------------------------

/// Copy the shadow frame into the `NormalNc` framebuffer, one visible row at a
/// time. Rows are addressed with `FbInfo.stride` in both buffers, so a pitch
/// larger than `width * bpp / 8` is preserved instead of producing a diagonal
/// shift. The copy is clamped to `FbInfo.size`, and `dsb sy` makes the stores
/// visible to the display controller before the next scanout.
///
/// # Safety
/// `dst` must point at the mapping returned by `fb_map` (at least
/// `FbInfo.size` bytes), and `src` must hold `stride * height` bytes.
pub unsafe fn present(info: &FbInfo, dst: *mut u8, src: &[u8]) {
    let stride = info.stride as usize;
    let size = info.size as usize;
    let height = info.height as usize;
    if stride == 0 || size == 0 || height == 0 {
        return;
    }
    let mut y = 0usize;
    while y < height {
        let off = y * stride;
        if off >= size || off >= src.len() {
            break;
        }
        let n = stride.min(size - off).min(src.len() - off);
        core::ptr::copy_nonoverlapping(src.as_ptr().add(off), dst.add(off), n);
        y += 1;
    }
    // All Normal-NC stores must reach DRAM before the display DMA reads the
    // next frame. Without this barrier the CPU may still be draining its write
    // buffers when MDSS/SDE starts scanning, which shows up as tearing.
    core::arch::asm!("dsb sy", options(nostack));
}

// ---------------------------------------------------------------------------
// Demo composition
// ---------------------------------------------------------------------------

fn checker(s: &mut Surface, x0: u32, y0: u32, w: u32, h: u32, cell: u32) {
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            let on = (((x - x0) / cell) ^ ((y - y0) / cell)) & 1 == 0;
            if on {
                s.put(x, y, 255, 255, 255);
            } else {
                s.put(x, y, 0, 0, 0);
            }
        }
    }
}

/// Border thickness and corner-square size, or `None` for a tiny screen.
fn decoration_size(w: u32, h: u32) -> Option<(u32, u32)> {
    if w < 64 || h < 64 {
        return None;
    }
    let b = (w.min(h) / 16).clamp(8, 24);
    let q = (3 * b).min(w / 8).min(h / 8);
    Some((b, q))
}

fn draw_border(s: &mut Surface) {
    let (w, h) = (s.width, s.height);
    let b = (w.min(h) / 16).clamp(8, 24).min(h / 2).min(w / 2);
    let cell = 8;
    checker(s, 0, 0, w, b, cell);
    checker(s, 0, h - b, w, b, cell);
    checker(s, 0, b, b, h - 2 * b, cell);
    checker(s, w - b, b, b, h - 2 * b, cell);
}

fn draw_corners(s: &mut Surface) {
    let (w, h) = (s.width, s.height);
    let Some((b, q)) = decoration_size(w, h) else {
        return;
    };
    s.fill_rect(b, b, q, q, 255, 0, 0);
    s.fill_rect(w - b - q, b, q, q, 0, 255, 0);
    s.fill_rect(b, h - b - q, q, q, 0, 0, 255);
    s.fill_rect(w - b - q, h - b - q, q, q, 255, 255, 255);
}

/// Smooth two-axis gradient, built with fixed-point steps so the per-pixel
/// path needs no division.
fn draw_gradient(s: &mut Surface) {
    let xden = s.width.saturating_sub(1).max(1);
    let yden = s.height.saturating_sub(1).max(1);
    let xstep = (255u32 << 16) / xden;
    let ystep = (255u32 << 16) / yden;
    let mut yacc = 0u32;
    for y in 0..s.height {
        let g = (yacc >> 16) as u8;
        yacc = yacc.wrapping_add(ystep);
        let mut xacc = 0u32;
        for x in 0..s.width {
            let r = (xacc >> 16) as u8;
            xacc = xacc.wrapping_add(xstep);
            let b = 255u32.saturating_sub((r as u32 + g as u32) / 2) as u8;
            s.put(x, y, r, g, b);
        }
    }
}

/// Status band inside the decorated frame: it must stay clear of the top and
/// bottom corner squares so the colour markers are never painted over.
fn band_geometry(info: &FbInfo) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (info.width, info.height);
    let (b, q) = decoration_size(w, h)?;
    let reserved = b + q + 8;
    let available = h.saturating_sub(2 * reserved);
    let bh = (h / 10).clamp(24, 96).min(available);
    let bw = w.saturating_sub(2 * b);
    if bh == 0 || bw == 0 {
        return None;
    }
    Some((b, h - reserved - bh, bw, bh))
}

/// Run the demo. Returns the process exit status: 0 also for a headless boot.
pub fn run() -> i32 {
    let handle = syscall6(SYS_FB_CREATE, 0, 0, 0, 0, 0, 0);
    if handle < 0 {
        if handle == -ENODEV {
            puts("fb-demo: no simple-framebuffer registered (ENODEV)\n");
            return 0;
        }
        puts("fb-demo: fb_create failed\n");
        return 1;
    }

    let mut info = FbInfo::default();
    let r = syscall6(
        SYS_FB_INFO,
        handle as u64,
        &mut info as *mut FbInfo as u64,
        0,
        0,
        0,
        0,
    );
    if r < 0 {
        puts("fb-demo: fb_info failed\n");
        return 1;
    }
    if !info.valid() {
        puts("fb-demo: kernel returned invalid FbInfo\n");
        return 1;
    }
    let Some(format) = PixelFormat::from_abi(info.format) else {
        puts("fb-demo: unsupported pixel format\n");
        return 1;
    };

    let fb = syscall6(
        SYS_FB_MAP,
        handle as u64,
        0,
        PROT_READ | PROT_WRITE,
        0,
        0,
        0,
    );
    if fb < 0 {
        puts("fb-demo: fb_map failed\n");
        return 1;
    }

    let Some(shadow_len) = (info.stride as usize).checked_mul(info.height as usize) else {
        puts("fb-demo: shadow size overflow\n");
        return 1;
    };
    let shadow = mmap(shadow_len);
    if shadow < 0 {
        puts("fb-demo: shadow mmap failed\n");
        return 1;
    }
    // Anonymous pages are demand-zeroed by the kernel, so padding bytes are
    // deterministic before the first frame.
    let bytes = unsafe { core::slice::from_raw_parts_mut(shadow as *mut u8, shadow_len) };
    let Some(mut surface) = Surface::new(bytes, &info, format) else {
        puts("fb-demo: shadow buffer too small\n");
        return 1;
    };

    draw_gradient(&mut surface);
    draw_border(&mut surface);
    draw_corners(&mut surface);

    if let Some((bx, by, bw, bh)) = band_geometry(&info) {
        // This line may be mirrored by fbcon; the first `present` overwrites it
        // with the clean shadow frame.
        puts("fb-demo: drawing\n");
        const FRAMES: u32 = 48;
        let block_w = (bw / 16).max(8).min(bw);
        let span = bw - block_w;
        for frame in 0..FRAMES {
            // Redraw only the status band, then present the whole composed
            // frame. The static gradient and border stay in the shadow.
            surface.fill_rect(bx, by, bw, bh, 12, 12, 24);
            let x = bx
                + if FRAMES > 1 {
                    (frame as u64 * span as u64 / (FRAMES as u64 - 1)) as u32
                } else {
                    0
                };
            let (r, g, b) = match frame % 3 {
                0 => (255, 64, 64),
                1 => (64, 255, 64),
                _ => (64, 64, 255),
            };
            surface.fill_rect(x, by + bh / 4, block_w, bh / 2, r, g, b);
            unsafe { present(&info, fb as *mut u8, surface.bytes()) };
            sleep_ms(16);
        }
    } else {
        // Tiny screen: still prove the path with one complete frame.
        unsafe { present(&info, fb as *mut u8, surface.bytes()) };
    }

    puts("fb-demo: frames presented\n");
    0
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    puts("fb-demo: panic\n");
    exit(1)
}

#[no_mangle]
pub extern "C" fn _start() -> ! {
    exit(run())
}
