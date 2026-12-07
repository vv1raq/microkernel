//! VFS stub and file descriptor table.
//!
//! Implements a minimal set of file operations: open/read/write/close/stat.
//! Currently supported:
//! - fd 0/1/2 — console (stdin/stdout/stderr);
//! - /dev/null — swallows writes, returns EOF on read;
//! - /dev/zero — returns zeros on read, swallows writes.

use super::{abi, proc, SysResult};
use crate::config::{self, MAX_FDS_PER_PROC, PAGE_SIZE};
use crate::console;
use crate::sync::SpinLock;

/// File flags (subset of POSIX O_*).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum OpenFlags {
    RDONLY = 0,
    WRONLY = 1,
    RDWR = 2,
    CREATE = 0x40,
    TRUNC = 0x200,
    APPEND = 0x400,
}

/// File mode (subset of POSIX S_IF*).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FileMode {
    IFREG = 0x8000,
    IFDIR = 0x4000,
    IFCHR = 0x2000,
    IFIFO = 0x1000,
}

/// `stat` structure compatible with Linux (simplified).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_mode: u32,
    pub st_nlink: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    pub st_rdev: u64,
    pub st_size: i64,
    pub st_blksize: i64,
    pub st_blocks: i64,
    pub st_atime: i64,
    pub st_atime_nsec: i64,
    pub st_mtime: i64,
    pub st_mtime_nsec: i64,
    pub st_ctime: i64,
    pub st_ctime_nsec: i64,
}

impl Stat {
    fn new_char(ino: u64, rdev: u64, mode: u32) -> Self {
        Self {
            st_dev: 1,
            st_ino: ino,
            st_mode: FileMode::IFCHR as u32 | (mode & 0o777),
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: rdev,
            st_size: 0,
            st_blksize: 4096,
            st_blocks: 0,
            st_atime: 0,
            st_atime_nsec: 0,
            st_mtime: 0,
            st_mtime_nsec: 0,
            st_ctime: 0,
            st_ctime_nsec: 0,
        }
    }

    pub(crate) fn new_dir(ino: u64, size: i64, mode: u32) -> Self {
        let mut st = Self::new_reg(ino, size, mode);
        st.st_mode = FileMode::IFDIR as u32 | (mode & 0o777);
        st
    }

    pub(crate) fn new_reg(ino: u64, size: i64, mode: u32) -> Self {
        Self {
            st_dev: 1,
            st_ino: ino,
            st_mode: FileMode::IFREG as u32 | (mode & 0o777),
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            st_size: size,
            st_blksize: 4096,
            st_blocks: (size + 4095) / 4096,
            st_atime: 0,
            st_atime_nsec: 0,
            st_mtime: 0,
            st_mtime_nsec: 0,
            st_ctime: 0,
            st_ctime_nsec: 0,
        }
    }
}

/// File trait. Implemented by concrete file types (console, null, zero, regular files).
pub trait File: Send + Sync {
    /// Read bytes. Returns the number of bytes read.
    fn read(&self, buf: &mut [u8], offset: &mut usize) -> SysResult<usize>;

    /// Write bytes. Returns the number of bytes written.
    fn write(&self, buf: &[u8], offset: &mut usize) -> SysResult<usize>;

    /// Fill in stat.
    fn stat(&self, st: &mut Stat) -> SysResult<()>;

    /// Seek within the file (offset support).
    fn seek(&self, offset: &mut usize, whence: i32, pos: isize) -> SysResult<usize> {
        match whence {
            0 => { // SEEK_SET
                *offset = pos.max(0) as usize;
            }
            1 => { // SEEK_CUR
                *offset = offset.saturating_add_signed(pos) as usize;
            }
            2 => { // SEEK_END — not supported for simple devices
                return Err(abi::EINVAL);
            }
            _ => return Err(abi::EINVAL),
        }
        Ok(*offset)
    }

    /// Open flags (for permission checks).
    fn flags(&self) -> OpenFlags;

    /// Whether the file is readable.
    fn can_read(&self) -> bool {
        matches!(self.flags(), OpenFlags::RDONLY | OpenFlags::RDWR)
    }

