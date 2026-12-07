//! Minimal EXT2-compatible filesystem.
//!
//! Supports the EXT2 format (rev 1): superblock, group descriptor, block/inode
//! bitmap, inode table, direct + single/double-indirect blocks, and directory
//! trees. The on-disk structures are compatible with `e2fsprogs` (verified by
//! `dumpe2fs`). The FS mounts an existing EXT2 or formats an empty device.
//! Without a block device it uses a 4 MiB RAM disk.
//!
//! Limitations: a single group descriptor (up to 32768 blocks of 4 KiB =
//! 128 MiB), names <=255, max file size 2 GiB (the LARGE_FILE feature is not
//! enabled).

use crate::drivers::block;
use crate::sync::SpinLock;
use crate::syscall::abi;
use crate::syscall::vfs::{File, OpenFlags, Stat};
use crate::syscall::SysResult;

const EXT2_MAGIC: u16 = 0xEF53;
const SB_OFFSET: usize = 1024;
const BS: usize = 4096;
const RAM_BLOCKS: usize = 1024; // 4 MiB
const MAX_FILE_OBJ: usize = 512;
const NAME_MAX: usize = 255;
const DIRECT: usize = 12;
const INDIRECT_PER_BLOCK: usize = BS / 4;
const DOUBLE_BLOCKS: usize = INDIRECT_PER_BLOCK * INDIRECT_PER_BLOCK;
// Double-indirect can address ~4 GiB, but without EXT2_FEATURE_COMPAT_LARGE_FILE
// the safe limit is 2 GiB.
const MAX_FILE_BYTES: u64 = 0x7fff_f000;
const ROOT_INO: u32 = 2;
const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;

// ---- little-endian helpers ----
fn rd16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn rd32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn wr16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn wr32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

#[derive(Clone, Copy)]
struct Geometry {
    block_size: usize,
    blocks_count: u32,
    inodes_count: u32,
    blocks_per_group: u32,
    inodes_per_group: u32,
    first_data_block: u32,
    inode_size: usize,
    /// Group descriptor block (block 1 when block_size > 1024).
    gd_block: u32,
    block_bitmap: u32,
    inode_bitmap: u32,
    inode_table: u32,
    /// First free block for data (after the metadata blocks).
    data_start: u32,
}

const ZERO_GEO: Geometry = Geometry {
    block_size: 0,
    blocks_count: 0,
    inodes_count: 0,
    blocks_per_group: 0,
    inodes_per_group: 0,
    first_data_block: 0,
    inode_size: 0,
    gd_block: 0,
    block_bitmap: 0,
    inode_bitmap: 0,
    inode_table: 0,
    data_start: 0,
};

struct Fs {
    g: Geometry,
    disk: bool,
    mounted: bool,
    /// RAM disk for QEMU without virtio-blk.
    ram: [u8; RAM_BLOCKS * BS],
}

static FS: SpinLock<Fs> = SpinLock::new(Fs {
    g: ZERO_GEO,
    disk: false,
    mounted: false,
    ram: [0u8; RAM_BLOCKS * BS],
});

impl Fs {
    // ---------- raw I/O ----------
    fn raw_read(&mut self, off: usize, buf: &mut [u8]) -> Result<(), isize> {
        if self.disk {
            let lba = (off / 512) as u64;
            if lba * 512 != off as u64 || buf.len() % 512 != 0 {
                return Err(abi::EINVAL);
            }
            block::read(lba, buf).map_err(|_| abi::EIO)
        } else {
            if off + buf.len() > self.ram.len() {
                return Err(abi::EIO);
            }
            buf.copy_from_slice(&self.ram[off..off + buf.len()]);
            Ok(())
        }
    }

    fn raw_write(&mut self, off: usize, buf: &[u8]) -> Result<(), isize> {
        if self.disk {
            let lba = (off / 512) as u64;
            if lba * 512 != off as u64 || buf.len() % 512 != 0 {
                return Err(abi::EINVAL);
            }
            block::write(lba, buf).map_err(|_| abi::EIO)
        } else {
            if off + buf.len() > self.ram.len() {
                return Err(abi::EIO);
            }
            self.ram[off..off + buf.len()].copy_from_slice(buf);
            Ok(())
        }
    }

    fn read_block(&mut self, block: u32, out: &mut [u8]) -> Result<(), isize> {
        if out.len() < self.g.block_size {
            return Err(abi::EINVAL);
        }
        let off = block as usize * self.g.block_size;
        let (bs, size) = (self.g.block_size, out.len().min(self.g.block_size));
        self.raw_read(off, &mut out[..size])?;
        // Zero the remainder of the buffer (if block_size < BS) so directory
        // parsers don't read garbage past the block boundary.
        if bs < out.len() {
            out[bs..].fill(0);
        }
        Ok(())
    }

    fn write_block(&mut self, block: u32, data: &[u8]) -> Result<(), isize> {
        if data.len() < self.g.block_size {
            return Err(abi::EINVAL);
        }
        let off = block as usize * self.g.block_size;
        let size = self.g.block_size;
        self.raw_write(off, &data[..size])
    }

    fn zero_block(&mut self, block: u32) -> Result<(), isize> {
        let z = [0u8; BS];
        let n = self.g.block_size.min(BS);
        self.write_block(block, &z[..n])
    }

    // ---------- mount / format ----------
    fn read_super_raw(&mut self) -> Result<[u8; 1024], isize> {
        let mut sb = [0u8; 1024];
        self.raw_read(SB_OFFSET, &mut sb)?;
        Ok(sb)
    }

