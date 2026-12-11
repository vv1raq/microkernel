//! Framebuffer geometry and the `simple-framebuffer` registry.
//!
//! The bootloader leaves a live display pipeline scanning a buffer described by
//! a `simple-framebuffer` node (usually under `/chosen`, sometimes at the root).
//! The geometry is parsed once after the DTB is available and stored here, so
//! the console, the capability layer and the EL0 ABI all see the same values.
//!
//! The framebuffer is RAM that a non-coherent DMA master (MDSS/SDE) scans, so
//! it must be mapped `PhysMemAttr::NormalNc`: every store reaches the point of
//! coherency in program order, while unaligned/vector stores stay legal. Only
//! the exact region registered from the DTB may be handed to EL0.
use crate::config::PAGE_SIZE;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

/// Pixel format from the `format` property of `simple-framebuffer`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum PixelFormat {
    Unknown = 0,
    /// `a8r8g8b8`: little-endian ARGB (B, G, R, A in memory).
    A8R8G8B8 = 1,
    /// `x8r8g8b8`: as above, alpha ignored.
    X8R8G8B8 = 2,
    /// `a8b8g8r8`: little-endian ABGR (R, G, B, A in memory).
    A8B8G8R8 = 3,
    /// `x8b8g8r8`: as above, alpha ignored.
    X8B8G8R8 = 4,
    /// `r5g6b5`: 16-bit, 5-6-5.
    R5G6B5 = 5,
    /// `x1r5g5b5`: 16-bit, 5-5-5 with one unused bit.
    X1R5G5B5 = 6,
    /// `a1r5g5b5`: 16-bit, 5-5-5 with one alpha bit.
    A1R5G5B5 = 7,
    /// `r8g8b8`: packed 24-bit.
    R8G8B8 = 8,
}

impl PixelFormat {
    /// Parse the device-tree `format` string.
    pub fn from_dt_name(name: &str) -> Option<PixelFormat> {
        Some(match name {
            "a8r8g8b8" => PixelFormat::A8R8G8B8,
            "x8r8g8b8" => PixelFormat::X8R8G8B8,
            "a8b8g8r8" => PixelFormat::A8B8G8R8,
            "x8b8g8r8" => PixelFormat::X8B8G8R8,
            "r5g6b5" => PixelFormat::R5G6B5,
            "x1r5g5b5" => PixelFormat::X1R5G5B5,
            "a1r5g5b5" => PixelFormat::A1R5G5B5,
            "r8g8b8" => PixelFormat::R8G8B8,
            _ => return None,
        })
    }

    /// Bits per pixel, or `None` for an unsupported format.
    pub fn bpp(self) -> Option<u32> {
        match self {
            PixelFormat::A8R8G8B8
            | PixelFormat::X8R8G8B8
            | PixelFormat::A8B8G8R8
            | PixelFormat::X8B8G8R8 => Some(32),
            PixelFormat::R5G6B5 | PixelFormat::X1R5G5B5 | PixelFormat::A1R5G5B5 => Some(16),
            PixelFormat::R8G8B8 => Some(24),
            PixelFormat::Unknown => None,
        }
    }

    /// A saturated foreground value for the console, in the channel order the
    /// format declares. The bootloader splash is often mostly dark, so blue is
    /// also a safe choice for 16/24-bit formats that have no alpha.
    pub fn default_fg(self) -> u32 {
        match self {
            PixelFormat::A8R8G8B8 | PixelFormat::X8R8G8B8 => 0xff00_00ff,
            PixelFormat::A8B8G8R8 | PixelFormat::X8B8G8R8 => 0xffff_0000,
            PixelFormat::R8G8B8 => 0x00ff_ffff,
            _ => 0xffff,
        }
    }
}

/// Everything EL0 needs to draw into the bootloader framebuffer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FramebufferInfo {
    /// Physical base address of `reg[0]`; page-aligned.
    pub pa: usize,
    /// Size of `reg[0]`; page-aligned and large enough for `stride * height`.
    pub size: usize,
    pub width: u32,
    pub height: u32,
    /// Bytes per pixel row; may be larger than `width * bpp / 8`.
    pub stride: u32,
    pub format: PixelFormat,
}