    /// Whether the file is writable.
    fn can_write(&self) -> bool {
        matches!(self.flags(), OpenFlags::WRONLY | OpenFlags::RDWR)
    }
}

/// Open file: a File instance + current offset + flags.
pub struct FileDesc {
    file: &'static dyn File,
    offset: usize,
    flags: OpenFlags,
}

impl FileDesc {
    pub fn new(file: &'static dyn File, flags: OpenFlags) -> Self {
        Self { file, offset: 0, flags }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> SysResult<usize> {
        self.file.read(buf, &mut self.offset)
    }

    pub fn write(&mut self, buf: &[u8]) -> SysResult<usize> {
        self.file.write(buf, &mut self.offset)
    }

    pub fn stat(&self, st: &mut Stat) -> SysResult<()> {
        self.file.stat(st)
    }

    pub fn seek(&mut self, whence: i32, pos: isize) -> SysResult<usize> {
        self.file.seek(&mut self.offset, whence, pos)
    }

    pub fn can_read(&self) -> bool {
        matches!(self.flags, OpenFlags::RDONLY | OpenFlags::RDWR)
    }

    pub fn can_write(&self) -> bool {
        matches!(self.flags, OpenFlags::WRONLY | OpenFlags::RDWR)
    }
}

/// Per-process file descriptor table.
pub struct FdTable {
    entries: [Option<FileDesc>; MAX_FDS_PER_PROC],
}

impl FdTable {
    pub const fn new() -> Self {
        Self {
            entries: [const { None }; MAX_FDS_PER_PROC],
        }
    }

    /// Find the first free slot.
    fn alloc_fd(&mut self) -> Option<usize> {
        self.entries.iter().position(|e| e.is_none())
    }

    /// Insert a descriptor and return the fd.
    pub fn insert(&mut self, desc: FileDesc) -> SysResult<usize> {
        let fd = self.alloc_fd().ok_or(abi::EMFILE)?;
        self.entries[fd] = Some(desc);
        Ok(fd)
    }

    /// Get a mutable reference to the descriptor.
    pub fn get_mut(&mut self, fd: usize) -> SysResult<&mut FileDesc> {
        if fd >= MAX_FDS_PER_PROC {
            return Err(abi::EBADF);
        }
        self.entries[fd].as_mut().ok_or(abi::EBADF)
    }

    /// Remove a descriptor.
    pub fn remove(&mut self, fd: usize) -> SysResult<FileDesc> {
        if fd >= MAX_FDS_PER_PROC {
            return Err(abi::EBADF);
        }
        self.entries[fd].take().ok_or(abi::EBADF)
    }

    /// Clone the table (for fork — not used yet, but keep the stub).
    pub fn dup(&self, old_fd: usize, _new_fd: Option<usize>) -> SysResult<usize> {
        if old_fd >= MAX_FDS_PER_PROC {
            return Err(abi::EBADF);
        }
        let _ = self.entries[old_fd].as_ref().ok_or(abi::EBADF)?;
        // Cannot clone without Arc — return an error for now.
        // Add Arc<dyn File> to FileDesc if needed.
        Err(abi::ENOSYS)
    }
}

/// Console file (stdin/stdout/stderr).
pub struct ConsoleFile;

impl ConsoleFile {
    pub fn new(_flags: OpenFlags) -> &'static Self {
        static INST: SpinLock<Option<ConsoleFile>> = SpinLock::new(None);
        let mut g = INST.lock();
        if g.is_none() {
            *g = Some(ConsoleFile);
        }
        // A reference to a static — safe because we never move the value.
        unsafe { core::mem::transmute(g.as_ref().unwrap()) }
    }
}

impl File for ConsoleFile {
    fn read(&self, buf: &mut [u8], _offset: &mut usize) -> SysResult<usize> {
        // stdin does not block in the kernel: the shell gets EAGAIN and yields,
        // otherwise the syscall would hold PROC_LOCK while waiting for input.
        if buf.is_empty() {
            return Ok(0);
        }
        match crate::console::read_byte() {
            Some(b) => {
                buf[0] = b;
                Ok(1)
            }
            None => {
                // Fallback polling: if the UART IRQ did not arrive (or the GIC
                // has not delivered it yet), take bytes directly from the FIFO.
                let _ = crate::console::uart::poll_rx();
                match crate::console::read_byte() {
                    Some(b) => {
                        buf[0] = b;
                        Ok(1)
                    }
                    None => Err(abi::EAGAIN),
                }
            }
        }
    }

