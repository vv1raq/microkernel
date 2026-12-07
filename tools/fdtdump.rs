//! Host-side DTB dump: reuses the kernel FDT parser (`src/fdt/fdt.rs`).
//!
//! Build without cargo (so the kernel .cargo/config does not apply):
//!   rustc -O tools/fdtdump.rs -o tools/fdtdump.exe
//! Run:
//!   tools/fdtdump.exe <dtb>
mod config {
    pub const FDT_MAX_SIZE: usize = 2 * 1024 * 1024;
    pub const FDT_MAX_DEPTH: usize = 16;
    pub const FDT_MAX_REGIONS: usize = 96;
}

#[path = "../src/fdt/fdt.rs"]
mod fdt;

use fdt::{Fdt, Region};
use std::env;
use std::fs;

fn main() {
    let args: Vec<String> = env::args().collect();
    let md = args.iter().any(|a| a == "--md");
    let path = args.iter().skip(1).find(|a| !a.starts_with("--")).expect("usage: fdtdump <dtb> [--md]");
    let data = fs::read(&path).expect("read dtb");
    let mut words = vec![0u64; data.len().div_ceil(8)];
    unsafe {
        std::ptr::copy_nonoverlapping(data.as_ptr(), words.as_mut_ptr() as *mut u8, data.len());
    }
    let f = unsafe { Fdt::from_ptr(words.as_ptr() as usize) }.expect("bad dtb");

    if md {
        // Full table of all nodes with reg: | node | compatible | status | base | size |
        let mut stack = [""; 16];
        let mut rows = 0usize;
        f.walk(|node| {
            stack[node.depth] = node.name;
            let path: Vec<&str> = stack[..=node.depth].to_vec();
            let path = path.join("/");
            let compat = node
                .prop("compatible")
                .and_then(|b| b.split(|&c| c == 0).next())
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or("");
            let status = node.prop_str("status").unwrap_or("okay");
            let mut i = 0;
            while let Some((base, size)) = node.reg(i) {
                println!("| `{}` | `{}` | {} | `{:#x}` | `{:#x}` |", path, compat, status, base, size);
                rows += 1;
                i += 1;
            }
            true
        });
        eprintln!("rows: {}", rows);
        return;
    }

    println!("DTB: {} bytes", f.total_size());

    let mut regs = [Region::default(); 96];
    let n = f.memory(&mut regs);
    for r in &regs[..n] {
        println!("RAM  [{:#x}, {:#x}) {} MiB", r.base, r.base + r.size, r.size >> 20);
    }
    let n = f.reserved(&mut regs);
    println!("reserved regions: {}", n);
    for r in &regs[..n] {
        println!(
            "RSVD [{:#x}, {:#x}){}",
            r.base,
            r.base + r.size,
            if r.no_map { " no-map" } else { "" }
        );
    }

    let mut stack = [""; 16];
    f.walk(|node| {
        stack[node.depth] = node.name;
        let mut interesting = node.name == "chosen";
        if let Some(compat) = node.prop("compatible") {
            for needle in [
                &b"geni"[..],
                b"pl011",
                b"gic-v3",
                b"armv8-timer",
                b"psci",
                b"memory",
            ] {
                if compat.windows(needle.len()).any(|w| w == needle) {
                    interesting = true;
                }
            }
        }
        if interesting {
            let path: Vec<&str> = stack[..=node.depth].to_vec();
            print!("{}", path.join("/"));
            if let Some(s) = node.prop_str("status") {
                print!(" status={}", s);
            }
            if let Some((base, size)) = node.reg(0) {
                print!(" reg0=[{:#x}, +{:#x}]", base, size);
            }
            if let Some(c) = node.prop_str("compatible") {
                print!(" compatible={:?}", c);
            }
            if let Some(s) = node.prop_str("stdout-path") {
                print!(" stdout-path={}", s);
            }
            if let Some(s) = node.prop_str("bootargs") {
                print!(" bootargs={}", s);
            }
            if let Some(m) = node.prop_str("method") {
                print!(" method={}", m);
            }
            println!();
        }
        true
    });

    let mut cpus = [0u64; 16];
    let n = f.cpus(&mut cpus);
    println!("CPUs: {}", n);
    for c in &cpus[..n] {
        println!("  mpidr {:#x}", c);
    }
    if let Some(m) = f.psci_method() {
        println!("PSCI method: {}", m);
    }
    if let Some(i) = f.timer_irq() {
        println!("Timer IRQ: {}", i);
    }
    if let Some((d, ds, r, rs)) = f.gic_v3() {
        println!("GICD {:#x}+{:#x}, GICR {:#x}+{:#x}", d, ds, r, rs);
    }
}
