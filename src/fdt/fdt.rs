//! Minimal Flattened Device Tree parser (no allocations).
#![allow(dead_code)]
use crate::config;
use core::slice;

const FDT_MAGIC: u32 = 0xd00d_feed;
const TOK_BEGIN: u32 = 1;
const TOK_END_NODE: u32 = 2;
const TOK_PROP: u32 = 3;
const TOK_NOP: u32 = 4;
const TOK_END: u32 = 9;

#[derive(Debug, Clone, Copy)]
pub enum FdtError {
    Null,
    Misaligned,
    BadMagic,
    BadVersion,
    BadSize,
}

#[derive(Clone, Copy, Default)]
pub struct Region {
    pub base: u64,
    pub size: u64,
    pub no_map: bool,
}

pub struct Fdt {
    data: &'static [u8],
    off_struct: usize,
    size_struct: usize,
    off_strings: usize,
    size_strings: usize,
    off_rsvmap: usize,
}

fn be32(d: &[u8], o: usize) -> Option<u32> {
    let s = d.get(o..o.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn be64(d: &[u8], o: usize) -> Option<u64> {
    Some(((be32(d, o)? as u64) << 32) | be32(d, o + 4)? as u64)
}

fn align4(v: usize) -> usize {
    (v + 3) & !3
}

fn cstr(d: &'static [u8], off: usize) -> Option<&'static str> {
    let s = d.get(off..)?;
    let n = s.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&s[..n]).ok()
}

/// Concatenate 1–2 32-bit big-endian cells into a u64.
pub fn cells_to_u64(b: &[u8]) -> u64 {
    let mut acc = 0u64;
    for c in b.chunks_exact(4) {
        acc = (acc << 32) | u32::from_be_bytes([c[0], c[1], c[2], c[3]]) as u64;
    }
    acc
}

pub struct Node<'a> {
    fdt: &'a Fdt,
    pub name: &'static str,
    pub parent: &'static str,
    pub depth: usize,
    props_off: usize,
    addr_cells: u32,
    size_cells: u32,
}

impl<'a> Node<'a> {
    pub fn prop(&self, name: &str) -> Option<&'static [u8]> {
        let st = self.fdt.structure();
        let mut off = self.props_off;
        loop {
            match be32(st, off)? {
                TOK_NOP => off += 4,
                TOK_PROP => {
                    let len = be32(st, off + 4)? as usize;
                    let noff = be32(st, off + 8)? as usize;
                    let data = st.get(off + 12..off + 12 + len)?;
                    if self.fdt.string(noff)? == name {
                        return Some(data);
                    }
                    off += 12 + align4(len);
                }
                _ => return None,
            }
        }
    }

    pub fn prop_u32(&self, name: &str) -> Option<u32> {
        be32(self.prop(name)?, 0)
    }

    pub fn has_compatible(&self, c: &str) -> bool {
        match self.prop("compatible") {
            Some(list) => list.split(|&b| b == 0).any(|s| s == c.as_bytes()),
            None => false,
        }
    }

    /// idx-th `reg` entry (address, size); cells are taken from the parent.
    pub fn reg(&self, idx: usize) -> Option<(u64, u64)> {
        let d = self.prop("reg")?;
        let ac = self.addr_cells as usize * 4;
        let sc = self.size_cells as usize * 4;
        let ent = ac + sc;
        if ent == 0 {
            return None;
        }
        let s = d.get(idx * ent..(idx + 1) * ent)?;
        Some((cells_to_u64(&s[..ac]), cells_to_u64(&s[ac..])))
    }
}

impl Fdt {
    /// # Safety
    /// `addr` must point to a valid DTB that is readable and lives for the entire kernel lifetime.
    pub unsafe fn from_ptr(addr: usize) -> Result<Self, FdtError> {
        if addr == 0 {
            return Err(FdtError::Null);
        }
        if addr & 7 != 0 {
            return Err(FdtError::Misaligned);
        }
        let hdr = slice::from_raw_parts(addr as *const u8, 40);
        if be32(hdr, 0) != Some(FDT_MAGIC) {
            return Err(FdtError::BadMagic);
        }
        let total = be32(hdr, 4).unwrap_or(0) as usize;
        let version = be32(hdr, 20).unwrap_or(0);
        let last_comp = be32(hdr, 24).unwrap_or(u32::MAX);
        if version < 16 || last_comp > 17 {
            return Err(FdtError::BadVersion);
        }
        if total < 40 || total > config::FDT_MAX_SIZE {
            return Err(FdtError::BadSize);
        }
        let off_struct = be32(hdr, 8).unwrap_or(0) as usize;
        let off_strings = be32(hdr, 12).unwrap_or(0) as usize;
        let off_rsvmap = be32(hdr, 16).unwrap_or(0) as usize;
        let size_strings = be32(hdr, 32).unwrap_or(0) as usize;
        let size_struct = be32(hdr, 36).unwrap_or(0) as usize;
        if off_struct + size_struct > total
            || off_strings + size_strings > total
            || off_rsvmap > total
        {
            return Err(FdtError::BadSize);
        }
        Ok(Fdt {
            data: slice::from_raw_parts(addr as *const u8, total),
            off_struct,
            size_struct,
            off_strings,
            size_strings,
            off_rsvmap,
        })
    }