    /// Read the geometry. Err means it is EXT2 but unsupported.
    fn probe(&mut self) -> Result<bool, isize> {
        let sb = self.read_super_raw()?;
        if rd16(&sb, 56) != EXT2_MAGIC {
            return Ok(false);
        }
        let incompat = rd32(&sb, 96);
        // FILETYPE (0x2) is supported. extent (0x40), 64bit (0x80), meta_bg
        // (0x10), journal (0x4) — are not.
        if incompat & (0x4 | 0x10 | 0x40 | 0x80) != 0 {
            crate::kprintln!("ext2: unsupported incompat features {:#x}", incompat);
            return Err(abi::ENOSYS);
        }
        let log_bs = rd32(&sb, 24) as usize;
        if log_bs > 2 {
            return Err(abi::ENOSYS);
        }
        let block_size = 1024usize << log_bs;
        if block_size < 1024 || block_size > BS {
            return Err(abi::ENOSYS);
        }
        let rev = rd32(&sb, 76);
        let inode_size = if rev == 0 { 128 } else { rd16(&sb, 88) as usize };
        if inode_size < 128 || inode_size > 512 || !inode_size.is_power_of_two() {
            return Err(abi::ENOSYS);
        }
        let first_data_block = rd32(&sb, 20);
        // data_start is computed after the group descriptor (below).
        self.g = Geometry {
            block_size,
            blocks_count: rd32(&sb, 4),
            inodes_count: rd32(&sb, 0),
            blocks_per_group: rd32(&sb, 32),
            inodes_per_group: rd32(&sb, 40),
            first_data_block,
            inode_size,
            gd_block: first_data_block + 1,
            block_bitmap: 0,
            inode_bitmap: 0,
            inode_table: 0,
            data_start: 0,
        };
        if self.g.blocks_count == 0 || self.g.inodes_count == 0 || self.g.inodes_per_group == 0 {
            return Err(abi::EIO);
        }
        // group descriptor 0
        let mut gd = [0u8; BS];
        self.read_block(self.g.gd_block, &mut gd)?;
        self.g.block_bitmap = rd32(&gd, 0);
        self.g.inode_bitmap = rd32(&gd, 4);
        self.g.inode_table = rd32(&gd, 8);
        if self.g.block_bitmap == 0 || self.g.inode_bitmap == 0 || self.g.inode_table == 0 {
            return Err(abi::EIO);
        }
        let itable_blocks = ((self.g.inodes_per_group as usize * inode_size + block_size - 1) / block_size) as u32;
        self.g.data_start = self
            .g
            .block_bitmap
            .max(self.g.inode_bitmap)
            .max(self.g.inode_table + itable_blocks)
            + 1;
        Ok(true)
    }

    fn format(&mut self) -> Result<(), isize> {
        let block_size = BS;
        let total_blocks = if self.disk {
            (block::capacity_sectors() * 512 / block_size as u64) as u32
        } else {
            RAM_BLOCKS as u32
        };
        // One group descriptor: no more than 8 * block_size blocks.
        let blocks_count = total_blocks.min((8 * block_size) as u32).max(32);
        let inodes_count = 128u32;
        let bpg = blocks_count;
        let ipg = inodes_count;
        let first_data = 0; // block_size > 1024
        let gd_block = first_data + 1;
        let block_bitmap = gd_block + 1;
        let inode_bitmap = block_bitmap + 1;
        let inode_table_blocks = ((inodes_count as usize * 128 + block_size - 1) / block_size) as u32;
        let inode_table = inode_bitmap + 1;
        let root_block = inode_table + inode_table_blocks;
        let data_start = root_block + 1;
        self.g = Geometry {
            block_size,
            blocks_count,
            inodes_count,
            blocks_per_group: bpg,
            inodes_per_group: ipg,
            first_data_block: first_data,
            inode_size: 128,
            gd_block,
            block_bitmap,
            inode_bitmap,
            inode_table,
            data_start,
        };

        // superblock (1024 bytes at offset 1024)
        let mut sb = [0u8; 1024];
        wr32(&mut sb, 0, inodes_count);
        wr32(&mut sb, 4, blocks_count);
        wr32(&mut sb, 8, 0); // r_blocks
        wr32(&mut sb, 12, blocks_count - data_start);
        // inodes 1..10 are reserved (bad blocks, quota/resize, etc.);
        // root is inode 2; the first user inode is 11 (first_ino).
        wr32(&mut sb, 16, inodes_count - 10);
        wr32(&mut sb, 20, first_data);
        wr32(&mut sb, 24, 2); // log block size = 4 KiB
        wr32(&mut sb, 28, 2);
        wr32(&mut sb, 32, bpg);
        wr32(&mut sb, 36, bpg);
        wr32(&mut sb, 40, ipg);
        wr32(&mut sb, 44, 0); // mtime
        wr32(&mut sb, 48, 0); // wtime
        wr16(&mut sb, 52, 0); // mnt_count
        wr16(&mut sb, 54, 0xffff); // max_mnt_count
        wr16(&mut sb, 56, EXT2_MAGIC);
        wr16(&mut sb, 58, 1); // clean
        wr16(&mut sb, 60, 1); // errors=continue
        wr32(&mut sb, 76, 1); // rev 1
        wr32(&mut sb, 84, 11); // first_ino
        wr16(&mut sb, 88, 128);
        wr32(&mut sb, 96, 0x2); // incompat: FILETYPE
        sb[120..128].copy_from_slice(b"microkrn");
        self.raw_write(SB_OFFSET, &sb)?;

        // group descriptor
        let mut gd = [0u8; BS];
        wr32(&mut gd, 0, block_bitmap);
        wr32(&mut gd, 4, inode_bitmap);
        wr32(&mut gd, 8, inode_table);
        wr16(&mut gd, 12, (blocks_count - data_start) as u16);
        wr16(&mut gd, 14, (inodes_count - 10) as u16);
        wr16(&mut gd, 16, 1); // used dirs
        self.write_block(gd_block, &gd)?;

        // block bitmap: boot/super/gd/bitmaps/inode table/root are occupied,
        // the tail past blocks_count is marked busy (padding).
        let mut bm = [0u8; BS];
        for b in 0..data_start {
            bm[(b / 8) as usize] |= 1 << (b % 8);
        }
        for b in blocks_count as usize..block_size * 8 {
            bm[b / 8] |= 1 << (b % 8);
        }
        self.write_block(block_bitmap, &bm)?;

        // inode bitmap: 1..10 are reserved (root is 2), the tail is padding.
        let mut im = [0u8; BS];
        for ino in 1..=10usize {
            let idx = ino - 1;
            im[idx / 8] |= 1 << (idx % 8);
        }
        for ino in inodes_count as usize..block_size * 8 {
            let idx = ino;
            im[idx / 8] |= 1 << (idx % 8);
        }
        self.write_block(inode_bitmap, &im)?;

        // inode table
        for b in 0..inode_table_blocks {
            self.zero_block(inode_table + b)?;
        }
        let mut root = Inode::empty(ROOT_INO);
        root.mode = 0x41ed; // S_IFDIR | 0755
        root.links = 2;
        root.size = block_size as u32;
        root.blocks = (block_size / 512) as u32;
        root.block[0] = root_block;
        self.write_inode_data(&root)?;

        // root directory: "." and ".."
        let mut dir = [0u8; BS];
        dir[0..4].copy_from_slice(&ROOT_INO.to_le_bytes());
        wr16(&mut dir, 4, 12);
        dir[6] = 1;
        dir[7] = 2;
        dir[8] = b'.';
        let off = 12;
        dir[off..off + 4].copy_from_slice(&ROOT_INO.to_le_bytes());
        wr16(&mut dir, off + 4, (block_size - off) as u16);
        dir[off + 6] = 2;
        dir[off + 7] = 2;
        dir[off + 8] = b'.';
        dir[off + 9] = b'.';
        self.write_block(root_block, &dir)?;
        self.mounted = true;
        Ok(())
    }

