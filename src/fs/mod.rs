//! Простая файловая система «MKFS» (своя, flat-каталог).
//!
//! Раскладка на блочном устройстве (512-байтные секторы):
//! * LBA 0 — superblock (`MKFS`, версия, геометрия);
//! * LBA 1..16 — таблица из 64 inode по 128 байт;
//! * LBA 17.. — данные: у каждого inode фиксированные 8 секторов (4 KiB).
//!
//! ФС держит таблицу inode и данные в памяти и синхронизирует изменения на
//! диск. Без блочного устройства (QEMU без `-drive`) работает как ramfs.
//! Имена плоские (`/name`); подкаталоги появятся вместе с getdents/mkdir.

use crate::drivers::block;
use crate::sync::SpinLock;
use crate::syscall::abi;
use crate::syscall::vfs::{File, OpenFlags, Stat};
use crate::syscall::SysResult;

pub const MAX_FILES: usize = 64;
pub const NAME_MAX: usize = 63;
pub const FILE_MAX: usize = 4096;
const BLOCK: usize = 512;
const DATA_BLOCKS: usize = FILE_MAX / BLOCK;
const INODE_SIZE: usize = 128;
const INODES_PER_SECTOR: usize = BLOCK / INODE_SIZE;
const INODE_LBA: u64 = 1;
const DATA_LBA: u64 = INODE_LBA + (MAX_FILES as u64 * INODE_SIZE as u64 / BLOCK as u64);

#[derive(Clone, Copy)]
struct Inode {
    used: bool,
    name: [u8; NAME_MAX + 1],
    size: usize,
}

const EMPTY_INODE: Inode = Inode { used: false, name: [0; NAME_MAX + 1], size: 0 };

struct Fs {
    inodes: [Inode; MAX_FILES],
    /// Кэш данных: по 4 KiB на файл.
    data: [[u8; FILE_MAX]; MAX_FILES],
    disk: bool,
}

static FS: SpinLock<Fs> = SpinLock::new(Fs {
    inodes: [EMPTY_INODE; MAX_FILES],
    data: [[0u8; FILE_MAX]; MAX_FILES],
    disk: false,
});

fn inode_lba(id: usize) -> u64 {
    INODE_LBA + (id * INODE_SIZE / BLOCK) as u64
}
fn inode_off(id: usize) -> usize {
    id * INODE_SIZE % BLOCK
}
fn data_lba(id: usize) -> u64 {
    DATA_LBA + (id * DATA_BLOCKS) as u64
}

fn name_bytes(name: &str, out: &mut [u8; NAME_MAX + 1]) -> Result<(), isize> {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > NAME_MAX || b.contains(&b'/') {
        return Err(abi::EINVAL);
    }
    out.fill(0);
    out[..b.len()].copy_from_slice(b);
    Ok(())
}

fn inode_name(ino: &Inode) -> &str {
    let n = ino.name.iter().position(|&b| b == 0).unwrap_or(NAME_MAX + 1);
    core::str::from_utf8(&ino.name[..n]).unwrap_or("")
}

fn encode_inode(ino: &Inode, out: &mut [u8]) {
    out.fill(0);
    out[0] = if ino.used { 1 } else { 0 };
    out[1] = 1; // regular file
    out[2..2 + NAME_MAX + 1].copy_from_slice(&ino.name);
    out[2 + NAME_MAX + 1..2 + NAME_MAX + 1 + 4].copy_from_slice(&(ino.size as u32).to_le_bytes());
}

fn decode_inode(inp: &[u8]) -> Inode {
    if inp[0] == 0 {
        return EMPTY_INODE;
    }
    let mut name = [0u8; NAME_MAX + 1];
    name.copy_from_slice(&inp[2..2 + NAME_MAX + 1]);
    let size = u32::from_le_bytes([
        inp[2 + NAME_MAX + 1],
        inp[2 + NAME_MAX + 2],
        inp[2 + NAME_MAX + 3],
        inp[2 + NAME_MAX + 4],
    ]) as usize;
    Inode { used: true, name, size: size.min(FILE_MAX) }
}

fn sync_inode(g: &Fs, id: usize) {
    if !g.disk {
        return;
    }
    let mut sector = [0u8; BLOCK];
    let first = id / INODES_PER_SECTOR * INODES_PER_SECTOR;
    for k in 0..INODES_PER_SECTOR {
        let idx = first + k;
        if idx < MAX_FILES {
            encode_inode(&g.inodes[idx], &mut sector[k * INODE_SIZE..(k + 1) * INODE_SIZE]);
        }
    }
    let _ = block::write(inode_lba(id), &sector);
}

