# ABI системных вызовов

Соглашение: `svc #0`, номер в `x8`, аргументы в `x0..x5`, результат или
`-errno` в `x0`. Ядро сохраняет `x1..x30`; `x0` — единственный результат.
Для 64-битных значений используется little-endian AArch64.

## Процессы и потоки

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 82 | `process_create` | `image_va, image_len` | `pid` |
| 83 | `thread_create` | `pid, entry, arg, stack_top` | `tid` |
| 84 | `wait` | `pid, status_va, wait` | `pid` / 0 |
| 85 | `kill` | `pid, status` | 0 |
| 86 | `getpid` | — | `pid` |
| 87 | `gettid` | — | `tid` |
| 88 | `exit_group` | `status` | не возвращается |
| 93 | `exit` | `status` | не возвращается |
| 71 | `yield` | — | 0 |

`wait = 0` — poll, `1` — бесконечно, `>= 2` — таймаут в тиках.
`pid == 65535` (`WAIT_ANY`) — любой ребёнок. Статус завершения пишется как
`i64` по `status_va` (может быть `128 + signum`).

## Память

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 64 | `shm_create` | `pages` | handle |
| 65 | `shm_map` | `handle, hint_va, prot` | `va` |
| 66 | `shm_unmap` | `va` | 0 |
| 67 | `shm_close` | `handle` | 0 |
| 68 | `mmap` | `addr, len, prot, flags, fd, offset` | `va` |
| 69 | `munmap` | `va, len` | 0 |
| 111 | `mprotect` | `va, len, prot` | 0 |
| 112 | `brk` | `addr` | старый brk |
| 113 | `sbrk` | `delta` | старый brk |
| 98 | `futex` | `uaddr, op, val, timeout_ticks` | 0 / разбужено |

`prot`: `1=READ`, `2=WRITE`, `4=EXEC`, `0=NONE`; W+X запрещён.
`flags`: `MAP_SHARED=0x01`, `MAP_PRIVATE=0x02`, `MAP_FIXED=0x10`,
`MAP_ANONYMOUS/MAP_ANON=0x20`. Файловые mmap пока не поддерживаются.
Под каждым пользовательским стеком создаётся `PROT_NONE` guard-страница.

## Время

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 114 | `clock_gettime` | `clockid, ts_va` | 0 |
| 115 | `nanosleep` | `req_va, rem_va` | 0 |

`struct timespec { i64 tv_sec; i64 tv_nsec; }`.
Поддерживаются `CLOCK_MONOTONIC` (0/1/4/7 трактуются как монотонные).

## Capability и IPC

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 72 | `endpoint_create` | `rights` | handle |
| 73 | `endpoint_close` | `handle` | 0 |
| 74 | `send` | `handle, words, buf_va, wait` | 0 |
| 75 | `recv` | `handle, wait, buf_va, buf_len` | слов |
| 76 | `call` | `handle, words, buf_va, wait` | слов |
| 77 | `reply` | `words, buf_va` | 0 |
| 78 | `cap_dup` | `handle, rights` | handle |
| 79 | `cap_mint` | `handle, rights, badge` | handle |
| 80 | `cap_transfer` | `handle, dst_pid, rights, mv` | 0 |
| 81 | `cap_revoke` | `handle` | 0 |
| 116 | `port_create` | `rights` | handle |
| 117 | `port_send` | `handle, words, buf_va, wait` | 0 |
| 118 | `port_recv` | `handle, wait, buf_va, buf_len` | слов |
| 119 | `port_pending` | `handle` | число |
| 120 | `notify_create` | `rights` | handle |
| 121 | `notify_signal` | `handle, bits` | 0 |
| 122 | `notify_wait` | `handle, mask, wait` | биты |
| 123 | `cap_info` | `handle, info_va` | 0 |

`cap_info` пишет 6 × `u64`: `[type, object_id, rights, badge, epoch, refs]`.

## Устройства и IRQ

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 124 | `device_create` | `base, size, irq` | handle |
| 125 | `device_map` | `handle, hint_va, prot` | `va` |
| 126 | `irq_register` | `handle` | INTID |
| 127 | `irq_wait` | `handle` | 0 |
| 128 | `irq_unregister` | `handle` | 0 |

`device_create` разрешён только для окна из FDT-реестра (кроме RAM).
`device_map` отображает MMIO как Device-nGnRnE и запрещает `PROT_EXEC`.
IRQ доставляется потоку, который вызвал `irq_register`; ядро маскирует
прерывание до `irq_wait`.

## Файлы и VFS

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 89 | `open` | `path_va, flags, mode` | fd |
| 90 | `read` | `fd, buf_va, len` | прочитано |
| 70 | `write` | `fd, buf_va, len` | записано |
| 91 | `close` | `fd` | 0 |
| 92 | `stat` | `path_va, stat_va` | 0 |
| 109 | `fstat` | `fd, stat_va` | 0 |
| 110 | `lseek` | `fd, offset, whence` | новый offset |
| 132 | `unlink` | `path_va` | 0 |
| 133 | `readdir` | `index, name_va, len` | длина имени / 0 |
| 134 | `input_read` | `buf_va, max_events` | число событий |

Событие touch: `{ u32 x, y, pressure, id, down, reserved }` (24 байта).
`down=1` — касание, `down=0` — отпускание. Координаты уже масштабированы
в пиксели панели (1080×2400).

fd 0/1/2 — консоль. `/dev/null`, `/dev/zero`, `/dev/console`, `/dev/tty`.
Остальные пути — плоские имена в EXT2 (с ведущим `/` или без).
`O_CREAT=0x40`, `O_TRUNC=0x200`, `O_APPEND=0x400` (append зарезервирован).
`read` с консоли не блокируется: при отсутствии ввода возвращает `-EAGAIN`,
shell делает `yield`.

## Сигналы

| № | Вызов | Аргументы | Результат |
|---|---|---|---|
| 130 | `signal` | `signum, handler_va, flags` | старый handler |
| 131 | `sigreturn` | — | восстанавливает кадр |

`handler = 0` — SIG_DFL (завершение, статус `128+signum`), `1` — SIG_IGN.
Поддержаны SIGSEGV(11), SIGILL(4), SIGTRAP(5), SIGBUS(7), SIGFPE(8).
Обработчик вызывается с `x0=signum, x1=fault_addr, x2=si_code`; `x30`
указывает на трамплин `sigreturn` (ядро мапит его в процессе при первом
сигнале). Для синхронных fault'ов SIG_IGN эквивалентен SIG_DFL.

## errno

`EPERM=1`, `ENOENT=2`, `ESRCH=3`, `EIO=5`, `EBADF=9`, `ECHILD=10`,
`EAGAIN=11`, `ENOMEM=12`, `EACCES=13`, `EFAULT=14`, `EBUSY=16`,
`EEXIST=17`, `EINVAL=22`, `EMFILE=24`, `ENOSPC=28`, `ENAMETOOLONG=36`,
`ENOSYS=38`, `ETIMEDOUT=110`.