    fn mount(&mut self) -> Result<(), isize> {
        self.disk = block::present();
        if self.disk {
            match self.probe() {
                Ok(true) => {
                    self.mounted = true;
                    crate::kprintln!(
                        "ext2: mounted {} blocks x {} B, {} inodes",
                        self.g.blocks_count,
                        self.g.block_size,
                        self.g.inodes_count
                    );
                }
                Ok(false) => {
                    if block::is_partition() {
                        // Don't format the selected GPT partition: it may be
                        // userdata with f2fs/ext4. An explicit EXT2 partition is needed.
                        crate::kprintln!("ext2: selected partition has no EXT2 magic, not formatting");
                        self.mounted = false;
                    } else {
                        crate::kprintln!("ext2: no filesystem, formatting");
                        self.format()?;
                    }
                }
                Err(e) => {
                    crate::kprintln!("ext2: mount failed (errno {}), not formatting", e);
                }
            }
        } else {
            self.format()?;
            crate::kprintln!("ext2: ramfs ({} KiB)", RAM_BLOCKS * BS / 1024);
        }
        Ok(())
    }

    // ---------- inodes ----------
    fn read_inode_data(&mut self, ino: u32) -> Result<Inode, isize> {
        if ino == 0 || ino > self.g.inodes_count {
            return Err(abi::EINVAL);
        }
        let idx = (ino - 1) as usize;
        let per_block = self.g.block_size / self.g.inode_size;
        let block = self.g.inode_table + (idx / per_block) as u32;
        let off = (idx % per_block) * self.g.inode_size;
        let mut b = [0u8; BS];
        self.read_block(block, &mut b)?;
        Ok(Inode::parse(ino, &b[off..off + self.g.inode_size]))
    }

    fn write_inode_data(&mut self, ino: &Inode) -> Result<(), isize> {
        let idx = (ino.ino - 1) as usize;
        let per_block = self.g.block_size / self.g.inode_size;
        let block = self.g.inode_table + (idx / per_block) as u32;
        let off = (idx % per_block) * self.g.inode_size;
        let mut b = [0u8; BS];
        self.read_block(block, &mut b)?;
        ino.encode(&mut b[off..off + self.g.inode_size]);
        self.write_block(block, &b)
    }

    fn inode_block(&mut self, ino: &Inode, index: usize) -> Result<u32, isize> {
        if index < DIRECT {
            return Ok(ino.block[index]);
        }
        let i = index - DIRECT;
        if i < INDIRECT_PER_BLOCK {
            if ino.block[DIRECT] == 0 {
                return Ok(0);
            }
            let mut b = [0u8; BS];
            self.read_block(ino.block[DIRECT], &mut b)?;
            return Ok(rd32(&b, i * 4));
        }
        let j = i - INDIRECT_PER_BLOCK;
        if j >= DOUBLE_BLOCKS || ino.block[13] == 0 {
            return Ok(0);
        }
        let mut l1 = [0u8; BS];
        self.read_block(ino.block[13], &mut l1)?;
        let l2 = rd32(&l1, (j / INDIRECT_PER_BLOCK) * 4);
        if l2 == 0 {
            return Ok(0);
        }
        let mut b = [0u8; BS];
        self.read_block(l2, &mut b)?;
        Ok(rd32(&b, (j % INDIRECT_PER_BLOCK) * 4))
    }

    fn set_inode_block(&mut self, ino: &mut Inode, index: usize, block: u32) -> Result<(), isize> {
        let meta_blocks = (self.g.block_size / 512) as u32;
        if index < DIRECT {
            ino.block[index] = block;
            return Ok(());
        }
        let i = index - DIRECT;
        if i < INDIRECT_PER_BLOCK {
            if ino.block[DIRECT] == 0 {
                let ind = self.alloc_block()?;
                self.zero_block(ind)?;
                ino.block[DIRECT] = ind;
                ino.blocks = ino.blocks.saturating_add(meta_blocks);
            }
            let mut b = [0u8; BS];
            self.read_block(ino.block[DIRECT], &mut b)?;
            wr32(&mut b, i * 4, block);
            return self.write_block(ino.block[DIRECT], &b);
        }
        let j = i - INDIRECT_PER_BLOCK;
        if j >= DOUBLE_BLOCKS {
            return Err(abi::ENOSPC);
        }
        if ino.block[13] == 0 {
            let l1 = self.alloc_block()?;
            self.zero_block(l1)?;
            ino.block[13] = l1;
            ino.blocks = ino.blocks.saturating_add(meta_blocks);
        }
        let mut l1 = [0u8; BS];
        self.read_block(ino.block[13], &mut l1)?;
        let li = j / INDIRECT_PER_BLOCK;
        let mut l2 = rd32(&l1, li * 4);
        if l2 == 0 {
            l2 = self.alloc_block()?;
            self.zero_block(l2)?;
            wr32(&mut l1, li * 4, l2);
            self.write_block(ino.block[13], &l1)?;
            ino.blocks = ino.blocks.saturating_add(meta_blocks);
        }
        let mut b = [0u8; BS];
        self.read_block(l2, &mut b)?;
        wr32(&mut b, (j % INDIRECT_PER_BLOCK) * 4, block);
        self.write_block(l2, &b)
    }

