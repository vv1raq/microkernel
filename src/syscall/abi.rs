//! System call ABI.
//!
//! Convention: `svc #0`, call number in `x8`, arguments in `x0..x5`,
//! result (or `-errno`) in `x0`. The kernel preserves registers `x1..x30`.
//!
//! The shm call numbers were chosen from a free range; futex follows the
//! spirit of Linux (`SYS_FUTEX = 98`, WAIT/WAKE operations).
#![allow(dead_code)]

// ---- shm ----
/// `shm_create(pages) -> handle`
pub const SYS_SHM_CREATE: u64 = 64;
/// `shm_map(handle, hint_va, prot) -> va` (`hint_va = 0` — pick an address)
pub const SYS_SHM_MAP: u64 = 65;
/// `shm_unmap(va) -> 0`
pub const SYS_SHM_UNMAP: u64 = 66;
/// `shm_close(handle) -> 0`
pub const SYS_SHM_CLOSE: u64 = 67;

// ---- capability / IPC ----
/// `endpoint_create(rights) -> handle`
pub const SYS_ENDPOINT_CREATE: u64 = 72;
/// `endpoint_close(handle) -> 0`
pub const SYS_ENDPOINT_CLOSE: u64 = 73;
/// `send(handle, words, buf_va, wait) -> 0` (`wait`: 0=Poll, 1=Forever, >=2=ticks)
pub const SYS_SEND: u64 = 74;
/// `recv(handle, wait, buf_va, buf_len) -> words` (0 on error)
pub const SYS_RECV: u64 = 75;
/// `call(handle, words, buf_va, wait) -> reply_words` (0 on error)
pub const SYS_CALL: u64 = 76;
/// `reply(words, buf_va) -> 0` (reply to the current thread's last `call`)
pub const SYS_REPLY: u64 = 77;
/// `cap_dup(handle, rights) -> handle`
pub const SYS_CAP_DUP: u64 = 78;
/// `cap_mint(handle, rights, badge) -> handle`
pub const SYS_CAP_MINT: u64 = 79;
/// `cap_transfer(handle, dst_pid, rights, mv) -> 0`
/// `dst_pid` — receiving process (capabilities live in the process's CSpace).
pub const SYS_CAP_TRANSFER: u64 = 80;
/// `cap_revoke(handle) -> 0`
pub const SYS_CAP_REVOKE: u64 = 81;
// ---- process and thread lifecycle ----
/// `process_create(image_va, image_len) -> pid`
/// Creates a process with code at `USER_CODE_BASE` (RX); it has no threads.
/// The calling process becomes the parent (or the kernel for a kernel thread).
pub const SYS_PROCESS_CREATE: u64 = 82;
/// `thread_create(pid, entry, arg, stack_top) -> tid`
/// `entry = 0` — `USER_CODE_BASE`, `stack_top = 0` — automatic stack.
pub const SYS_THREAD_CREATE: u64 = 83;
/// `wait(pid, status_va, wait) -> pid` (`wait`: 0=Poll, 1=Forever, >=2=ticks)
/// `pid == WAIT_ANY` — wait for any child. Writes the process's exit code
/// (i64) to `status_va` if it is non-zero.
pub const SYS_WAIT: u64 = 84;
/// `kill(pid, status) -> 0` — terminate a process (itself or a child).
pub const SYS_KILL: u64 = 85;
/// `getpid() -> pid`
pub const SYS_GETPID: u64 = 86;
/// `gettid() -> tid`
pub const SYS_GETTID: u64 = 87;
/// `exit_group(status) -> !` — terminate all threads of the current process.
pub const SYS_EXIT_GROUP: u64 = 88;

/// `pid` value for `wait` meaning "any child".
pub const WAIT_ANY: u64 = u16::MAX as u64;
// ---- mmap flags (Linux-compatible subset) ----
/// MAP_SHARED — the mapping is shared between processes.
pub const MAP_SHARED: u64 = 0x01;
/// MAP_PRIVATE — copy-on-write (for files; anonymous memory is always private).
pub const MAP_PRIVATE: u64 = 0x02;
/// MAP_FIXED — use the exact address `hint` instead of choosing automatically.
pub const MAP_FIXED: u64 = 0x10;
/// MAP_ANONYMOUS — anonymous memory (not a file).
pub const MAP_ANONYMOUS: u64 = 0x20;
/// MAP_ANON — alias for MAP_ANONYMOUS.
pub const MAP_ANON: u64 = 0x20;

