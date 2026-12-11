# microkernel

An experimental microkernel for AArch64 written in Rust.

## About

This is a learning/research project in low-level development. The microkernel is implemented from scratch without the standard library (`no_std`) and targets the ARM64 architecture.

The goal is to explore low-level concepts: bare-metal Rust, linker configuration, synchronization primitives, and running a kernel in an emulator — including at the virtualization level.

## Features

- Spin lock primitive with an RAII guard
- AArch64 linker script (`linker.ld`)
- Builds for the `aarch64-unknown-none-softfloat` target
- Pinned Rust toolchain (`rust-toolchain.toml`)
- `Makefile` with `build`, `run`, `run-el2`, and `clean` targets
- Runs in QEMU, including EL2 (virtualization) mode
- Physical memory manager and per-process page tables (4 KiB granule, W^X)
- GICv3 driver adapted in-tree from [`google/arm-gic`](https://github.com/google/arm-gic)
  (MIT OR Apache-2.0), with no external crates
- Generic timer, SMP bring-up and a priority scheduler with preemption
- Capabilities, endpoints/ports, synchronous IPC and shared memory objects
- `svc` syscall ABI (`x8` = number, `x0..x5` = args, `-errno` in `x0`)
- Shared memory (`shm_create/map/unmap/close`) and futex wait/wake keyed by
  physical address, so one region works across address spaces
- EL0 user processes with demand paging, user page-fault handling, `mmap`,
  `munmap`, `write` and process teardown on exit/fault
- User memory management: `brk`/`sbrk` heap, `mprotect`, Linux-style `mmap`
  flags (`MAP_FIXED`, `MAP_ANONYMOUS`, `MAP_PRIVATE`) and a `PROT_NONE`
  guard page below each user stack
- Time syscalls: `clock_gettime` (monotonic, backed by the ARM generic timer)
  and `nanosleep` (tick-granularity blocking sleep)
- Process/thread lifecycle syscalls: `process_create`, `thread_create`, `wait`,
  `kill`, `getpid`, `gettid`, `exit_group`; zombie/reap semantics and
  preemptive timer scheduling for EL0
- User-space IPC and capability syscalls (`endpoint_create`, `send`, `recv`,
  `call`, `reply`, `cap_dup/mint/transfer/revoke`, `cap_info`)
- Async IPC objects: `port_create/send/recv/pending` (bounded message queue)
  and `notify_create/signal/wait` (64-bit event bitset)
- User-space drivers: `device_create`/`device_map` expose an MMIO window as a
  capability, and `irq_register`/`irq_wait`/`irq_unregister` route a hardware
  SPI to a blocking EL0 thread (kernel masks the IRQ on delivery)
- FDT-driven console: PL011 on QEMU, Qualcomm GENI UART on SM6375, TX + RX by
  IRQ. Framebuffer console mirrors output to the panel/splash buffer, so logs
  and panic do not depend on UART (bring-up notes in
  [`docs/sm6375.md`](docs/sm6375.md))
- EL0 framebuffer capability (`fb_create`/`fb_info`/`fb_map`) mapping the DTB
  `simple-framebuffer` as Normal Non-Cacheable; the user-space driver in
  `ulib/fb_demo.rs` composes into a cached shadow buffer and presents with
  stride-aware row copies for all eight pixel formats
- Qualcomm APPS watchdog driver (disables or feeds `qcom,msm-watchdog`)
- SM6375 platform bring-up: clock/reset/regulator/pinctrl/IPCC, SPMI/PMIC,
  GENI I2C/SPI, UFS HCI/PHY, MDSS/DSI, DWC3 USB, TSENS, EPSS, MPM/PDC,
  ICNSS, LPASS, camera, KGSL, MSS/IPA, SDHCI, crypto/RNG
  (see [`docs/sm6375-drivers.md`](docs/sm6375-drivers.md))
- FDT device/driver registry, virtio-mmio block device, EXT2-compatible filesystem
  and an EL0 shell (`ls`, `cat`, `write`, `rm`, `echo`)
- PMM page refcounts and double-free detection, per-process quotas, priority
  aging, per-ASID page-table locks, PAN and kernel stack guard pages
- Built-in self-tests for memory, SMP scheduling, capabilities, IPC, syscalls,
  filesystem and EL0; CI runs Clippy and QEMU EL1/EL2
- ABI: [`docs/abi.md`](docs/abi.md); architecture: [`docs/architecture.md`](docs/architecture.md);
  testing: [`docs/testing.md`](docs/testing.md)

## Project structure

```
.
├── .cargo/              # Cargo configuration for the bare-metal target
├── src/                 # Kernel source code
├── ulib/                # Self-contained `#![no_std]` EL0 programs (fb demo)
├── docs/                # ABI, architecture, testing and SM6375/veux notes
├── tools/               # Host-side helpers (AOSP mkbootimg, FDT dumper, fb test)
├── Cargo.toml           # Kernel manifest with release profile
├── Makefile             # Build, run, run-el2, clean targets
├── build.rs             # Kernel linker args and the EL0 framebuffer blob
├── linker.ld            # AArch64 linker script with kernel memory sections
└── rust-toolchain.toml  # Pinned Rust toolchain
```

## Requirements

- Rust (the pinned toolchain is installed automatically via `rust-toolchain.toml`)
- `aarch64-unknown-none-softfloat` target
- QEMU with AArch64 support (`qemu-system-aarch64`)
- `make`

## Build and run

```bash
make build      # build the kernel
make run        # run in QEMU
make run-el2    # run at EL2 (virtualization)
make run-disk   # QEMU with a virtio-blk disk and EXT2
make bootimg    # pack kernel.bin into an Android boot.img (SM6375)
make clean      # clean build artifacts
```

## Status

Early stage of development. The kernel boots, runs its self-tests and can
execute a small EL0 program. This is not a complete OS and is built for
educational purposes. Expect breaking changes.

Implemented so far: MMU/PMM, timers and interrupts, SMP scheduler, capabilities
and IPC, `svc` syscalls, shared memory, futex, EL0 demand paging, preemptive
EL0 scheduling, process/thread lifecycle, user-space memory management
(`brk`/`sbrk`, `mprotect`, `MAP_FIXED`), `clock_gettime`/`nanosleep`, a VFS stub
with file descriptors, device/IRQ capabilities for EL0 drivers and FDT-driven
UART for QEMU and Qualcomm GENI.

Next: SM6375 hardware bring-up (see [`docs/sm6375.md`](docs/sm6375.md)), more
memory/time syscalls, user-space drivers, and a filesystem.

## License

See [LICENSE](LICENSE).