    // ---------- allocation ----------
    fn alloc_block(&mut self) -> Result<u32, isize> {
        let mut bm = [0u8; BS];
        self.read_block(self.g.block_bitmap, &mut bm)?;
        let start = self.g.data_start as usize;
        let end = self.g.blocks_count.min(self.g.blocks_per_group) as usize;
        let fdb = self.g.first_data_block as usize;

        for b in start..end {
            // In EXT2, block bitmap bit N corresponds to block first_data_block+N
            // (for a 1 KiB FS this is an offset of 1, for 4 KiB it is 0).
            let bi = b.saturating_sub(fdb);
            let bit = 1u8 << (bi % 8);
            if bm[bi / 8] & bit == 0 {
                bm[bi / 8] |= bit;
                self.write_block(self.g.block_bitmap, &bm)?;
                self.adjust_free_blocks(-1)?;
                return Ok(b as u32);
            }
        }
        Err(abi::ENOSPC)
    }

    fn free_block(&mut self, block: u32) -> Result<(), isize> {
        if block < self.g.data_start {
            return Ok(());
        }
        let mut bm = [0u8; BS];
        self.read_block(self.g.block_bitmap, &mut bm)?;
        let bi = (block as usize).saturating_sub(self.g.first_data_block as usize);
        bm[bi / 8] &= !(1u8 << (bi % 8));
        self.write_block(self.g.block_bitmap, &bm)?;
        self.adjust_free_blocks(1)
    }

    fn adjust_free_blocks(&mut self, delta: i32) -> Result<(), isize> {
        let mut sb = self.read_super_raw()?;
        let v = (rd32(&sb, 12) as i32 + delta).max(0) as u32;
        wr32(&mut sb, 12, v);
        self.raw_write(SB_OFFSET, &sb)?;
        let mut gd = [0u8; BS];
        self.read_block(self.g.gd_block, &mut gd)?;
        let gv = (rd16(&gd, 12) as i32 + delta).max(0) as u16;
        wr16(&mut gd, 12, gv);
        self.write_block(self.g.gd_block, &gd)
    }

    fn alloc_inode(&mut self) -> Result<u32, isize> {
        let mut im = [0u8; BS];
        self.read_block(self.g.inode_bitmap, &mut im)?;
        for ino in 1..=self.g.inodes_count {
            let idx = (ino - 1) as usize;
            let bit = 1u8 << (idx % 8);
            if im[idx / 8] & bit == 0 {
                im[idx / 8] |= bit;
                self.write_block(self.g.inode_bitmap, &im)?;
                let mut sb = self.read_super_raw()?;
                let fi = rd32(&sb, 16).saturating_sub(1);
                wr32(&mut sb, 16, fi);
                self.raw_write(SB_OFFSET, &sb)?;
                let mut gd = [0u8; BS];
                self.read_block(self.g.gd_block, &mut gd)?;
                let gf = rd16(&gd, 14).saturating_sub(1);
                wr16(&mut gd, 14, gf);
                self.write_block(self.g.gd_block, &gd)?;
                return Ok(ino);
            }
        }
        Err(abi::ENOSPC)
    }

    fn free_inode(&mut self, ino: u32) -> Result<(), isize> {
        if ino <= 2 || ino > self.g.inodes_count {
            return Ok(());
        }
        // Clear the inode table entry as well; otherwise e2fsck reports an
        // unattached inode even though the bitmap bit is free.
        let empty = Inode::empty(ino);
        self.write_inode_data(&empty)?;
        let mut im = [0u8; BS];
        self.read_block(self.g.inode_bitmap, &mut im)?;
        let idx = (ino - 1) as usize;
        im[idx / 8] &= !(1u8 << (idx % 8));
        self.write_block(self.g.inode_bitmap, &im)?;
        let mut sb = self.read_super_raw()?;
        let fi = rd32(&sb, 16).saturating_add(1);
        wr32(&mut sb, 16, fi);
        self.raw_write(SB_OFFSET, &sb)?;
        let mut gd = [0u8; BS];
        self.read_block(self.g.gd_block, &mut gd)?;
        let gf = rd16(&gd, 14).saturating_add(1);
        wr16(&mut gd, 14, gf);
        self.write_block(self.g.gd_block, &gd)
    }

    // ---------- directories ----------
    fn lookup_in_dir(&mut self, dir_ino: u32, name: &str) -> Result<u32, isize> {
        if name.is_empty() || name.len() > NAME_MAX || name.contains('/') {
            return Err(abi::EINVAL);
        }
        let dir = self.read_inode_data(dir_ino)?;
        if (dir.mode & 0xF000) != S_IFDIR {
            return Err(abi::ENOTDIR);
        }
        let mut off = 0usize;
        while off < dir.size as usize {
            let blk = self.inode_block(&dir, off / self.g.block_size)?;
            if blk == 0 {
                off += self.g.block_size;
                continue;
            }
            let mut b = [0u8; BS];
            self.read_block(blk, &mut b)?;
            let base = off % self.g.block_size;
            let end = (base + self.g.block_size).min(dir.size as usize);
            let mut p = base;
            while p + 8 <= end {
                let ino = rd32(&b, p);
                let rec = rd16(&b, p + 4) as usize;
                let nl = b[p + 6] as usize;
                if rec < 8 || p + rec > end {
                    break;
                }
                if ino != 0
                    && nl == name.len()
                    && p + 8 + nl <= end
                    && &b[p + 8..p + 8 + nl] == name.as_bytes()
                {
                    return Ok(ino);
                }
                p += rec;
            }
            off += self.g.block_size;
        }
        Err(abi::ENOENT)
    }