    fn write(&self, buf: &[u8], _offset: &mut usize) -> SysResult<usize> {
        console::write_bytes(buf);
        Ok(buf.len())
    }

    fn stat(&self, st: &mut Stat) -> SysResult<()> {
        *st = Stat::new_char(1, 0x0005, 0o666); // tty
        Ok(())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::RDWR // FileDesc checks the actual flags
    }
}

/// /dev/null — swallows writes, returns EOF on read.
pub struct NullFile;

impl NullFile {
    pub fn new() -> &'static Self {
        static INST: SpinLock<Option<NullFile>> = SpinLock::new(None);
        let mut g = INST.lock();
        if g.is_none() {
            *g = Some(NullFile);
        }
        unsafe { core::mem::transmute(g.as_ref().unwrap()) }
    }
}

impl File for NullFile {
    fn read(&self, _buf: &mut [u8], _offset: &mut usize) -> SysResult<usize> {
        Ok(0) // EOF
    }

    fn write(&self, buf: &[u8], _offset: &mut usize) -> SysResult<usize> {
        Ok(buf.len()) // swallow everything
    }

    fn stat(&self, st: &mut Stat) -> SysResult<()> {
        *st = Stat::new_char(2, 0x0003, 0o666); // /dev/null
        Ok(())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::RDWR
    }
}

/// /dev/zero — returns zeros on read, swallows writes.
pub struct ZeroFile;

impl ZeroFile {
    pub fn new() -> &'static Self {
        static INST: SpinLock<Option<ZeroFile>> = SpinLock::new(None);
        let mut g = INST.lock();
        if g.is_none() {
            *g = Some(ZeroFile);
        }
        unsafe { core::mem::transmute(g.as_ref().unwrap()) }
    }
}

impl File for ZeroFile {
    fn read(&self, buf: &mut [u8], _offset: &mut usize) -> SysResult<usize> {
        buf.fill(0);
        Ok(buf.len())
    }

    fn write(&self, buf: &[u8], _offset: &mut usize) -> SysResult<usize> {
        Ok(buf.len())
    }

    fn stat(&self, st: &mut Stat) -> SysResult<()> {
        *st = Stat::new_char(3, 0x0005, 0o666); // /dev/zero
        Ok(())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::RDWR
    }
}

/// Parse open flags from the user int.
fn parse_open_flags(flags: u32) -> SysResult<OpenFlags> {
    let access = flags & 3;
    let base = match access {
        0 => OpenFlags::RDONLY,
        1 => OpenFlags::WRONLY,
        2 => OpenFlags::RDWR,
        _ => return Err(abi::EINVAL),
    };
    // O_CREAT, O_TRUNC, O_APPEND — ignored for special files for now,
    // but checked for conflicts.
    Ok(base)
}

/// Open a file by path. Special files — `/dev/*`, everything else — EXT2 (flat
/// names in the root, subdirectories not yet supported).
fn vfs_open(path: &str, flags: u32) -> SysResult<FileDesc> {
    let oflags = parse_open_flags(flags)?;
    let file: &'static dyn File = match path {
        "/dev/console" | "/dev/tty" => ConsoleFile::new(oflags),
        "/dev/null" => NullFile::new(),
        "/dev/zero" => ZeroFile::new(),
        _ => {
            let name = path.strip_prefix('/').unwrap_or(path);
            if name.is_empty() {
                return Err(abi::EISDIR);
            }
            let create = flags & 0x40 != 0; // O_CREAT
            let trunc = flags & 0x200 != 0; // O_TRUNC
            let id = crate::fs::open(path, create, trunc)?;
            crate::fs::file(id)
        }
    };
    Ok(FileDesc::new(file, oflags))
}