fn sync_data(g: &Fs, id: usize) {
    if !g.disk {
        return;
    }
    let blocks = g.inodes[id].size.div_ceil(BLOCK).min(DATA_BLOCKS);
    for b in 0..blocks {
        let _ = block::write(data_lba(id) + b as u64, &g.data[id][b * BLOCK..(b + 1) * BLOCK]);
    }
}

fn sync_all(g: &Fs, id: usize) {
    sync_inode(g, id);
    sync_data(g, id);
}

fn write_super() {
    if !block::present() {
        return;
    }
    let mut sb = [0u8; BLOCK];
    sb[0..4].copy_from_slice(b"MKFS");
    sb[4..8].copy_from_slice(&1u32.to_le_bytes());
    sb[8..12].copy_from_slice(&(MAX_FILES as u32).to_le_bytes());
    sb[12..16].copy_from_slice(&(INODE_SIZE as u32).to_le_bytes());
    sb[16..20].copy_from_slice(&(INODE_LBA as u32).to_le_bytes());
    sb[20..24].copy_from_slice(&(DATA_LBA as u32).to_le_bytes());
    let _ = block::write(0, &sb);
}

fn format(g: &mut Fs) {
    g.inodes = [EMPTY_INODE; MAX_FILES];
    for d in g.data.iter_mut() {
        d.fill(0);
    }
    if g.disk {
        write_super();
        let zero = [0u8; BLOCK];
        for lba in INODE_LBA..DATA_LBA {
            let _ = block::write(lba, &zero);
        }
    }
}

/// Загрузить существующую ФС; вернуть false, если superblock не наш.
fn load(g: &mut Fs) -> bool {
    let mut sb = [0u8; BLOCK];
    if block::read(0, &mut sb).is_err() || &sb[0..4] != b"MKFS" {
        return false;
    }
    let count = u32::from_le_bytes([sb[8], sb[9], sb[10], sb[11]]) as usize;
    let isize_ = u32::from_le_bytes([sb[12], sb[13], sb[14], sb[15]]) as usize;
    let ilba = u32::from_le_bytes([sb[16], sb[17], sb[18], sb[19]]) as u64;
    let dlba = u32::from_le_bytes([sb[20], sb[21], sb[22], sb[23]]) as u64;
    if count != MAX_FILES || isize_ != INODE_SIZE || ilba != INODE_LBA || dlba != DATA_LBA {
        return false;
    }
    let mut sector = [0u8; BLOCK];
    for id in 0..MAX_FILES {
        if id % INODES_PER_SECTOR == 0 {
            if block::read(inode_lba(id), &mut sector).is_err() {
                return false;
            }
        }
        g.inodes[id] = decode_inode(&sector[inode_off(id)..inode_off(id) + INODE_SIZE]);
    }
    for id in 0..MAX_FILES {
        if !g.inodes[id].used {
            continue;
        }
        let blocks = g.inodes[id].size.div_ceil(BLOCK).min(DATA_BLOCKS);
        for b in 0..blocks {
            if block::read(data_lba(id) + b as u64, &mut g.data[id][b * BLOCK..(b + 1) * BLOCK]).is_err() {
                g.inodes[id] = EMPTY_INODE;
                break;
            }
        }
    }
    true
}

/// Инициализировать ФС: смонтировать диск или отформатировать его.
/// Без блочного устройства создаётся пустая ramfs.
pub fn init() -> bool {
    let mut g = FS.lock();
    g.disk = block::present();
    if g.disk {
        if !load(&mut g) {
            crate::kprintln!("fs: no MKFS superblock, formatting {} sectors", block::capacity_sectors());
            format(&mut g);
            crate::kprintln!("fs: mounted empty MKFS (ram+disk)");
        } else {
            crate::kprintln!("fs: mounted MKFS on virtio-blk");
        }
    } else {
        format(&mut g);
        crate::kprintln!("fs: ramfs (no block device)");
    }
    true
}

/// Найти inode по имени.
fn find(g: &Fs, name: &str) -> Option<usize> {
    g.inodes.iter().position(|i| i.used && inode_name(i) == name)
}

fn create_locked(g: &mut Fs, name: &str) -> Result<usize, isize> {
    if let Some(id) = find(g, name) {
        return Ok(id);
    }
    let id = g.inodes.iter().position(|i| !i.used).ok_or(abi::EMFILE)?;
    let mut nb = [0u8; NAME_MAX + 1];
    name_bytes(name, &mut nb)?;
    g.inodes[id] = Inode { used: true, name: nb, size: 0 };
    g.data[id].fill(0);
    sync_inode(g, id);
    Ok(id)
}

