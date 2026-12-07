# System Call ABI

Convention: `svc #0`, number in `x8`, arguments in `x0..x5`, result or
`-errno` in `x0`. The kernel preserves `x1..x30`; `x0` is the only result.
For 64-bit values little-endian AArch64 is used.

## Processes and Threads

| # | Call | Arguments | Result |
|---|---|---|---|
| 82 | `process_create` | `image_va, image_len` | `pid` |
| 83 | `thread_create` | `pid, entry, arg, stack_top` | `tid` |
| 84 | `wait` | `pid, status_va, wait` | `pid` / 0 |
| 85 | `kill` | `pid, status` | 0 |
| 86 | `getpid` | — | `pid` |
| 87 | `gettid` | — | `tid` |
| 88 | `exit_group` | `status` | does not return |
| 93 | `exit` | `status` | does not return |
| 71 | `yield` | — | 0 |

`wait = 0` — poll, `1` — infinite, `>= 2` — timeout in ticks.
`pid == 65535` (`WAIT_ANY`) — any child. The exit status is written as
`i64` to `status_va` (may be `128 + signum`).

## Memory

| # | Call | Arguments | Result |
|---|---|---|---|
| 64 | `shm_create` | `pages` | handle |
| 65 | `shm_map` | `handle, hint_va, prot` | `va` |
| 66 | `shm_unmap` | `va` | 0 |
| 67 | `shm_close` | `handle` | 0 |
| 68 | `mmap` | `addr, len, prot, flags, fd, offset` | `va` |
| 69 | `munmap` | `va, len` | 0 |
| 111 | `mprotect` | `va, len, prot` | 0 |
| 112 | `brk` | `addr` | old brk |
| 113 | `sbrk` | `delta` | old brk |
| 98 | `futex` | `uaddr, op, val, timeout_ticks` | 0 / woken count |

`prot`: `1=READ`, `2=WRITE`, `4=EXEC`, `0=NONE`; W+X is forbidden.
`flags`: `MAP_SHARED=0x01`, `MAP_PRIVATE=0x02`, `MAP_FIXED=0x10`,
`MAP_ANONYMOUS/MAP_ANON=0x20`. File-backed mmap is not supported yet.
A `PROT_NONE` guard page is created below every user stack.

## Time

| # | Call | Arguments | Result |
|---|---|---|---|
| 114 | `clock_gettime` | `clockid, ts_va` | 0 |
| 115 | `nanosleep` | `req_va, rem_va` | 0 |

`struct timespec { i64 tv_sec; i64 tv_nsec; }`.
`CLOCK_MONOTONIC` is supported (0/1/4/7 are treated as monotonic).

## Capabilities and IPC

| # | Call | Arguments | Result |
|---|---|---|---|
| 72 | `endpoint_create` | `rights` | handle |
| 73 | `endpoint_close` | `handle` | 0 |
| 74 | `send` | `handle, words, buf_va, wait` | 0 |
| 75 | `recv` | `handle, wait, buf_va, buf_len` | words |
| 76 | `call` | `handle, words, buf_va, wait` | words |
| 77 | `reply` | `words, buf_va` | 0 |
| 78 | `cap_dup` | `handle, rights` | handle |
| 79 | `cap_mint` | `handle, rights, badge` | handle |
| 80 | `cap_transfer` | `handle, dst_pid, rights, mv` | 0 |
| 81 | `cap_revoke` | `handle` | 0 |
| 116 | `port_create` | `rights` | handle |
| 117 | `port_send` | `handle, words, buf_va, wait` | 0 |
| 118 | `port_recv` | `handle, wait, buf_va, buf_len` | words |
| 119 | `port_pending` | `handle` | count |
| 120 | `notify_create` | `rights` | handle |
| 121 | `notify_signal` | `handle, bits` | 0 |
| 122 | `notify_wait` | `handle, mask, wait` | bits |
| 123 | `cap_info` | `handle, info_va` | 0 |

`cap_info` writes 6 × `u64`: `[type, object_id, rights, badge, epoch, refs]`.

## Devices and IRQ

| # | Call | Arguments | Result |
|---|---|---|---|
| 124 | `device_create` | `base, size, irq` | handle |
| 125 | `device_map` | `handle, hint_va, prot` | `va` |
| 126 | `irq_register` | `handle` | INTID |
| 127 | `irq_wait` | `handle` | 0 |
| 128 | `irq_unregister` | `handle` | 0 |

`device_create` is allowed only for a window from the FDT registry (except RAM).
`device_map` maps MMIO as Device-nGnRnE and forbids `PROT_EXEC`.
An IRQ is delivered to the thread that called `irq_register`; the kernel masks
the interrupt until `irq_wait`.

## Files and VFS

| # | Call | Arguments | Result |
|---|---|---|---|
| 89 | `open` | `path_va, flags, mode` | fd |
| 90 | `read` | `fd, buf_va, len` | bytes read |
| 70 | `write` | `fd, buf_va, len` | bytes written |
| 91 | `close` | `fd` | 0 |
| 92 | `stat` | `path_va, stat_va` | 0 |
| 109 | `fstat` | `fd, stat_va` | 0 |
| 110 | `lseek` | `fd, offset, whence` | new offset |
| 132 | `unlink` | `path_va` | 0 |
| 133 | `readdir` | `index, name_va, len` | name length / 0 |
| 134 | `input_read` | `buf_va, max_events` | event count |
| 135 | `mkdir` | `path_va, mode` | 0 |
| 136 | `rmdir` | `path_va` | 0 |
| 137 | `readdir_path` | `path_va, index, name_va, len` | name length / 0 |

Touch event: `{ u32 x, y, pressure, id, down, reserved }` (24 bytes).
`down=1` — touch, `down=0` — release. Coordinates are already scaled
to panel pixels (1080×2400).

fd 0/1/2 — console. `/dev/null`, `/dev/zero`, `/dev/console`, `/dev/tty`.
EXT2 paths are hierarchical and may be absolute or relative:
`/etc/motd`, `usr/bin/init`, `.` and `..` are supported.
`O_CREAT=0x40`, `O_TRUNC=0x200`, `O_APPEND=0x400` (append is reserved).
`read` from the console does not block: when there is no input it returns
`-EAGAIN`, and the shell does `yield`.

## Signals

| # | Call | Arguments | Result |
|---|---|---|---|
| 130 | `signal` | `signum, handler_va, flags` | old handler |
| 131 | `sigreturn` | — | restores the frame |

`handler = 0` — SIG_DFL (terminate, status `128+signum`), `1` — SIG_IGN.
Supported: SIGSEGV(11), SIGILL(4), SIGTRAP(5), SIGBUS(7), SIGFPE(8).
The handler is invoked with `x0=signum, x1=fault_addr, x2=si_code`; `x30`
points to the `sigreturn` trampoline (the kernel maps it into the process on
the first signal). For synchronous faults SIG_IGN is equivalent to SIG_DFL.

## errno

`EPERM=1`, `ENOENT=2`, `ESRCH=3`, `EIO=5`, `EBADF=9`, `ECHILD=10`,
`EAGAIN=11`, `ENOMEM=12`, `EACCES=13`, `EFAULT=14`, `EBUSY=16`,
`EEXIST=17`, `EINVAL=22`, `EMFILE=24`, `ENOSPC=28`, `ENAMETOOLONG=36`,
`ENOSYS=38`, `ETIMEDOUT=110`.
