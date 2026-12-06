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

## Project structure

```
.
├── .cargo/              # Cargo configuration for the bare-metal target
├── src/                 # Kernel source code
├── Cargo.toml           # Kernel manifest with release profile
├── Makefile             # Build, run, run-el2, clean targets
├── build.rs             # Build script wiring linker.ld and optional LOAD_BASE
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
make clean      # clean build artifacts
```

## Status

Early stage of development. This is not a complete OS and is built for educational purposes. Expect breaking changes.

## License

No license specified yet.
