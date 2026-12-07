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
/// `cap_transfer(handle, dst_pid, rights, mv) -> 0`
/// `dst_pid` — процесс-получатель (capability живут в CSpace процесса).
pub const SYS_CAP_TRANSFER: u64 = 80;
/// `cap_revoke(handle) -> 0`
pub const SYS_CAP_REVOKE: u64 = 81;
// ---- жизненный цикл процессов и потоков ----
/// `process_create(image_va, image_len) -> pid`
/// Создаёт процесс с кодом по `USER_CODE_BASE` (RX); потоков у него нет.
/// Родителем становится вызывающий процесс (или ядро для потока ядра).
pub const SYS_PROCESS_CREATE: u64 = 82;
/// `thread_create(pid, entry, arg, stack_top) -> tid`
/// `entry = 0` — `USER_CODE_BASE`, `stack_top = 0` — автоматический стек.
pub const SYS_THREAD_CREATE: u64 = 83;
/// `wait(pid, status_va, wait) -> pid` (`wait`: 0=Poll, 1=Forever, >=2=ticks)
/// `pid == WAIT_ANY` — дождаться любого ребёнка. Пишет код возврата
/// процесса (i64) по `status_va`, если он не 0.
pub const SYS_WAIT: u64 = 84;
/// `kill(pid, status) -> 0` — завершить процесс (самого себя или потомка).
pub const SYS_KILL: u64 = 85;
/// `getpid() -> pid`
pub const SYS_GETPID: u64 = 86;
/// `gettid() -> tid`
pub const SYS_GETTID: u64 = 87;
/// `exit_group(status) -> !` — завершить все потоки текущего процесса.
pub const SYS_EXIT_GROUP: u64 = 88;

/// Значение `pid` для `wait`, означающее «любой ребёнок».
pub const WAIT_ANY: u64 = u16::MAX as u64;
// ---- mmap flags (Linux-compatible subset) ----
/// MAP_SHARED — отображение разделяется между процессами.
pub const MAP_SHARED: u64 = 0x01;
/// MAP_PRIVATE — copy-on-write (для файлов; анонимная память всегда приватна).
pub const MAP_PRIVATE: u64 = 0x02;
/// MAP_FIXED — использовать точный адрес `hint`, не подбирать автоматически.
pub const MAP_FIXED: u64 = 0x10;
/// MAP_ANONYMOUS — анонимная память (не файл).
pub const MAP_ANONYMOUS: u64 = 0x20;
/// MAP_ANON — синоним MAP_ANONYMOUS.
pub const MAP_ANON: u64 = 0x20;

/// `mmap(addr, len, prot, flags, fd, offset) -> va` (Linux ABI subset).
/// `flags` должен содержать MAP_ANONYMOUS (файловые отображения не поддерживаются).
/// `addr = 0` — автоматический выбор адреса, иначе hint (или точный при MAP_FIXED).
/// Возвращает выбранный VA или -errno.
pub const SYS_MMAP: u64 = 68;
/// `munmap(va, len) -> 0`
pub const SYS_MUNMAP: u64 = 69;
/// `mprotect(va, len, prot) -> 0`
pub const SYS_MPROTECT: u64 = 111;
/// `brk(addr) -> old_brk` — изменить/прочитать предел кучи (heap).
/// `addr = 0` — вернуть текущий brk, иначе установить новый предел (выровнен вверх).
pub const SYS_BRK: u64 = 112;
/// `sbrk(delta) -> old_brk` — сдвинуть предел кучи на `delta` байт
/// (отрицательный — уменьшить). Возвращает прежний brk или -errno.
pub const SYS_SBRK: u64 = 113;

// ---- время ----
/// `clock_gettime(clockid, ts_va) -> 0`; `ts_va` — `struct timespec`
/// `{ i64 tv_sec; i64 tv_nsec; }`.
pub const SYS_CLOCK_GETTIME: u64 = 114;
/// `nanosleep(req_va, rem_va) -> 0`; `req`/`rem` — `struct timespec`.
pub const SYS_NANOSLEEP: u64 = 115;