    /// Resolve an absolute or relative path to an inode.
    fn walk(&mut self, path: &str) -> Result<u32, isize> {
        let mut ino = ROOT_INO;
        for comp in path.split('/') {
            if comp.is_empty() || comp == "." {
                continue;
            }
            ino = self.lookup_in_dir(ino, comp)?;
        }
        Ok(ino)
    }

    fn split_path(path: &str) -> (&str, &str) {
        let p = path.trim_end_matches('/');
        if p.is_empty() {
            return ("/", "");
        }
        match p.rfind('/') {
            None => ("/", p),
            Some(0) => ("/", &p[1..]),
            Some(i) => (&p[..i], &p[i + 1..]),
        }
    }

    fn dir_is_empty(&mut self, ino: u32) -> Result<bool, isize> {
        let dir = self.read_inode_data(ino)?;
        let mut off = 0usize;
        while off < dir.size as usize {
            let blk = self.inode_block(&dir, off / self.g.block_size)?;
            if blk == 0 {
                off += self.g.block_size;
                continue;
            }
            let mut b = [0u8; BS];
            self.read_block(blk, &mut b)?;
            let mut p = 0usize;
            while p + 8 <= self.g.block_size {
                let eino = rd32(&b, p);
                let rec = rd16(&b, p + 4) as usize;
                let nl = b[p + 6] as usize;
                if rec < 8 || p + rec > self.g.block_size || p + 8 + nl > self.g.block_size {
                    break;
                }
                if eino != 0 {
                    let n = &b[p + 8..p + 8 + nl];
                    if n != b"." && n != b".." {
                        return Ok(false);
                    }
                }
                p += rec;
            }
            off += self.g.block_size;
        }
        Ok(true)
    }

    fn add_dirent(&mut self, dir_ino: u32, name: &str, ino: u32, file_type: u8) -> Result<(), isize> {
        if name.is_empty() || name.len() > NAME_MAX || name.contains('/') {
            return Err(abi::EINVAL);
        }
        let need = (8 + name.len() + 3) & !3;
        let mut dir = self.read_inode_data(dir_ino)?;
        if (dir.mode & 0xF000) != S_IFDIR {
            return Err(abi::ENOTDIR);
        }
        let mut i = 0usize;
        while (i * self.g.block_size) < dir.size as usize {
            let blk = self.inode_block(&dir, i)?;
            if blk == 0 {
                i += 1;
                continue;
            }
            let mut b = [0u8; BS];
            self.read_block(blk, &mut b)?;
            let mut p = 0usize;
            while p + 8 <= self.g.block_size {
                let eino = rd32(&b, p);
                let rec = rd16(&b, p + 4) as usize;
                if rec < 8 || p + rec > self.g.block_size {
                    break;
                }
                let used = if eino == 0 { 0 } else { (8 + b[p + 6] as usize + 3) & !3 };
                if eino == 0 && rec >= need {
                    wr32(&mut b, p, ino);
                    wr16(&mut b, p + 4, rec as u16);
                    b[p + 6] = name.len() as u8;
                    b[p + 7] = file_type;
                    b[p + 8..p + 8 + name.len()].copy_from_slice(name.as_bytes());
                    self.write_block(blk, &b)?;
                    return Ok(());
                }
                if eino != 0 && rec >= need + used {
                    let at = p + used;
                    let newrec = rec - used;
                    wr16(&mut b, p + 4, used as u16);
                    wr32(&mut b, at, ino);
                    wr16(&mut b, at + 4, newrec as u16);
                    b[at + 6] = name.len() as u8;
                    b[at + 7] = file_type;
                    b[at + 8..at + 8 + name.len()].copy_from_slice(name.as_bytes());
                    self.write_block(blk, &b)?;
                    return Ok(());
                }
                p += rec;
            }
            i += 1;
        }
        // No space: add a new directory block.
        let newb = self.alloc_block()?;
        self.zero_block(newb)?;
        let mut b = [0u8; BS];
        wr32(&mut b, 0, ino);
        wr16(&mut b, 4, self.g.block_size as u16);
        b[6] = name.len() as u8;
        b[7] = file_type;
        b[8..8 + name.len()].copy_from_slice(name.as_bytes());
        self.write_block(newb, &b)?;
        let idx = dir.size as usize / self.g.block_size;
        self.set_inode_block(&mut dir, idx, newb)?;
        dir.size += self.g.block_size as u32;
        dir.blocks = dir.blocks.saturating_add((self.g.block_size / 512) as u32);
        self.write_inode_data(&dir)
    }

    fn remove_dirent(&mut self, dir_ino: u32, name: &str) -> Result<(), isize> {
        let dir = self.read_inode_data(dir_ino)?;
        let mut off = 0usize;
        while off < dir.size as usize {
            let blk = self.inode_block(&dir, off / self.g.block_size)?;
            if blk == 0 {
                off += self.g.block_size;
                continue;
            }
            let mut b = [0u8; BS];
            self.read_block(blk, &mut b)?;
            let mut p = 0usize;
            while p + 8 <= self.g.block_size {
                let ino = rd32(&b, p);
                let rec = rd16(&b, p + 4) as usize;
                if rec < 8 || p + rec > self.g.block_size {
                    break;
                }
                let nl = b[p + 6] as usize;
                if p + 8 + nl > self.g.block_size {
                    break;
                }
                if ino != 0 && nl == name.len() && &b[p + 8..p + 8 + nl] == name.as_bytes() {
                    wr32(&mut b, p, 0);
                    b[p + 6] = 0;
                    self.write_block(blk, &b)?;
                    return Ok(());
                }
                p += rec;
            }
            off += self.g.block_size;
        }
        Err(abi::ENOENT)
    }

