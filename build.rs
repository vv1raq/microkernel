//! Build tasks:
//! * pass `linker.ld` and (optionally) `LOAD_BASE` to the kernel linker;
//! * compile the self-contained EL0 framebuffer demo in `ulib/` to a flat
//!   binary in `OUT_DIR`, which `src/user/mod.rs` embeds with `include_bytes!`.
//!
//! The EL0 image is a normal `#![no_std]` binary for the same bare-metal
//! target. `--oformat=binary` makes `rust-lld` emit the raw image directly, so
//! no external `objcopy` is required.
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const EL0_TARGET: &str = "aarch64-unknown-none-softfloat";

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=linker.ld");
    println!("cargo:rerun-if-env-changed=LOAD_BASE");
    println!("cargo:rustc-link-arg=-T{}/linker.ld", dir);
    if let Ok(base) = env::var("LOAD_BASE") {
        println!("cargo:rustc-link-arg=--defsym=LOAD_BASE={}", base);
    }

    build_el0_demo(Path::new(&dir));
}

fn build_el0_demo(dir: &Path) {
    let src = dir.join("ulib").join("fb_demo.rs");
    let script = dir.join("ulib").join("fb_demo.ld");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("fb_demo.bin");
    println!("cargo:rerun-if-changed={}", src.display());
    println!("cargo:rerun-if-changed={}", script.display());

    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let status = Command::new(&rustc)
        .args([
            "--edition",
            "2021",
            "--crate-name",
            "fb_demo",
            "--crate-type",
            "bin",
            "--target",
            EL0_TARGET,
            "-C",
            "panic=abort",
            "-C",
            "relocation-model=static",
            "-C",
            "opt-level=2",
            "-C",
            "debuginfo=0",
        ])
        .arg("-C")
        .arg(format!("link-arg=-T{}", script.display()))
        .arg("-C")
        .arg("link-arg=--oformat=binary")
        .arg("-o")
        .arg(&out)
        .arg(&src)
        .status()
        .unwrap_or_else(|e| panic!("failed to run {rustc}: {e}"));

    if !status.success() {
        panic!("failed to build the EL0 framebuffer demo: {status}");
    }
}