impl FramebufferInfo {
    /// Find the first valid `simple-framebuffer` node anywhere in the DTB.
    pub fn from_fdt(fdt: &Fdt) -> Option<FramebufferInfo> {
        let mut found = None;
        fdt.walk(|n| {
            if !n.has_compatible("simple-framebuffer") {
                return true;
            }
            let Some((pa, size)) = n.reg(0) else {
                return true;
            };
            let Some(format) = n.prop_str("format").and_then(PixelFormat::from_dt_name) else {
                return true;
            };
            let Some(bpp) = format.bpp() else {
                return true;
            };
            let width = n.prop_u32("width").unwrap_or(0);
            let height = n.prop_u32("height").unwrap_or(0);
            if width == 0 || height == 0 {
                return true;
            }
            // `stride` is optional: the packed row length is the default.
            let Some(row) = width.checked_mul(bpp / 8) else {
                return true;
            };
            let stride = n.prop_u32("stride").unwrap_or(0);
            let info = FramebufferInfo {
                pa: pa as usize,
                size: size as usize,
                width,
                height,
                stride: if stride == 0 { row } else { stride },
                format,
            };
            if info.is_valid() {
                found = Some(info);
                return false;
            }
            true
        });
        found
    }

    /// Structurally valid and safe to map: page-aligned physical range, a known
    /// format, a stride that covers the visible width and a region that covers
    /// every line. `stride > width * bpp / 8` is valid (the bootloader aligns
    /// rows); `stride < width * bpp / 8` is not.
    pub fn is_valid(&self) -> bool {
        if self.pa == 0
            || self.size == 0
            || self.pa % PAGE_SIZE != 0
            || self.size % PAGE_SIZE != 0
        {
            return false;
        }
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let Some(bpp) = self.format.bpp() else {
            return false;
        };
        let Some(row) = self.width.checked_mul(bpp / 8) else {
            return false;
        };
        if self.stride < row {
            return false;
        }
        let Some(need) = (self.stride as usize).checked_mul(self.height as usize) else {
            return false;
        };
        need <= self.size
    }

    /// True only for the exact registered region, not for a sub-range or an
    /// offset. A framebuffer capability is validated with this predicate.
    pub fn contains_exact(&self, pa: usize, size: usize) -> bool {
        self.pa == pa && self.size == size
    }

    /// Length of the EL0 mapping (`size` is page-aligned by `is_valid`).
    pub fn map_len(&self) -> usize {
        self.size
    }

    /// Serialize to the EL0 `FbInfo` ABI structure (40 bytes, C layout).
    pub fn write_abi(&self, out: &mut [u8; ABI_SIZE]) {
        out[0..8].copy_from_slice(&(self.pa as u64).to_le_bytes());
        out[8..16].copy_from_slice(&(self.size as u64).to_le_bytes());
        out[16..20].copy_from_slice(&self.width.to_le_bytes());
        out[20..24].copy_from_slice(&self.height.to_le_bytes());
        out[24..28].copy_from_slice(&self.stride.to_le_bytes());
        out[28..32].copy_from_slice(&(self.format as u32).to_le_bytes());
        out[32..36].copy_from_slice(&self.format.bpp().unwrap_or(0).to_le_bytes());
        out[36..40].copy_from_slice(&0u32.to_le_bytes());
    }
}

/// Size of the EL0 `FbInfo` structure:
/// `{ u64 pa; u64 size; u32 width; u32 height; u32 stride; u32 format;
///    u32 bpp; u32 flags; }`.
pub const ABI_SIZE: usize = 40;

// EL0 format values (mirrored in `syscall::abi`).
pub const FMT_UNKNOWN: u32 = PixelFormat::Unknown as u32;
pub const FMT_A8R8G8B8: u32 = PixelFormat::A8R8G8B8 as u32;
pub const FMT_X8R8G8B8: u32 = PixelFormat::X8R8G8B8 as u32;
pub const FMT_A8B8G8R8: u32 = PixelFormat::A8B8G8R8 as u32;
pub const FMT_X8B8G8R8: u32 = PixelFormat::X8B8G8R8 as u32;
pub const FMT_R5G6B5: u32 = PixelFormat::R5G6B5 as u32;
pub const FMT_X1R5G5B5: u32 = PixelFormat::X1R5G5B5 as u32;
pub const FMT_A1R5G5B5: u32 = PixelFormat::A1R5G5B5 as u32;
pub const FMT_R8G8B8: u32 = PixelFormat::R8G8B8 as u32;

