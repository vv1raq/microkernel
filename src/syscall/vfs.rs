//! VFS-заготовка и таблица файловых дескрипторов.
//!
//! Реализует минимальный набор файловых операций: open/read/write/close/stat.
//! На данный момент поддерживаются:
//! - fd 0/1/2 — консоль (stdin/stdout/stderr);
//! - /dev/null — поглощает запись, возвращает EOF на чтение;
//! - /dev/zero — выдаёт нули при чтении, поглощает запись.

use super::{abi, proc, SysResult};
use crate::config::{self, MAX_FDS_PER_PROC, PAGE_SIZE};
use crate::console;
use crate::mm::aspace::{PROT_READ, PROT_WRITE};
use crate::sync::SpinLock;
use core::fmt;

/// Файловые флаги (подмножество POSIX O_*).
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

/// Режим файла (подмножество POSIX S_IF*).
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum FileMode {
    IFREG = 0x8000,
    IFCHR = 0x2000,
    IFIFO = 0x1000,
}

/// `stat` структура, совместимая с Linux (упрощённо).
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

/// Трейт файла. Реализуется конкретными типами файлов (консоль, null, zero, регулярные файлы).
pub trait File: Send + Sync {
    /// Прочитать байты. Возвращает число прочитанных байт.
    fn read(&self, buf: &mut [u8], offset: &mut usize) -> SysResult<usize>;

    /// Записать байты. Возвращает число записанных байт.
    fn write(&self, buf: &[u8], offset: &mut usize) -> SysResult<usize>;

    /// Заполнить stat.
    fn stat(&self, st: &mut Stat) -> SysResult<()>;

    /// Файлseek (поддержка offset).
    fn seek(&self, offset: &mut usize, whence: i32, pos: isize) -> SysResult<usize> {
        match whence {
            0 => { // SEEK_SET
                *offset = pos.max(0) as usize;
            }
            1 => { // SEEK_CUR
                *offset = offset.saturating_add_signed(pos) as usize;
            }
            2 => { // SEEK_END — для простых устройств не поддерживаем
                return Err(abi::EINVAL);
            }
            _ => return Err(abi::EINVAL),
        }
        Ok(*offset)
    }

    /// Флаги открытия (для проверки прав).
    fn flags(&self) -> OpenFlags;

    /// Можно ли читать из файла.
    fn can_read(&self) -> bool {
        matches!(self.flags(), OpenFlags::RDONLY | OpenFlags::RDWR)
    }

    /// Можно ли писать в файл.
    fn can_write(&self) -> bool {
        matches!(self.flags(), OpenFlags::WRONLY | OpenFlags::RDWR)
    }
}

/// Открытый файл: инстанс File + текущий offset + флаги.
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

/// Таблица файловых дескрипторов процесса.
pub struct FdTable {
    entries: [Option<FileDesc>; MAX_FDS_PER_PROC],
}

impl FdTable {
    pub const fn new() -> Self {
        Self {
            entries: [const { None }; MAX_FDS_PER_PROC],
        }
    }

    /// Найти первый свободный слот.
    fn alloc_fd(&mut self) -> Option<usize> {
        self.entries.iter().position(|e| e.is_none())
    }

    /// Вставить дескриптор, вернуть fd.
    pub fn insert(&mut self, desc: FileDesc) -> SysResult<usize> {
        let fd = self.alloc_fd().ok_or(abi::EMFILE)?;
        self.entries[fd] = Some(desc);
        Ok(fd)
    }

    /// Получить mut-ссылку на дескриптор.
    pub fn get_mut(&mut self, fd: usize) -> SysResult<&mut FileDesc> {
        if fd >= MAX_FDS_PER_PROC {
            return Err(abi::EBADF);
        }
        self.entries[fd].as_mut().ok_or(abi::EBADF)
    }

    /// Удалить дескриптор.
    pub fn remove(&mut self, fd: usize) -> SysResult<FileDesc> {
        if fd >= MAX_FDS_PER_PROC {
            return Err(abi::EBADF);
        }
        self.entries[fd].take().ok_or(abi::EBADF)
    }

    /// Клонировать таблицу (для fork — пока не используется, но оставляем заготовку).
    pub fn dup(&self, old_fd: usize, _new_fd: Option<usize>) -> SysResult<usize> {
        if old_fd >= MAX_FDS_PER_PROC {
            return Err(abi::EBADF);
        }
        let _ = self.entries[old_fd].as_ref().ok_or(abi::EBADF)?;
        // Нельзя клонировать без Arc — пока возвращаем ошибку.
        // При необходимости добавить Arc<dyn File> в FileDesc.
        Err(abi::ENOSYS)
    }
}

/// Консольный файл (stdin/stdout/stderr).
pub struct ConsoleFile;