/// `mmap(addr, len, prot, flags, fd, offset) -> va` (Linux ABI subset).
/// `flags` must contain MAP_ANONYMOUS (file mappings are not supported).
/// `addr = 0` — automatic address selection, otherwise a hint (or exact with MAP_FIXED).
/// Returns the chosen VA or -errno.
pub const SYS_MMAP: u64 = 68;
/// `munmap(va, len) -> 0`
pub const SYS_MUNMAP: u64 = 69;
/// `mprotect(va, len, prot) -> 0`
pub const SYS_MPROTECT: u64 = 111;
/// `brk(addr) -> old_brk` — change/read the heap limit.
/// `addr = 0` — return the current brk, otherwise set a new limit (aligned up).
pub const SYS_BRK: u64 = 112;
/// `sbrk(delta) -> old_brk` — move the heap limit by `delta` bytes
/// (negative — shrink). Returns the previous brk or -errno.
pub const SYS_SBRK: u64 = 113;

// ---- time ----
/// `clock_gettime(clockid, ts_va) -> 0`; `ts_va` — `struct timespec`
/// `{ i64 tv_sec; i64 tv_nsec; }`.
pub const SYS_CLOCK_GETTIME: u64 = 114;
/// `nanosleep(req_va, rem_va) -> 0`; `req`/`rem` — `struct timespec`.
pub const SYS_NANOSLEEP: u64 = 115;

// Clock identifiers (Linux).
pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;
pub const CLOCK_MONOTONIC_RAW: u64 = 4;
pub const CLOCK_BOOTTIME: u64 = 7;

// ---- port (asynchronous message queue) ----
/// `port_create(rights) -> handle`
pub const SYS_PORT_CREATE: u64 = 116;
/// `port_send(handle, words, buf_va, wait) -> 0`
pub const SYS_PORT_SEND: u64 = 117;
/// `port_recv(handle, wait, buf_va, buf_len) -> words`
pub const SYS_PORT_RECV: u64 = 118;
/// `port_pending(handle) -> count`
pub const SYS_PORT_PENDING: u64 = 119;

// ---- notification (notifications/events) ----
/// `notify_create(rights) -> handle`
pub const SYS_NOTIFY_CREATE: u64 = 120;
/// `notify_signal(handle, bits) -> 0` — set bits (logical OR)
pub const SYS_NOTIFY_SIGNAL: u64 = 121;
/// `notify_wait(handle, mask, wait) -> bits` — wait for and clear bits
pub const SYS_NOTIFY_WAIT: u64 = 122;
/// `cap_info(handle, info_va) -> 0` — capability information (6 × u64)
pub const SYS_CAP_INFO: u64 = 123;

// ---- devices / IRQ (user-space drivers) ----
/// `device_create(base, size, irq) -> handle` — capability for an MMIO window and INTID.
pub const SYS_DEVICE_CREATE: u64 = 124;
/// `device_map(handle, hint_va, prot) -> va` — map MMIO as device memory.
pub const SYS_DEVICE_MAP: u64 = 125;
/// `irq_register(handle) -> intid` — make the current thread the IRQ handler.
pub const SYS_IRQ_REGISTER: u64 = 126;
/// `irq_wait(handle) -> 0` — wait for an interrupt and re-enable it.
pub const SYS_IRQ_WAIT: u64 = 127;
/// `irq_unregister(handle) -> 0`
pub const SYS_IRQ_UNREGISTER: u64 = 128;
/// `write(fd, buf, len) -> len` (fd 1/2 — console)
pub const SYS_WRITE: u64 = 70;

// ---- VFS / file descriptors ----
/// `open(path, flags, mode) -> fd`
pub const SYS_OPEN: u64 = 89;
/// `read(fd, buf, len) -> len`
pub const SYS_READ: u64 = 90;
/// `close(fd) -> 0`
pub const SYS_CLOSE: u64 = 91;
/// `stat(path, statbuf) -> 0`
pub const SYS_STAT: u64 = 92;
/// `fstat(fd, statbuf) -> 0`
pub const SYS_FSTAT: u64 = 109;
/// `lseek(fd, offset, whence) -> new_offset`
pub const SYS_LSEEK: u64 = 110;

// ---- futex ----
/// `futex(uaddr, op, val, timeout_ticks) -> 0 | number woken`
pub const SYS_FUTEX: u64 = 98;
pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;