    pub fn total_size(&self) -> usize {
        self.data.len()
    }

    fn structure(&self) -> &'static [u8] {
        &self.data[self.off_struct..self.off_struct + self.size_struct]
    }

    fn string(&self, off: usize) -> Option<&'static str> {
        let s = &self.data[self.off_strings..self.off_strings + self.size_strings];
        cstr(s, off)
    }

    /// Walk all nodes; `f` returns false to stop the walk.
    pub fn walk<F: FnMut(&Node) -> bool>(&self, mut f: F) {
        let _ = self.walk_inner(&mut f);
    }

    fn walk_inner(&self, f: &mut dyn FnMut(&Node) -> bool) -> Option<()> {
        let st = self.structure();
        let mut off = 0usize;
        let mut depth: isize = -1;
        let mut names = [""; config::FDT_MAX_DEPTH];
        let mut cells = [(2u32, 1u32); config::FDT_MAX_DEPTH];
        loop {
            let tok = be32(st, off)?;
            off += 4;
            match tok {
                TOK_BEGIN => {
                    let name = cstr(st, off)?;
                    off += align4(name.len() + 1);
                    depth += 1;
                    let d = depth as usize;
                    if d >= config::FDT_MAX_DEPTH {
                        return None;
                    }
                    names[d] = name;
                    let (ac, sc) = if d == 0 { (2, 1) } else { cells[d - 1] };
                    let node = Node {
                        fdt: self,
                        name,
                        parent: if d == 0 { "" } else { names[d - 1] },
                        depth: d,
                        props_off: off,
                        addr_cells: ac,
                        size_cells: sc,
                    };
                    cells[d] = (
                        node.prop_u32("#address-cells").unwrap_or(2),
                        node.prop_u32("#size-cells").unwrap_or(1),
                    );
                    if !f(&node) {
                        return Some(());
                    }
                }
                TOK_END_NODE => depth -= 1,
                TOK_PROP => {
                    let len = be32(st, off)? as usize;
                    off += 8 + align4(len);
                }
                TOK_NOP => {}
                TOK_END => return Some(()),
                _ => return None,
            }
        }
    }

    /// RAM regions (nodes with device_type = "memory").
    pub fn memory(&self, out: &mut [Region]) -> usize {
        let mut n = 0;
        self.walk(|node| {
            let is_mem = node.prop("device_type").map_or(false, |v| v.starts_with(b"memory"));
            if is_mem {
                let mut i = 0;
                while let Some((base, size)) = node.reg(i) {
                    if size != 0 && n < out.len() {
                        out[n] = Region { base, size, no_map: false };
                        n += 1;
                    }
                    i += 1;
                }
            }
            true
        });
        n
    }

    /// /memreserve/ and static child nodes of /reserved-memory with `reg`.
    /// Dynamic ones (only `size`) are not supported.
    pub fn reserved(&self, out: &mut [Region]) -> usize {
        let mut n = 0;
        let mut off = self.off_rsvmap;
        while let (Some(a), Some(s)) = (be64(self.data, off), be64(self.data, off + 8)) {
            if a == 0 && s == 0 {
                break;
            }
            if n < out.len() {
                out[n] = Region { base: a, size: s, no_map: false };
                n += 1;
            }
            off += 16;
        }
        self.walk(|node| {
            if node.depth == 2 && node.parent == "reserved-memory" {
                if let Some((base, size)) = node.reg(0) {
                    if n < out.len() {
                        out[n] = Region { base, size, no_map: node.prop("no-map").is_some() };
                        n += 1;
                    }
                }
            }
            true
        });
        n
    }

    fn chosen_prop(&self, name: &str) -> Option<&'static [u8]> {
        let mut r = None;
        self.walk(|n| {
            if n.depth == 1 && n.name == "chosen" {
                r = n.prop(name);
                return false;
            }
            true
        });
        r
    }

    pub fn bootargs(&self) -> Option<&'static str> {
        let b = self.chosen_prop("bootargs")?;
        core::str::from_utf8(b).ok().map(|s| s.trim_end_matches('\0'))
    }

    /// (start, end) of the initramfs from /chosen.
    pub fn initrd(&self) -> Option<(u64, u64)> {
        let s = cells_to_u64(self.chosen_prop("linux,initrd-start")?);
        let e = cells_to_u64(self.chosen_prop("linux,initrd-end")?);
        Some((s, e))
    }

    /// First device with the given compatible: (base, size) from reg[0].
    pub fn find_compatible(&self, compat: &str) -> Option<(u64, u64)> {
        let mut r = None;
        self.walk(|n| {
            if n.has_compatible(compat) {
                r = n.reg(0);
                return false;
            }
            true
        });
        r
    }
}

