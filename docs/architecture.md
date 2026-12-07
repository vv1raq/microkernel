# Architecture

A microkernel for AArch64 (QEMU virt and Qualcomm SM6375/veux). The code is `no_std`,
with no external crates; the kernel runs at EL1, user programs at
EL0, and boot is also possible at EL2 (virtualization=on).

## Boot

1. `arch/aarch64/boot.S`: Linux arm64 Image header, EL1/EL2 selection, exception
   masking, BSS clearing, `kernel_main(dtb)`.
2. `fdt`: DTB parsing before the console (the UART address is known only from it),
   selection of PL011 or Qualcomm GENI.
3. `mm::init`: RAM map validation (>4 GiB, region merging), PMM,
   kernel identity tables, W^X, MMU enable.
4. `drivers::registry::discover`: FDT nodes → built-in drivers
   (console, GIC, timer, watchdog, virtio-mmio, UFS).
5. APPS watchdog, virtio-blk, EXT2, GICv3, timer, SMP (`PSCI CPU_ON`),
   scheduler and self-tests; then EL0 init/shell.

## Memory

* 4 KiB granule, 48-bit VA. The kernel is identity-mapped (VA == PA), the user
  window is `[0x10_0000_0000, 0x80_0000_0000)` (64–512 GiB), so the 6–8 GiB of RAM
  on SM6375 fits into the identity map.
* PMM: bump + free-list, refcount table (`u8` per page). Allocation
  zeroes the page; double-free is detected and does not return the page to the
  list. The refcount is the basis for COW/fork.
* Each process has L0/L1 and its own table `SpinLock`; the global
  `PT_LOCK` remains only for the shared kernel tables (map_device/init).
* Anonymous memory is demand-paged: a page fault creates the page and retries
  the instruction. `mmap`, `mprotect`, `brk/sbrk`, a guard page below the stack.
* Quotas: 4096 pages and 16 threads per process, 64 capabilities.
* Hardening: PAN (SPAN), guard pages for kernel stacks (a 2 MiB block is
  split into a 4 KiB table when needed), validation of all user pointers.

## Scheduler and SMP

Priority round-robin (8 levels), a global queue under `SCHED_LOCK`,
a 5-tick quantum at 100 Hz. Two-stage switch: first the SP of the
previous thread is saved, then its state is published. Per-CPU ticks and aging:
a thread idle in Ready for `SCHED_AGING_TICKS` ticks gets +1 priority before
running. Secondary cores start via PSCI, the boot CPU cleans the D-cache for the
`secondary_entry` code and stack, GICR is bound by `GICR_TYPER.Affinity_Value`.

## Processes, Capabilities, IPC

* `Process` = CSpace + AddressSpace + fd table + shm mappings +
  signal handlers. Threads are bound to a process via `BIND`.
* Capability: object + rights + badge + epoch. `dup/mint/transfer/revoke`
  make it possible to build rights on the principle of least privilege; transfer
  is addressed by `dst_pid`.
* Synchronous IPC: endpoint (send/recv/call/reply) with priority
  inheritance. Asynchronous: port (fixed-depth queue) and
  notification (64-bit bitset).
* A futex is keyed by physical address, so shm mapped at different
  VAs/into different processes synchronizes correctly.
* Signals: fault/BRK are delivered to an EL0 handler; the `TrapFrame` is saved
  on the user stack, `SYS_SIGRETURN` restores the context.
  By default the process terminates with status `128+signum`.

## Drivers and Storage

* The FDT registry is the single source of MMIO addresses and IRQs; `device_create`
  validates the window against the registry.
* UART: PL011 and GENI, TX/RX, IRQ + polling, input ring buffer.
* Watchdog: `qcom,msm-watchdog`; disabling it, otherwise a periodic `WDT_RST`.
* Block devices: virtio-mmio (legacy/modern split virtqueue, polling) and UFS HCI probe.
* EXT2 filesystem (rev 1): superblock, group descriptor, block/inode bitmap,
  inode table, direct + single/double-indirect blocks, hierarchical directories
  (`mkdir`/`rmdir`, `.`/`..`), files up to ~4 GiB. Mounts an existing
  EXT2 (`e2fsprogs`-compatible) or formats an empty medium. Without a disk
  it works as ramfs; with virtio-blk/UFS it persists across boots.
* VFS: per-process fd table, `open/read/write/close/stat/lseek/unlink/readdir`,
  `/dev/*` special files.

## Console

Output goes simultaneously to the UART (if present) and to the framebuffer. The
framebuffer console uses `simple-framebuffer` or the Qualcomm `splash_region`
(continuous splash) with a 1080×2400×32 fallback resolution; on a real
device this allows seeing the log/panic/shell without a UART. Input, however,
still requires a UART (or a future USB/touch driver).

## User Environment

The EL0 image (`user/init.S`) is position-independent code: kernel tests and
an interactive shell (`help`, `ls`, `cat`, `write`, `rm`, `echo`, `exit`).
Console input is non-blocking (`-EAGAIN` → `yield`), so the syscall does not hold
the process table lock while waiting.