static INFO: SpinLock<Option<FramebufferInfo>> = SpinLock::new(None);

/// Parse the DTB and register the framebuffer. Returns the registered info.
pub fn init(fdt: Option<&Fdt>) -> Option<FramebufferInfo> {
    let info = fdt.and_then(FramebufferInfo::from_fdt);
    if let Some(info) = info {
        *INFO.lock() = Some(info);
    }
    info
}

/// The framebuffer registered during boot, if the DTB described one.
pub fn info() -> Option<FramebufferInfo> {
    *INFO.lock()
}

/// Unit tests for parsing rules and the exact-region predicate. They do not
/// touch the hardware or the registry, so they are safe on QEMU.
pub fn selftest() -> bool {
    let mut ok = true;
    let mut check = |cond: bool, name: &str| {
        if cond {
            crate::kprintln!("  [ ok ] {}", name);
        } else {
            crate::kprintln!("  [FAIL] {}", name);
            ok = false;
        }
    };

    check(
        PixelFormat::from_dt_name("a8r8g8b8") == Some(PixelFormat::A8R8G8B8)
            && PixelFormat::from_dt_name("x8b8g8r8") == Some(PixelFormat::X8B8G8R8)
            && PixelFormat::from_dt_name("r5g6b5") == Some(PixelFormat::R5G6B5)
            && PixelFormat::from_dt_name("r8g8b8") == Some(PixelFormat::R8G8B8)
            && PixelFormat::from_dt_name("bogus").is_none(),
        "fb: DT format names map to the ABI format values",
    );
    check(
        PixelFormat::A8R8G8B8.bpp() == Some(32)
            && PixelFormat::R5G6B5.bpp() == Some(16)
            && PixelFormat::R8G8B8.bpp() == Some(24),
        "fb: format bit depth",
    );

    let base = 0x8000_0000usize;
    let good = FramebufferInfo {
        pa: base,
        size: 4 * 0x1000,
        width: 64,
        height: 32,
        stride: 64 * 4,
        format: PixelFormat::A8R8G8B8,
    };
    check(good.is_valid(), "fb: packed 32-bit geometry is valid");
    check(
        FramebufferInfo { stride: 64 * 4 + 128, size: 8 * 0x1000, ..good }.is_valid(),
        "fb: stride larger than width * bpp is valid",
    );
    check(
        !FramebufferInfo { stride: 64 * 4 - 4, ..good }.is_valid(),
        "fb: stride smaller than width * bpp is rejected",
    );
    check(
        !FramebufferInfo { size: 0x1000, ..good }.is_valid(),
        "fb: region smaller than stride * height is rejected",
    );
    check(
        !FramebufferInfo { pa: base + 4, ..good }.is_valid(),
        "fb: unaligned physical base is rejected",
    );
    check(
        good.contains_exact(base, 4 * 0x1000)
            && !good.contains_exact(base, 0x1000)
            && !good.contains_exact(base + 0x1000, 3 * 0x1000)
            && !good.contains_exact(base, 0x2000),
        "fb: capability predicate requires the exact registered region",
    );

    let mut abi = [0u8; ABI_SIZE];
    good.write_abi(&mut abi);
    check(
        u64::from_le_bytes(abi[0..8].try_into().unwrap_or([0; 8])) == base as u64
            && u64::from_le_bytes(abi[8..16].try_into().unwrap_or([0; 8])) == good.size as u64
            && u32::from_le_bytes(abi[16..20].try_into().unwrap_or([0; 4])) == good.width
            && u32::from_le_bytes(abi[32..36].try_into().unwrap_or([0; 4])) == 32,
        "fb: EL0 FbInfo serialization",
    );

    ok
}