// ---- signals and fault policy ----
/// `signal(signum, handler_va, flags) -> old_handler`.
/// `handler = 0` — SIG_DFL (terminate the process, status 128+signum),
/// `handler = 1` — SIG_IGN.
pub const SYS_SIGNAL: u64 = 130;
/// Return from a signal handler (called by the kernel trampoline).
pub const SYS_SIGRETURN: u64 = 131;
/// `unlink(path) -> 0`
pub const SYS_UNLINK: u64 = 132;
/// `readdir(index, name_va, len) -> name_len | 0` — file name in the EXT2 root.
pub const SYS_READDIR: u64 = 133;
/// `input_read(buf_va, max_events) -> count`. Event:
/// `{ u32 x, y, pressure, id, down, reserved }` (24 bytes).
pub const SYS_INPUT_READ: u64 = 134;
/// `mkdir(path, mode) -> 0`
pub const SYS_MKDIR: u64 = 135;
/// `rmdir(path) -> 0`
pub const SYS_RMDIR: u64 = 136;
/// `readdir_path(path, index, name_va, len) -> name_len | 0`
pub const SYS_READDIR_PATH: u64 = 137;

// ---- framebuffer (registered `simple-framebuffer`) ----
/// `fb_create() -> handle` — capability for the exact boot framebuffer region.
/// Fails with `ENODEV` when the DTB did not describe a valid framebuffer.
pub const SYS_FB_CREATE: u64 = 138;
/// `fb_info(handle, info_va) -> 0` — write `struct FbInfo` (40 bytes):
///
/// ```c
/// struct FbInfo {          /* little-endian, no padding */
///     uint64_t pa;         /*   0: physical base (page-aligned) */
///     uint64_t size;       /*   8: mapped byte length (page-aligned) */
///     uint32_t width;      /*  16: visible width in pixels */
///     uint32_t height;     /*  20: visible height in rows */
///     uint32_t stride;     /*  24: bytes per row (>= width * bpp / 8) */
///     uint32_t format;     /*  28: FB_FMT_* */
///     uint32_t bpp;        /*  32: bits per pixel (16/24/32) */
///     uint32_t flags;      /*  36: must be 0 */
/// };
/// ```
pub const SYS_FB_INFO: u64 = 139;
/// `fb_map(handle, hint_va, prot) -> va` — map the whole registered region
/// with `PhysMemAttr::NormalNc`. `prot` is `PROT_READ`/`PROT_WRITE`;
/// `PROT_EXEC` is rejected. Unmap with `munmap(va, FbInfo.size)`.
pub const SYS_FB_MAP: u64 = 140;

// `FbInfo.format` values (mirror `crate::fb::PixelFormat`).
pub const FB_FMT_UNKNOWN: u32 = 0;
pub const FB_FMT_A8R8G8B8: u32 = 1;
pub const FB_FMT_X8R8G8B8: u32 = 2;
pub const FB_FMT_A8B8G8R8: u32 = 3;
pub const FB_FMT_X8B8G8R8: u32 = 4;
pub const FB_FMT_R5G6B5: u32 = 5;
pub const FB_FMT_X1R5G5B5: u32 = 6;
pub const FB_FMT_A1R5G5B5: u32 = 7;
pub const FB_FMT_R8G8B8: u32 = 8;

pub const SIGHUP: u32 = 1;
pub const SIGINT: u32 = 2;
pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGBUS: u32 = 7;
pub const SIGFPE: u32 = 8;
pub const SIGKILL: u32 = 9;
pub const SIGSEGV: u32 = 11;
pub const SIGTERM: u32 = 15;

pub const SIG_DFL: u64 = 0;
pub const SIG_IGN: u64 = 1;

// ---- misc ----
/// `yield() -> 0`. Previously collided with SYS_DEVICE_CREATE (124) — moved
/// to a free number.
pub const SYS_YIELD: u64 = 71;
pub const SYS_EXIT: u64 = 93;

// ---- errno (positive values; -errno is returned to user space) ----
pub const EPERM: isize = 1;
pub const ESRCH: isize = 3;
pub const EBADF: isize = 9;
pub const ECHILD: isize = 10;
pub const EAGAIN: isize = 11;
pub const ENOMEM: isize = 12;
pub const EACCES: isize = 13;
pub const EFAULT: isize = 14;
pub const EBUSY: isize = 16;
pub const EEXIST: isize = 17;
pub const ENOTDIR: isize = 20;
pub const EISDIR: isize = 21;
pub const EFBIG: isize = 27;
pub const EINVAL: isize = 22;
pub const EMFILE: isize = 24;
pub const ENOSPC: isize = 28;
pub const ENOSYS: isize = 38;
pub const ENOTEMPTY: isize = 39;
pub const ETIMEDOUT: isize = 110;
pub const ENOENT: isize = 2;
pub const EIO: isize = 5;
pub const ENODEV: isize = 19;
pub const ENAMETOOLONG: isize = 36;