/// Read a C string from user memory without crossing page boundaries
/// (the VMA exists per page). Returns the length without `\0`.
fn read_user_cstr(pid: u16, va: usize, out: &mut [u8]) -> SysResult<usize> {
    let mut total = 0usize;
    while total < out.len() {
        let page_left = PAGE_SIZE - ((va + total) & (PAGE_SIZE - 1));
        let n = (out.len() - total).min(page_left).min(256);
        proc::with_sys(pid, |p| p.read_user_checked(va + total, &mut out[total..total + n]))?;
        for i in 0..n {
            if out[total + i] == 0 {
                return Ok(total + i);
            }
        }
        total += n;
    }
    Err(abi::ENAMETOOLONG)
}

/// Syscall: open(path_va, flags, mode) -> fd.
pub fn sys_open(path_va: usize, flags: u32, _mode: u32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if path_va == 0 {
        return Err(abi::EFAULT);
    }
    let mut path_buf = [0u8; config::FS_MAX_PATH_LEN];
    let len = read_user_cstr(pid, path_va, &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..len]).map_err(|_| abi::EINVAL)?;

    let desc = vfs_open(path, flags)?;
    let fd = proc::with_sys(pid, |p| p.fd_table_mut().insert(desc))?;
    Ok(fd as isize)
}

/// Syscall: read(fd, buf_va, len) -> len.
pub fn sys_read(fd: usize, buf_va: usize, len: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if len > 64 * 1024 {
        return Err(abi::EINVAL);
    }
    let mut buf = [0u8; 256];
    let mut total = 0;
    let mut remaining = len;
    let mut off = 0;

    while remaining > 0 {
        let n = remaining.min(buf.len());
        let read_n = proc::with_sys(pid, |p| {
            let desc = p.fd_table_mut().get_mut(fd)?;
            if !desc.can_read() {
                return Err(abi::EBADF);
            }
            desc.read(&mut buf[..n])
        })?;
        if read_n == 0 {
            break; // EOF
        }
        proc::with_sys(pid, |p| p.write_user_checked(buf_va + off, &buf[..read_n]))?;
        off += read_n;
        total += read_n;
        remaining -= read_n;
        if read_n < n {
            break; // short read
        }
    }
    Ok(total as isize)
}

/// Syscall: write(fd, buf_va, len) -> len.
pub fn sys_write(fd: usize, buf_va: usize, len: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if len > 64 * 1024 {
        return Err(abi::EINVAL);
    }
    let mut buf = [0u8; 256];
    let mut total = 0;
    let mut remaining = len;
    let mut off = 0;

    while remaining > 0 {
        let n = remaining.min(buf.len());
        proc::with_sys(pid, |p| p.read_user_checked(buf_va + off, &mut buf[..n]))?;
        let written = proc::with_sys(pid, |p| {
            let desc = p.fd_table_mut().get_mut(fd)?;
            if !desc.can_write() {
                return Err(abi::EBADF);
            }
            desc.write(&buf[..n])
        })?;
        off += written;
        total += written;
        remaining -= written;
        if written < n {
            return Err(abi::EIO);
        }
    }
    Ok(total as isize)
}

/// Syscall: close(fd) -> 0.
pub fn sys_close(fd: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    proc::with_sys(pid, |p| p.fd_table_mut().remove(fd))?;
    Ok(0)
}

/// Syscall: stat(path_va, stat_va) -> 0.
pub fn sys_stat(path_va: usize, stat_va: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if path_va == 0 || stat_va == 0 {
        return Err(abi::EFAULT);
    }
    let mut path_buf = [0u8; config::FS_MAX_PATH_LEN];
    let len = read_user_cstr(pid, path_va, &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..len]).map_err(|_| abi::EINVAL)?;

    let mut st = Stat::default();
    if path.starts_with("/dev/") {
        let desc = vfs_open(path, 0)?;
        desc.stat(&mut st)?;
    } else {
        let id = crate::fs::lookup(path).ok_or(abi::ENOENT)?;
        crate::fs::stat(id, &mut st)?;
    }

    let bytes = unsafe {
        core::slice::from_raw_parts(
            &st as *const Stat as *const u8,
            core::mem::size_of::<Stat>(),
        )
    };
    proc::with_sys(pid, |p| p.write_user_checked(stat_va, bytes))?;
    Ok(0)
}