    fn adjust_used_dirs(&mut self, delta: i32) -> Result<(), isize> {
        let mut gd = [0u8; BS];
        self.read_block(self.g.gd_block, &mut gd)?;
        let v = (rd16(&gd, 16) as i32 + delta).max(0) as u16;
        wr16(&mut gd, 16, v);
        self.write_block(self.g.gd_block, &gd)
    }

    // ---------- file ops ----------
    fn truncate(&mut self, ino: &mut Inode) -> Result<(), isize> {
        for i in 0..DIRECT {
            if ino.block[i] != 0 {
                self.free_block(ino.block[i])?;
                ino.block[i] = 0;
            }
        }
        if ino.block[DIRECT] != 0 {
            let mut b = [0u8; BS];
            self.read_block(ino.block[DIRECT], &mut b)?;
            for i in 0..INDIRECT_PER_BLOCK {
                let blk = rd32(&b, i * 4);
                if blk != 0 {
                    self.free_block(blk)?;
                }
            }
            self.free_block(ino.block[DIRECT])?;
            ino.block[DIRECT] = 0;
        }
        if ino.block[13] != 0 {
            let mut l1 = [0u8; BS];
            self.read_block(ino.block[13], &mut l1)?;
            for i in 0..INDIRECT_PER_BLOCK {
                let l2 = rd32(&l1, i * 4);
                if l2 == 0 {
                    continue;
                }
                let mut b = [0u8; BS];
                self.read_block(l2, &mut b)?;
                for k in 0..INDIRECT_PER_BLOCK {
                    let blk = rd32(&b, k * 4);
                    if blk != 0 {
                        self.free_block(blk)?;
                    }
                }
                self.free_block(l2)?;
            }
            self.free_block(ino.block[13])?;
            ino.block[13] = 0;
        }
        ino.size = 0;
        ino.blocks = 0;
        self.write_inode_data(ino)
    }

    fn open(&mut self, path: &str, create: bool, trunc: bool) -> Result<u32, isize> {
        let (parent_path, name) = Self::split_path(path);
        if name.is_empty() {
            return Err(abi::EISDIR);
        }
        let parent = self.walk(parent_path)?;
        match self.lookup_in_dir(parent, name) {
            Ok(ino) => {
                let inode = self.read_inode_data(ino)?;
                if (inode.mode & 0xF000) == S_IFDIR {
                    return Err(abi::EISDIR);
                }
                if trunc {
                    let mut inode = inode;
                    self.truncate(&mut inode)?;
                }
                Ok(ino)
            }
            Err(abi::ENOENT) if create => {
                let ino = self.alloc_inode()?;
                let mut inode = Inode::empty(ino);
                inode.mode = S_IFREG | 0o644;
                inode.links = 1;
                self.write_inode_data(&inode)?;
                if let Err(e) = self.add_dirent(parent, name, ino, 1) {
                    let _ = self.free_inode(ino);
                    return Err(e);
                }
                Ok(ino)
            }
            Err(e) => Err(e),
        }
    }

    fn mkdir(&mut self, path: &str) -> Result<u32, isize> {
        let (parent_path, name) = Self::split_path(path);
        if name.is_empty() || name == "." || name == ".." {
            return Err(abi::EINVAL);
        }
        let parent = self.walk(parent_path)?;
        let pinode = self.read_inode_data(parent)?;
        if (pinode.mode & 0xF000) != S_IFDIR {
            return Err(abi::ENOTDIR);
        }
        if self.lookup_in_dir(parent, name).is_ok() {
            return Err(abi::EEXIST);
        }
        let ino = self.alloc_inode()?;
        let block = match self.alloc_block() {
            Ok(b) => b,
            Err(e) => {
                let _ = self.free_inode(ino);
                return Err(e);
            }
        };
        self.zero_block(block)?;
        let mut dir = Inode::empty(ino);
        dir.mode = S_IFDIR | 0o755;
        dir.links = 2;
        dir.size = self.g.block_size as u32;
        dir.blocks = (self.g.block_size / 512) as u32;
        dir.block[0] = block;
        self.write_inode_data(&dir)?;

        // "." and ".." entries.
        let mut b = [0u8; BS];
        wr32(&mut b, 0, ino);
        wr16(&mut b, 4, 12);
        b[6] = 1;
        b[7] = 2;
        b[8] = b'.';
        wr32(&mut b, 12, parent);
        wr16(&mut b, 16, (self.g.block_size - 12) as u16);
        b[18] = 2;
        b[19] = 2;
        b[20] = b'.';
        b[21] = b'.';
        self.write_block(block, &b)?;

        if let Err(e) = self.add_dirent(parent, name, ino, 2) {
            let _ = self.free_block(block);
            let _ = self.free_inode(ino);
            return Err(e);
        }
        let mut p = pinode;
        p.links = p.links.saturating_add(1);
        self.write_inode_data(&p)?;
        self.adjust_used_dirs(1)?;
        Ok(ino)
    }

    fn rmdir(&mut self, path: &str) -> Result<(), isize> {
        let (parent_path, name) = Self::split_path(path);
        if name.is_empty() || name == "." || name == ".." {
            return Err(abi::EINVAL);
        }
        let parent = self.walk(parent_path)?;
        let ino = self.lookup_in_dir(parent, name)?;
        let mut inode = self.read_inode_data(ino)?;
        if (inode.mode & 0xF000) != S_IFDIR {
            return Err(abi::ENOTDIR);
        }
        if !self.dir_is_empty(ino)? {
            return Err(abi::ENOTEMPTY);
        }
        self.remove_dirent(parent, name)?;
        self.truncate(&mut inode)?;
        self.free_inode(ino)?;
        self.adjust_used_dirs(-1)?;
        let mut p = self.read_inode_data(parent)?;
        p.links = p.links.saturating_sub(1);
        self.write_inode_data(&p)?;
        Ok(())
    }

