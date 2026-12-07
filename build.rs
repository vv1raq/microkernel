// Single task: pass linker.ld and (optionally) LOAD_BASE to the linker.
// Example: LOAD_BASE=0x80080000 cargo build --release
use std::env;

fn main() {
    let dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    println!("cargo:rerun-if-changed=linker.ld");
    println!("cargo:rerun-if-env-changed=LOAD_BASE");
    println!("cargo:rustc-link-arg=-T{}/linker.ld", dir);
    if let Ok(base) = env::var("LOAD_BASE") {
        println!("cargo:rustc-link-arg=--defsym=LOAD_BASE={}", base);
    }
}