/// Открыть/создать файл. `create`/`trunc` — как O_CREAT/O_TRUNC.
pub fn open(name: &str, create: bool, trunc: bool) -> Result<usize, isize> {
    let mut g = FS.lock();
    let id = match find(&g, name) {
        Some(id) => id,
        None if create => create_locked(&mut g, name)?,
        None => return Err(abi::ENOENT),
    };
    if trunc && g.inodes[id].size != 0 {
        g.inodes[id].size = 0;
        g.data[id].fill(0);
        sync_all(&g, id);
    }
    Ok(id)
}

pub fn read(id: usize, off: usize, buf: &mut [u8]) -> Result<usize, isize> {
    let g = FS.lock();
    let ino = g.inodes.get(id).ok_or(abi::EBADF)?;
    if !ino.used || off >= ino.size {
        return Ok(0);
    }
    let n = buf.len().min(ino.size - off);
    buf[..n].copy_from_slice(&g.data[id][off..off + n]);
    Ok(n)
}

pub fn write(id: usize, off: usize, buf: &[u8]) -> Result<usize, isize> {
    if off.checked_add(buf.len()).map_or(true, |end| end > FILE_MAX) {
        return Err(abi::ENOSPC);
    }
    let mut g = FS.lock();
    let old_size = {
        let ino = g.inodes.get(id).ok_or(abi::EBADF)?;
        if !ino.used {
            return Err(abi::EBADF);
        }
        ino.size
    };
    g.data[id][off..off + buf.len()].copy_from_slice(buf);
    if off + buf.len() > old_size {
        g.inodes[id].size = off + buf.len();
    }
    sync_all(&g, id);
    Ok(buf.len())
}

pub fn size(id: usize) -> Option<usize> {
    let g = FS.lock();
    let i = g.inodes.get(id)?;
    if i.used { Some(i.size) } else { None }
}

pub fn stat(id: usize, st: &mut Stat) -> Result<(), isize> {
    let g = FS.lock();
    let i = g.inodes.get(id).ok_or(abi::EBADF)?;
    if !i.used {
        return Err(abi::EBADF);
    }
    *st = Stat::new_reg(id as u64 + 1, i.size as i64, 0o644);
    Ok(())
}

pub fn lookup(name: &str) -> Option<usize> {
    let g = FS.lock();
    find(&g, name)
}

/// Перечислить имена (для shell/getdents). Возвращает число имён.
pub fn list(out: &mut [(&'static str, usize)]) -> usize {
    // Имена живут в статической таблице FS, поэтому 'static; для shell
    // достаточно скопировать их в собственный буфер.
    let g = FS.lock();
    let mut n = 0;
    for (id, ino) in g.inodes.iter().enumerate() {
        if ino.used && n < out.len() {
            let name = inode_name(ino);
            // SAFETY: таблица FS статическая и не освобождает строки.
            let s: &'static str = unsafe { core::mem::transmute::<&str, &'static str>(name) };
            out[n] = (s, id);
            n += 1;
        }
    }
    n
}

/// Имя файла по индексу каталога (0 — первый). Копирует байты в `out`,
/// возвращает длину или 0, если записей больше нет.
pub fn readdir(index: usize, out: &mut [u8]) -> usize {
    let g = FS.lock();
    let mut seen = 0usize;
    for ino in g.inodes.iter() {
        if !ino.used {
            continue;
        }
        if seen == index {
            let name = inode_name(ino).as_bytes();
            let n = name.len().min(out.len());
            out[..n].copy_from_slice(&name[..n]);
            return n;
        }
        seen += 1;
    }
    0
}

/// Удалить файл.
pub fn unlink(name: &str) -> Result<(), isize> {
    let mut g = FS.lock();
    let id = find(&g, name).ok_or(abi::ENOENT)?;
    g.inodes[id] = EMPTY_INODE;
    g.data[id].fill(0);
    sync_inode(&g, id);
    // Старые блоки данных не обнуляем: size=0 делает их недоступными.
    Ok(())
}

static FILE_OBJS: [FsFile; MAX_FILES] = [const { FsFile { id: 0 } }; MAX_FILES];

#[derive(Clone, Copy)]
pub struct FsFile {
    id: u8,
}

/// Статический trait-объект для inode (FileDesc хранит `&'static dyn File`).
pub fn file(id: usize) -> &'static dyn File {
    &FILE_OBJS[id]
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

/// Самотест ФС (не зависит от диска). Создаёт `/.fs-selftest`.
pub fn selftest() -> bool {
    let name = ".fs-selftest";
    let data = b"mkfs selftest\n";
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
        Ok(())
    })();
    match r {
        Ok(()) => {
            crate::kprintln!("fs selftest: create/write/read/stat ok");
            true
        }
        Err(e) => {
            crate::kprintln!("fs selftest: FAILED (errno {})", e);
            false
        }
    }
}