    fn read_file(&mut self, ino: u32, off: usize, buf: &mut [u8]) -> Result<usize, isize> {
        let inode = self.read_inode_data(ino)?;
        if off >= inode.size as usize {
            return Ok(0);
        }
        let n = buf.len().min(inode.size as usize - off);
        let mut done = 0;
        while done < n {
            let pos = off + done;
            let idx = pos / self.g.block_size;
            let boff = pos % self.g.block_size;
            let take = (self.g.block_size - boff).min(n - done);
            let blk = self.inode_block(&inode, idx)?;
            if blk == 0 {
                buf[done..done + take].fill(0);
            } else {
                let mut b = [0u8; BS];
                self.read_block(blk, &mut b)?;
                buf[done..done + take].copy_from_slice(&b[boff..boff + take]);
            }
            done += take;
        }
        Ok(n)
    }

    fn write_file(&mut self, ino: u32, off: usize, data: &[u8]) -> Result<usize, isize> {
        let end = off.checked_add(data.len()).ok_or(abi::ENOSPC)?;
        if end as u64 > MAX_FILE_BYTES || end > u32::MAX as usize {
            return Err(abi::ENOSPC);
        }
        let mut inode = self.read_inode_data(ino)?;
        let mut done = 0;
        while done < data.len() {
            let pos = off + done;
            let idx = pos / self.g.block_size;
            let boff = pos % self.g.block_size;
            let take = (self.g.block_size - boff).min(data.len() - done);
            let mut blk = self.inode_block(&inode, idx)?;
            if blk == 0 {
                blk = self.alloc_block()?;
                self.zero_block(blk)?;
                self.set_inode_block(&mut inode, idx, blk)?;
                inode.blocks = inode.blocks.saturating_add((self.g.block_size / 512) as u32);
            }
            let mut b = [0u8; BS];
            self.read_block(blk, &mut b)?;
            b[boff..boff + take].copy_from_slice(&data[done..done + take]);
            self.write_block(blk, &b)?;
            done += take;
        }
        if off + data.len() > inode.size as usize {
            inode.size = (off + data.len()) as u32;
        }
        self.write_inode_data(&inode)?;
        Ok(data.len())
    }

    fn unlink(&mut self, path: &str) -> Result<(), isize> {
        let (parent_path, name) = Self::split_path(path);
        if name.is_empty() {
            return Err(abi::EISDIR);
        }
        let parent = self.walk(parent_path)?;
        let ino = self.lookup_in_dir(parent, name)?;
        let mut inode = self.read_inode_data(ino)?;
        if (inode.mode & 0xF000) == S_IFDIR {
            return Err(abi::EISDIR);
        }
        self.remove_dirent(parent, name)?;
        self.truncate(&mut inode)?;
        inode.links = inode.links.saturating_sub(1);
        if inode.links == 0 {
            self.free_inode(ino)?;
        } else {
            self.write_inode_data(&inode)?;
        }
        Ok(())
    }

    fn stat(&mut self, ino: u32, st: &mut Stat) -> Result<(), isize> {
        let i = self.read_inode_data(ino)?;
        if (i.mode & 0xF000) == S_IFDIR {
            *st = Stat::new_dir(ino as u64, i.size as i64, (i.mode & 0o777) as u32);
        } else {
            *st = Stat::new_reg(ino as u64, i.size as i64, (i.mode & 0o777) as u32);
        }
        Ok(())
    }

    fn readdir_path(&mut self, path: &str, index: usize, out: &mut [u8]) -> isize {
        let dir = match self.walk(path) {
            Ok(i) => match self.read_inode_data(i) {
                Ok(d) if (d.mode & 0xF000) == S_IFDIR => d,
                _ => return -abi::ENOTDIR,
            },
            Err(e) => return -e,
        };
        let mut seen = 0usize;
        let mut off = 0usize;
        while off < dir.size as usize {
            let Ok(blk) = self.inode_block(&dir, off / self.g.block_size) else {
                break;
            };
            if blk == 0 {
                off += self.g.block_size;
                continue;
            }
            let mut b = [0u8; BS];
            if self.read_block(blk, &mut b).is_err() {
                break;
            }
            let mut p = 0usize;
            while p + 8 <= self.g.block_size {
                let ino = rd32(&b, p);
                let rec = rd16(&b, p + 4) as usize;
                let nl = b[p + 6] as usize;
                if rec < 8 || p + rec > self.g.block_size {
                    break;
                }
                if p + 8 + nl > self.g.block_size {
                    break;
                }
                let name = &b[p + 8..p + 8 + nl];
                if ino != 0 && name != b"." && name != b".." {
                    if seen == index {
                        let n = nl.min(out.len());
                        out[..n].copy_from_slice(&name[..n]);
                        return n as isize;
                    }
                    seen += 1;
                }
                p += rec;
            }
            off += self.g.block_size;
        }
        0
    }
}

// ---------- inode encoding ----------
struct Inode {
    ino: u32,
    mode: u16,
    links: u16,
    size: u32,
    blocks: u32,
    block: [u32; 15],
}

impl Inode {
    fn empty(ino: u32) -> Self {
        Self { ino, mode: 0, links: 0, size: 0, blocks: 0, block: [0; 15] }
    }

    fn parse(ino: u32, b: &[u8]) -> Self {
        let mut block = [0u32; 15];
        for (i, v) in block.iter_mut().enumerate() {
            *v = rd32(b, 40 + i * 4);
        }
        Self {
            ino,
            mode: rd16(b, 0),
            links: rd16(b, 26),
            size: rd32(b, 4),
            blocks: rd32(b, 28),
            block,
        }
    }

    fn encode(&self, b: &mut [u8]) {
        b.fill(0);
        wr16(b, 0, self.mode);
        wr32(b, 4, self.size);
        wr16(b, 26, self.links);
        wr32(b, 28, self.blocks);
        for (i, v) in self.block.iter().enumerate() {
            wr32(b, 40 + i * 4, *v);
        }
    }
}

// ---------- public API for VFS ----------
/// Initialization: mount EXT2 or format an empty medium.
pub fn init() -> bool {
    let mut g = FS.lock();
    match g.mount() {
        Ok(()) => g.mounted,
        Err(e) => {
            crate::kprintln!("ext2: init failed (errno {})", e);
            false
        }
    }
}

