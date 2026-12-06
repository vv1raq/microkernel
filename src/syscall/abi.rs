//! ABI системных вызовов.
//!
//! Соглашение: `svc #0`, номер вызова в `x8`, аргументы в `x0..x5`,
//! результат (или `-errno`) в `x0`. Регистры `x1..x30` ядро сохраняет.
//!
//! Номера shm-вызовов выбраны в свободной области, futex совместим по духу
//! с Linux (`SYS_FUTEX = 98`, операции WAIT/WAKE).
#![allow(dead_code)]

// ---- shm ----
/// `shm_create(pages) -> handle`
pub const SYS_SHM_CREATE: u64 = 64;
/// `shm_map(handle, hint_va, prot) -> va` (`hint_va = 0` — выбрать адрес)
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
/// `recv(handle, wait, buf_va, buf_len) -> words` (0 при ошибке)
pub const SYS_RECV: u64 = 75;
/// `call(handle, words, buf_va, wait) -> reply_words` (0 при ошибке)
pub const SYS_CALL: u64 = 76;
/// `reply(words, buf_va) -> 0` (ответ на последний `call` текущего потока)
pub const SYS_REPLY: u64 = 77;
/// `cap_dup(handle, rights) -> handle`
pub const SYS_CAP_DUP: u64 = 78;
/// `cap_mint(handle, rights, badge) -> handle`
pub const SYS_CAP_MINT: u64 = 79;
/// `cap_transfer(handle, dst_tid, rights, mv) -> 0`
pub const SYS_CAP_TRANSFER: u64 = 80;
/// `cap_revoke(handle) -> 0`
pub const SYS_CAP_REVOKE: u64 = 81;
/// `mmap(len, prot, hint) -> va` (`hint = 0` — выбрать адрес)
pub const SYS_MMAP: u64 = 68;
/// `munmap(va, len) -> 0`
pub const SYS_MUNMAP: u64 = 69;
/// `write(fd, buf, len) -> len` (fd 1/2 — консоль)
pub const SYS_WRITE: u64 = 70;

// ---- futex ----
/// `futex(uaddr, op, val, timeout_ticks) -> 0 | число разбуженных`
pub const SYS_FUTEX: u64 = 98;
pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;

// ---- прочее ----
pub const SYS_YIELD: u64 = 124;
pub const SYS_EXIT: u64 = 93;

// ---- errno (положительные значения; наружу отдаётся -errno) ----
pub const EPERM: isize = 1;
pub const ESRCH: isize = 3;
pub const EBADF: isize = 9;
pub const EAGAIN: isize = 11;
pub const ENOMEM: isize = 12;
pub const EACCES: isize = 13;
pub const EFAULT: isize = 14;
pub const EBUSY: isize = 16;
pub const EEXIST: isize = 17;
pub const EINVAL: isize = 22;
pub const EMFILE: isize = 24;
pub const ENOSYS: isize = 38;
pub const ETIMEDOUT: isize = 110;
