#![no_std]
#![no_main]

mod arch;
mod cap;
mod config;
mod console;
mod drivers;
mod fdt;
mod mm;
mod panic;
mod sched;
mod sync;
mod syscall;
mod user;

use crate::arch::aarch64::cpu;
use crate::drivers::{gic, timer};
use crate::fdt::{Fdt, Region};
use core::arch::asm;

#[no_mangle]
pub extern "C" fn kernel_main(dtb: usize) -> ! {
    console::init_early();
    kprintln!("{} (stage 6: EL0, demand paging, svc)", config::KERNEL_NAME);
    kprintln!("CPU {} at EL{}, DTB at {:#x}", cpu::cpu_id(), cpu::current_el(), dtb);

    let fdt = match unsafe { Fdt::from_ptr(dtb) } {
        Ok(fdt) => {
            report_fdt(&fdt);
            Some(fdt)
        }
        Err(e) => {
            kprintln!("FDT: unavailable ({:?}), using defaults", e);
            None
        }
    };

    match mm::init(fdt.as_ref(), dtb) {
        Ok(()) => {
            let (total, free) = mm::pmm::stats();
            kprintln!("MMU enabled, PMM: {} / {} pages free", free, total);
        }
        Err(e) => panic!("memory init failed: {}", e),
    }
    if !mm::selftest::run() {
        panic!("mm selftest failed");
    }

    if config::BOOT_SELFTEST_EXCEPTION {
        kprintln!("selftest: executing brk #0");
        unsafe { asm!("brk #0") };
    }

    // ---- этап 3: прерывания, таймер, планировщик, SMP ----
    sched::smp::init_boot_cpu(fdt.as_ref());
    let cpu = sched::smp::this_id();
    let (gicd, gicr, gicr_size) = match fdt.as_ref().and_then(|f| f.gic_v3()) {
        Some((d, ds, r, rs)) => {
            mm::mmu::map_device(d as usize, ds as usize).expect("map GICD");
            mm::mmu::map_device(r as usize, rs as usize).expect("map GICR");
            (d as usize, r as usize, rs as usize)
        }
        None => panic!("GICv3 not found in DTB"),
    };
    if let Some(irq) = fdt.as_ref().and_then(|f| f.timer_irq()) {
        timer::set_irq(irq);
    }
    gic::init_distributor(gicd, gicr, gicr_size);
    if !gic::init_cpu(cpu, sched::smp::cpu_mpidr(cpu)) {
        panic!("GIC redistributor for boot CPU not found");
    }
    gic::enable_percpu(cpu, timer::irq(), config::GIC_DEFAULT_PRIORITY);
    sched::init_cpu_idle(cpu, 0);
    kprintln!("GICv3 up, timer IRQ {}, {} CPUs described", timer::irq(), sched::smp::cpu_count());

    let started = sched::smp::bring_up_secondaries();
    kprintln!("SMP: {} secondary CPUs online", started);

    timer::init_cpu();
    if sched::spawn("ktest", sched::selftest::ktest_main, 0, config::DEFAULT_PRIORITY).is_none() {
        panic!("cannot spawn ktest");
    }
    kprintln!("entering scheduler (Ctrl-A X to quit QEMU)");
    sched::run_idle()
}

fn report_fdt(fdt: &Fdt) {
    kprintln!("FDT: {} bytes", fdt.total_size());

    let mut regs = [Region::default(); config::FDT_MAX_REGIONS];
    let n = fdt.memory(&mut regs);
    for r in &regs[..n] {
        kprintln!("  RAM  [{:#012x}, {:#012x}) {} MiB", r.base, r.base + r.size, r.size >> 20);
    }
    let n = fdt.reserved(&mut regs);
    for r in &regs[..n] {
        kprintln!(
            "  RSVD [{:#012x}, {:#012x}){}",
            r.base,
            r.base + r.size,
            if r.no_map { " no-map" } else { "" }
        );
    }
    if let Some((base, _)) = fdt.find_compatible("arm,pl011") {
        console::uart::set_base(base as usize);
        kprintln!("  UART PL011 at {:#x}", base);
    }
    if let Some((s, e)) = fdt.initrd() {
        kprintln!("  initrd [{:#x}, {:#x})", s, e);
    }
    if let Some(args) = fdt.bootargs() {
        kprintln!("  bootargs: {}", args);
    }
}