impl ConsoleFile {
    pub fn new(_flags: OpenFlags) -> &'static Self {
        static INST: SpinLock<Option<ConsoleFile>> = SpinLock::new(None);
        let mut g = INST.lock();
        if g.is_none() {
            *g = Some(ConsoleFile);
        }
        // Ссылка на static — безопасно, так как мы никогда не двигаем значение.
        unsafe { core::mem::transmute(&*g.as_ref().unwrap()) }
    }
}

impl File for ConsoleFile {
    fn read(&self, buf: &mut [u8], _offset: &mut usize) -> SysResult<usize> {
        // stdin не блокируется в ядре: шелл получает EAGAIN и делает yield,
        // иначе syscall держал бы PROC_LOCK во время ожидания ввода.
        if buf.is_empty() {
            return Ok(0);
        }
        match crate::console::read_byte() {
            Some(b) => {
                buf[0] = b;
                Ok(1)
            }
            None => {
                // Резервный polling: если IRQ UART не пришёл (или GIC ещё не
                // доставил его), забираем байты из FIFO напрямую.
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
        OpenFlags::RDWR // FileDesc проверяет реальные флаги
    }
}

/// /dev/null — поглощает запись, возвращает EOF на чтение.
pub struct NullFile;

impl NullFile {
    pub fn new() -> &'static Self {
        static INST: SpinLock<Option<NullFile>> = SpinLock::new(None);
        let mut g = INST.lock();
        if g.is_none() {
            *g = Some(NullFile);
        }
        unsafe { core::mem::transmute(&*g.as_ref().unwrap()) }
    }
}

impl File for NullFile {
    fn read(&self, _buf: &mut [u8], _offset: &mut usize) -> SysResult<usize> {
        Ok(0) // EOF
    }

    fn write(&self, buf: &[u8], _offset: &mut usize) -> SysResult<usize> {
        Ok(buf.len()) // поглощаем всё
    }

    fn stat(&self, st: &mut Stat) -> SysResult<()> {
        *st = Stat::new_char(2, 0x0003, 0o666); // /dev/null
        Ok(())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::RDWR
    }
}

/// /dev/zero — выдаёт нули при чтении, поглощает запись.
pub struct ZeroFile;

impl ZeroFile {
    pub fn new() -> &'static Self {
        static INST: SpinLock<Option<ZeroFile>> = SpinLock::new(None);
        let mut g = INST.lock();
        if g.is_none() {
            *g = Some(ZeroFile);
        }
        unsafe { core::mem::transmute(&*g.as_ref().unwrap()) }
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

/// Разбор флагов open из пользовательского int.
fn parse_open_flags(flags: u32) -> SysResult<OpenFlags> {
    let access = flags & 3;
    let base = match access {
        0 => OpenFlags::RDONLY,
        1 => OpenFlags::WRONLY,
        2 => OpenFlags::RDWR,
        _ => return Err(abi::EINVAL),
    };
    // O_CREAT, O_TRUNC, O_APPEND — пока игнорируем для спец. файлов,
    // но проверяем на конфликты.
    Ok(base)
}

/// Открыть файл по пути. Спецфайлы — `/dev/*`, остальное — MKFS (плоские
/// имена в корне, подкаталоги пока не поддерживаются).
fn vfs_open(path: &str, flags: u32) -> SysResult<FileDesc> {
    let oflags = parse_open_flags(flags)?;
    let file: &'static dyn File = match path {
        "/dev/console" | "/dev/tty" => ConsoleFile::new(oflags),
        "/dev/null" => NullFile::new(),
        "/dev/zero" => ZeroFile::new(),
        _ => {
            // Абсолютный и относительный путь эквивалентны: ФС плоская.
            let name = path.strip_prefix('/').unwrap_or(path);
            if name.is_empty() || name.contains('/') {
                return Err(abi::ENOENT);
            }
            let create = flags & 0x40 != 0; // O_CREAT
            let trunc = flags & 0x200 != 0; // O_TRUNC
            let id = crate::fs::open(name, create, trunc)?;
            crate::fs::file(id)
        }
    };
    Ok(FileDesc::new(file, oflags))
}

/// Прочитать C-строку из пользовательской памяти, не выходя за границы
/// страницы (VMA существует постранично). Возвращает длину без `\0`.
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
            break; // короткое чтение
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

    let desc = vfs_open(path, 0)?; // флаги не важны для stat
    let mut st = Stat::default();
    desc.stat(&mut st)?;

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
    let name = path.strip_prefix('/').unwrap_or(path);
    if name.is_empty() || name.contains('/') || path.starts_with("/dev/") {
        return Err(abi::EINVAL);
    }
    crate::fs::unlink(name)?;
    Ok(0)
}

/// `readdir(index, name_va, len) -> name_len | 0`.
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

/// Инициализация стандартных дескрипторов (0, 1, 2) для нового процесса.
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