impl<'a> Node<'a> {
    pub fn prop_str(&self, name: &str) -> Option<&'static str> {
        let b = self.prop(name)?;
        core::str::from_utf8(b).ok().map(|s| s.trim_end_matches('\0'))
    }
}

impl Fdt {
    /// MPIDR-like `reg` values of the /cpus/cpu@N nodes in DTB order.
    pub fn cpus(&self, out: &mut [u64]) -> usize {
        let mut n = 0;
        self.walk(|node| {
            let is_cpu = node.depth == 2
                && node.parent == "cpus"
                && node.prop("device_type").map_or(false, |v| v.starts_with(b"cpu"));
            if is_cpu {
                if let Some((a, _)) = node.reg(0) {
                    if n < out.len() {
                        out[n] = a;
                        n += 1;
                    }
                }
            }
            true
        });
        n
    }

    /// "hvc" / "smc" from the PSCI node.
    pub fn psci_method(&self) -> Option<&'static str> {
        let mut r = None;
        self.walk(|n| {
            if n.has_compatible("arm,psci-1.0") || n.has_compatible("arm,psci-0.2") || n.has_compatible("arm,psci") {
                r = n.prop_str("method");
                return false;
            }
            true
        });
        r
    }

    /// INTID of the EL1 physical timer (non-secure) from the armv8-timer node.
    pub fn timer_irq(&self) -> Option<u32> {
        let mut r = None;
        self.walk(|n| {
            if n.has_compatible("arm,armv8-timer") {
                if let Some(p) = n.prop("interrupts") {
                    // 4 triples (type, num, flags); the second is the NS physical timer
                    if let (Some(t), Some(num)) = (be32(p, 12), be32(p, 16)) {
                        r = Some(if t == 1 { 16 + num } else { 32 + num });
                    }
                }
                return false;
            }
            true
        });
        r
    }

    /// First INTID from a raw `interrupts` property in GIC format.
    pub fn interrupts_first(p: &[u8]) -> Option<u32> {
        let t = be32(p, 0)?;
        let num = be32(p, 4)?;
        Some(if t == 1 { 16 + num } else { 32 + num })
    }

    /// First INTID from the `interrupts` of the node with the given compatible.
    /// GIC format: `<type number flags>`, type 0 = SPI (INTID 32+n),
    /// type 1 = PPI (INTID 16+n).
    pub fn interrupt_for_compatible(&self, compat: &str) -> Option<u32> {
        let mut r = None;
        self.walk(|n| {
            if n.has_compatible(compat) {
                if let Some(p) = n.prop("interrupts") {
                    if let (Some(t), Some(num)) = (be32(p, 0), be32(p, 4)) {
                        r = Some(if t == 1 { 16 + num } else { 32 + num });
                    }
                }
                return false;
            }
            true
        });
        r
    }

    /// (GICD base, GICD size, GICR base, GICR size).
    pub fn gic_v3(&self) -> Option<(u64, u64, u64, u64)> {
        let mut r = None;
        self.walk(|n| {
            if n.has_compatible("arm,gic-v3") {
                if let (Some((db, ds)), Some((rb, rs))) = (n.reg(0), n.reg(1)) {
                    r = Some((db, ds, rb, rs));
                }
                return false;
            }
            true
        });
        r
    }
}