// Идентификаторы часов (Linux).
pub const CLOCK_REALTIME: u64 = 0;
pub const CLOCK_MONOTONIC: u64 = 1;
pub const CLOCK_MONOTONIC_RAW: u64 = 4;
pub const CLOCK_BOOTTIME: u64 = 7;

// ---- port (асинхронная очередь сообщений) ----
/// `port_create(rights) -> handle`
pub const SYS_PORT_CREATE: u64 = 116;
/// `port_send(handle, words, buf_va, wait) -> 0`
pub const SYS_PORT_SEND: u64 = 117;
/// `port_recv(handle, wait, buf_va, buf_len) -> words`
pub const SYS_PORT_RECV: u64 = 118;
/// `port_pending(handle) -> count`
pub const SYS_PORT_PENDING: u64 = 119;

// ---- notification (уведомления/события) ----
/// `notify_create(rights) -> handle`
pub const SYS_NOTIFY_CREATE: u64 = 120;
/// `notify_signal(handle, bits) -> 0` — установить биты (логическое ИЛИ)
pub const SYS_NOTIFY_SIGNAL: u64 = 121;
/// `notify_wait(handle, mask, wait) -> bits` — дождаться и сбросить биты
pub const SYS_NOTIFY_WAIT: u64 = 122;
/// `cap_info(handle, info_va) -> 0` — сведения о capability (6 × u64)
pub const SYS_CAP_INFO: u64 = 123;

// ---- устройства / IRQ (user-space drivers) ----
/// `device_create(base, size, irq) -> handle` — capability на MMIO-окно и INTID.
pub const SYS_DEVICE_CREATE: u64 = 124;
/// `device_map(handle, hint_va, prot) -> va` — отобразить MMIO как device-память.
pub const SYS_DEVICE_MAP: u64 = 125;
/// `irq_register(handle) -> intid` — назначить текущий поток обработчиком IRQ.
pub const SYS_IRQ_REGISTER: u64 = 126;
/// `irq_wait(handle) -> 0` — дождаться прерывания и снова разрешить его.
pub const SYS_IRQ_WAIT: u64 = 127;
/// `irq_unregister(handle) -> 0`
pub const SYS_IRQ_UNREGISTER: u64 = 128;
/// `write(fd, buf, len) -> len` (fd 1/2 — консоль)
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
/// `futex(uaddr, op, val, timeout_ticks) -> 0 | число разбуженных`
pub const SYS_FUTEX: u64 = 98;
pub const FUTEX_WAIT: u64 = 0;
pub const FUTEX_WAKE: u64 = 1;

// ---- сигналы и политика fault'ов ----
/// `signal(signum, handler_va, flags) -> old_handler`.
/// `handler = 0` — SIG_DFL (завершить процесс, статус 128+signum),
/// `handler = 1` — SIG_IGN.
pub const SYS_SIGNAL: u64 = 130;
/// Возврат из обработчика сигнала (вызывается трамплином ядра).
pub const SYS_SIGRETURN: u64 = 131;
/// `unlink(path) -> 0`
pub const SYS_UNLINK: u64 = 132;
/// `readdir(index, name_va, len) -> name_len | 0` — имя файла в корне EXT2.
pub const SYS_READDIR: u64 = 133;
/// `input_read(buf_va, max_events) -> count`. Событие:
/// `{ u32 x, y, pressure, id, down, reserved }` (24 байта).
pub const SYS_INPUT_READ: u64 = 134;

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

// ---- прочее ----
/// `yield() -> 0`. Раньше совпадал с SYS_DEVICE_CREATE (124) — вынесен
/// в свободный номер.
pub const SYS_YIELD: u64 = 71;
pub const SYS_EXIT: u64 = 93;

// ---- errno (положительные значения; наружу отдаётся -errno) ----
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
pub const EINVAL: isize = 22;
pub const EMFILE: isize = 24;
pub const ENOSPC: isize = 28;
pub const ENOSYS: isize = 38;
pub const ETIMEDOUT: isize = 110;
pub const ENOENT: isize = 2;
pub const EIO: isize = 5;
pub const ENAMETOOLONG: isize = 36;