/// Syscall: fstat(fd, stat_va) -> 0.
pub fn sys_fstat(fd: usize, stat_va: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if stat_va == 0 {
        return Err(abi::EFAULT);
    }
    let mut st = Stat::default();
    proc::with_sys(pid, |p| {
        let desc = p.fd_table_mut().get_mut(fd)?;
        desc.stat(&mut st)
    })?;

    let bytes = unsafe {
        core::slice::from_raw_parts(
            &st as *const Stat as *const u8,
            core::mem::size_of::<Stat>(),
        )
    };
    proc::with_sys(pid, |p| p.write_user_checked(stat_va, bytes))?;
    Ok(0)
}

/// Syscall: lseek(fd, offset, whence) -> new_offset.
pub fn sys_lseek(fd: usize, offset: isize, whence: i32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let new_off = proc::with_sys(pid, |p| {
        let desc = p.fd_table_mut().get_mut(fd)?;
        desc.seek(whence, offset)
    })?;
    Ok(new_off as isize)
}

/// `unlink(path) -> 0`.
pub fn sys_unlink(path_va: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut path_buf = [0u8; config::FS_MAX_PATH_LEN];
    let len = read_user_cstr(pid, path_va, &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..len]).map_err(|_| abi::EINVAL)?;
    if path.is_empty() || path == "/" || path.starts_with("/dev/") {
        return Err(abi::EINVAL);
    }
    crate::fs::unlink(path)?;
    Ok(0)
}

/// `mkdir(path) -> 0`.
pub fn sys_mkdir(path_va: usize, _mode: u32) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut path_buf = [0u8; config::FS_MAX_PATH_LEN];
    let len = read_user_cstr(pid, path_va, &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..len]).map_err(|_| abi::EINVAL)?;
    crate::fs::mkdir(path)?;
    Ok(0)
}

/// `rmdir(path) -> 0`.
pub fn sys_rmdir(path_va: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    let mut path_buf = [0u8; config::FS_MAX_PATH_LEN];
    let len = read_user_cstr(pid, path_va, &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..len]).map_err(|_| abi::EINVAL)?;
    crate::fs::rmdir(path)?;
    Ok(0)
}

/// `readdir(index, name_va, len) -> name_len | 0`.
pub fn sys_readdir_path(path_va: usize, index: usize, name_va: usize, len: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if name_va == 0 || len == 0 || len > config::FS_MAX_NAME_LEN {
        return Err(abi::EINVAL);
    }
    let mut path_buf = [0u8; config::FS_MAX_PATH_LEN];
    let plen = read_user_cstr(pid, path_va, &mut path_buf)?;
    let path = core::str::from_utf8(&path_buf[..plen]).map_err(|_| abi::EINVAL)?;
    let mut buf = [0u8; config::FS_MAX_NAME_LEN];
    let n = crate::fs::readdir_path(path, index, &mut buf[..len])?;
    if n == 0 {
        return Ok(0);
    }
    proc::with_sys(pid, |p| p.write_user_checked(name_va, &buf[..n]))?;
    Ok(n as isize)
}

pub fn sys_readdir(index: usize, name_va: usize, len: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if name_va == 0 || len == 0 || len > config::FS_MAX_NAME_LEN {
        return Err(abi::EINVAL);
    }
    let mut buf = [0u8; config::FS_MAX_NAME_LEN];
    let n = crate::fs::readdir(index, &mut buf[..len]);
    if n == 0 {
        return Ok(0);
    }
    proc::with_sys(pid, |p| p.write_user_checked(name_va, &buf[..n]))?;
    Ok(n as isize)
}

/// Initialize standard descriptors (0, 1, 2) for a new process.
pub fn init_std_fds(pid: u16) -> SysResult<()> {
    proc::with_sys(pid, |p| -> SysResult<()> {
        // stdin
        p.fd_table_mut().insert(FileDesc::new(ConsoleFile::new(OpenFlags::RDONLY), OpenFlags::RDONLY))?;
        // stdout
        p.fd_table_mut().insert(FileDesc::new(ConsoleFile::new(OpenFlags::WRONLY), OpenFlags::WRONLY))?;
        // stderr
        p.fd_table_mut().insert(FileDesc::new(ConsoleFile::new(OpenFlags::WRONLY), OpenFlags::WRONLY))?;
        Ok(())
    })
}