pub fn open(path: &str, create: bool, trunc: bool) -> Result<usize, isize> {
    let mut g = FS.lock();
    if !g.mounted {
        return Err(abi::EIO);
    }
    g.open(path, create, trunc).map(|v| v as usize)
}

pub fn read(id: usize, off: usize, buf: &mut [u8]) -> Result<usize, isize> {
    let mut g = FS.lock();
    g.read_file(id as u32, off, buf)
}

pub fn write(id: usize, off: usize, buf: &[u8]) -> Result<usize, isize> {
    let mut g = FS.lock();
    g.write_file(id as u32, off, buf)
}

pub fn size(id: usize) -> Option<usize> {
    let mut g = FS.lock();
    g.read_inode_data(id as u32).ok().map(|i| i.size as usize)
}

pub fn stat(id: usize, st: &mut Stat) -> Result<(), isize> {
    let mut g = FS.lock();
    g.stat(id as u32, st)
}

pub fn lookup(path: &str) -> Option<usize> {
    let mut g = FS.lock();
    g.walk(path).ok().map(|v| v as usize)
}

pub fn readdir(index: usize, out: &mut [u8]) -> usize {
    let mut g = FS.lock();
    let r = g.readdir_path("/", index, out);
    if r < 0 { 0 } else { r as usize }
}

pub fn readdir_path(path: &str, index: usize, out: &mut [u8]) -> Result<usize, isize> {
    let mut g = FS.lock();
    let r = g.readdir_path(path, index, out);
    if r < 0 { Err(-r) } else { Ok(r as usize) }
}

pub fn mkdir(path: &str) -> Result<(), isize> {
    let mut g = FS.lock();
    g.mkdir(path).map(|_| ())
}

pub fn rmdir(path: &str) -> Result<(), isize> {
    let mut g = FS.lock();
    g.rmdir(path)
}

pub fn unlink(path: &str) -> Result<(), isize> {
    let mut g = FS.lock();
    g.unlink(path)
}

const fn make_file_objs() -> [FsFile; MAX_FILE_OBJ] {
    let mut a = [FsFile { id: 0 }; MAX_FILE_OBJ];
    let mut i = 0;
    while i < MAX_FILE_OBJ {
        a[i] = FsFile { id: i as u32 };
        i += 1;
    }
    a
}

static FILE_OBJS: [FsFile; MAX_FILE_OBJ] = make_file_objs();

#[derive(Clone, Copy)]
pub struct FsFile {
    id: u32,
}

pub fn file(id: usize) -> &'static dyn File {
    &FILE_OBJS[id.min(MAX_FILE_OBJ - 1)]
}

impl File for FsFile {
    fn read(&self, buf: &mut [u8], offset: &mut usize) -> SysResult<usize> {
        let n = read(self.id as usize, *offset, buf)?;
        *offset += n;
        Ok(n)
    }
    fn write(&self, buf: &[u8], offset: &mut usize) -> SysResult<usize> {
        let n = write(self.id as usize, *offset, buf)?;
        *offset += n;
        Ok(n)
    }
    fn stat(&self, st: &mut Stat) -> SysResult<()> {
        stat(self.id as usize, st)?;
        Ok(())
    }
    fn seek(&self, offset: &mut usize, whence: i32, pos: isize) -> SysResult<usize> {
        let size = size(self.id as usize).unwrap_or(0) as isize;
        let base = match whence {
            0 => 0,
            1 => *offset as isize,
            2 => size,
            _ => return Err(abi::EINVAL),
        };
        let n = base.checked_add(pos).ok_or(abi::EINVAL)?;
        if n < 0 {
            return Err(abi::EINVAL);
        }
        *offset = n as usize;
        Ok(*offset)
    }
    fn flags(&self) -> OpenFlags {
        OpenFlags::RDWR
    }
}

pub fn selftest() -> bool {
    let name = ".fs-selftest";
    let data = b"ext2 selftest\n";
    let r = (|| -> Result<(), isize> {
        let id = open(name, true, true)?;
        write(id, 0, data)?;
        let mut buf = [0u8; 32];
        let n = read(id, 0, &mut buf)?;
        if n != data.len() || &buf[..n] != data {
            return Err(abi::EIO);
        }
        let mut st = Stat::default();
        stat(id, &mut st)?;
        if st.st_size != data.len() as i64 {
            return Err(abi::EIO);
        }

        // Directory tree: /d1/d2/file.
        mkdir("/d1")?;
        mkdir("/d1/d2")?;
        let f = open("/d1/d2/file", true, true)?;
        write(f, 0, b"nested\n")?;
        let mut nbuf = [0u8; 16];
        let nn = read(f, 0, &mut nbuf)?;
        if nn != 7 || &nbuf[..7] != b"nested\n" {
            return Err(abi::EIO);
        }
        let mut nst = Stat::default();
        stat(f, &mut nst)?;
        if nst.st_size != 7 {
            return Err(abi::EIO);
        }
        if readdir_path("/d1/d2", 0, &mut nbuf).ok() != Some(4) || &nbuf[..4] != b"file" {
            return Err(abi::EIO);
        }
        if rmdir("/d1/d2").is_ok() {
            return Err(abi::ENOTEMPTY);
        }
        unlink("/d1/d2/file")?;
        rmdir("/d1/d2")?;
        rmdir("/d1")?;

        // Double-indirect path: sparse write beyond single-indirect range.
        // Skip on the 4 MiB RAM disk.
        if block::capacity_sectors() > 16 * 1024 {
            let big = open("/.big", true, true)?;
            let off = 4_500_000usize;
            let chunk = [0x5au8; 4096];
            write(big, off, &chunk)?;
            let mut back = [0u8; 4096];
            let bn = read(big, off, &mut back)?;
            if bn != back.len() || back != chunk {
                return Err(abi::EIO);
            }
            unlink("/.big")?;
        }
        Ok(())
    })();
    match r {
        Ok(()) => {
            crate::kprintln!("ext2 selftest: create/write/read/stat ok");
            true
        }
        Err(e) => {
            crate::kprintln!("ext2 selftest: FAILED (errno {})", e);
            false
        }
    }
}
