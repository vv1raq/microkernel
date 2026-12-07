#![no_std]
#![no_main]
#![allow(dead_code)]
// Stylistic Clippy lints that get in the way of low-level code (register/
// constant names, table walks, const initializers with Atomic):
#![allow(
    clippy::collapsible_if,
    clippy::declare_interior_mutable_const,
    clippy::explicit_auto_deref,
    clippy::identity_op,
    clippy::let_and_return,
    clippy::manual_div_ceil,
    clippy::manual_is_multiple_of,
    clippy::manual_memcpy,
    clippy::manual_ok_err,
    clippy::manual_range_contains,
    clippy::module_inception,
    clippy::needless_pass_by_ref_mut,
    clippy::needless_range_loop,
    clippy::precedence,
    clippy::unnecessary_cast,
    clippy::unnecessary_map_or,
    clippy::upper_case_acronyms
)]

mod arch;
mod cap;
mod config;
mod console;
mod drivers;
mod fdt;
mod fs;
mod input;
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
    // The DTB is parsed before the console: on real hardware the UART address
    // is known only from it, and writing to the QEMU PL011 address is not allowed.
    let fdt = match unsafe { Fdt::from_ptr(dtb) } {
        Ok(fdt) => Some(fdt),
        Err(_) => None,
    };
    console::uart::init_from_fdt(fdt.as_ref());

    kprintln!("{} (stage 7: EL0, IPC, capabilities)", config::KERNEL_NAME);
    kprintln!("CPU {} at EL{}, DTB at {:#x}", cpu::cpu_id(), cpu::current_el(), dtb);
    match fdt.as_ref() {
        Some(fdt) => report_fdt(fdt),
        None => kprintln!("FDT: unavailable, using defaults"),
    }

    match mm::init(fdt.as_ref(), dtb) {
        Ok(()) => {
            if config::BOOT_FB_CONSOLE && console::fbcon::init(fdt.as_ref()) {
                kprintln!("fbcon: screen output enabled");
            }
            let (total, free) = mm::pmm::stats();
            kprintln!("MMU enabled, PMM: {} / {} pages free", free, total);
        }
        Err(e) => panic!("memory init failed: {}", e),
    }
    // Device registry: FDT nodes are matched against built-in drivers.
    // It also serves as the allow-list for device_create.
    let ndev = drivers::registry::discover(fdt.as_ref());
    let (ndrv, _) = drivers::registry::counts();
    kprintln!("drivers: {} devices, {} drivers registered", ndev, ndrv);
    let nplat = drivers::qcom::init(fdt.as_ref());
    if nplat != 0 {
        kprintln!("platform: {} Qualcomm blocks initialized", nplat);
    }
    input::touch::init(fdt.as_ref());
    if drivers::qcom::display::dispcc_present() {
        let ok = drivers::qcom::display::power_on();
        if let Some(p) = drivers::qcom::display::panel_info() {
            kprintln!(
                "display: {} {}x{} max-br {} power {}",
                p.name,
                p.width,
                p.height,
                p.max_brightness,
                ok
            );
        }
        if let Some((pa, iova)) = drivers::qcom::display::alloc_cmd_buffer() {
            kprintln!("display: DSI cmd buffer pa {:#x} iova {:#x}", pa, iova);
        }
        if let Some(rev) = drivers::qcom::display::dsi_phy_revision() {
            kprintln!("display: DSI PHY revision {:#x}", rev);
        }
        drivers::qcom::dsi::log_status();
        if config::BOOT_DSI_READ_POWER {
            match drivers::qcom::dsi::panel_power_mode() {
                Some(v) => kprintln!("dsi: panel power mode {:#x}", v),
                None => kprintln!("dsi: panel did not answer DCS read"),
            }
        }
        if config::BOOT_DSI_PANEL_SEQUENCE {
            let total = drivers::qcom::display::panel_on_commands();
            let sent = drivers::qcom::dsi::send_panel_on();
            kprintln!("dsi: panel on-sequence {}/{} commands sent", sent, total);
            if sent != 0 {
                let level = drivers::qcom::display::panel_info()
                    .map(|p| p.max_brightness / 2)
                    .unwrap_or(1023)
                    .max(1);
                let bl = drivers::qcom::dsi::set_brightness(level);
                kprintln!("dsi: backlight {} set {}", level, bl);
            }
        }
    }
    // virtio-blk is needed before FS/init: without -drive QEMU simply won't find a block device.
    if let Some(f) = fdt.as_ref() {
        drivers::phy::qcom_ufs::probe(f);
    }
    let _ = drivers::block::init(fdt.as_ref());
    if drivers::ufs::init() {
        drivers::block::use_ufs();
    }
    if drivers::block::present() {
        drivers::block::select_rootfs(fdt.as_ref().and_then(|f| f.bootargs()));
        drivers::block::selftest();
    }
    fs::init();
    fs::selftest();

    if mm::mmu::pan_enabled() {
        kprintln!("hardening: PAN enabled");
    }
    // The APPS watchdog on a real SM6375 reboots the device if it is not
    // disabled/fed. On QEMU virt the node is absent, so the call is safe.
    drivers::watchdog::qcom::init(fdt.as_ref());

    if !mm::selftest::run() {
        panic!("mm selftest failed");
    }
    if drivers::qcom::iommu::selftest() {
        kprintln!("iommu: LPAE walker selftest PASSED");
    } else {
        panic!("iommu LPAE selftest failed");
    }
    if drivers::qcom::dsi::selftest() {
        kprintln!("dsi: MIPI packet builder selftest PASSED");
    } else {
        panic!("dsi packet builder selftest failed");
    }

    if config::BOOT_SELFTEST_EXCEPTION {
        kprintln!("selftest: executing brk #0");
        unsafe { asm!("brk #0") };
    }

    // ---- stage 3: interrupts, timer, scheduler, SMP ----
    sched::smp::init_boot_cpu(fdt.as_ref());
    let cpu = sched::smp::this_id();
    let (gicd, gicr) = match fdt.as_ref().and_then(|f| f.gic_v3()) {
        Some((d, ds, r, rs)) => {
            mm::mmu::map_device(d as usize, ds as usize).expect("map GICD");
            mm::mmu::map_device(r as usize, rs as usize).expect("map GICR");
            (d as usize, r as usize)
        }
        None => panic!("GICv3 not found in DTB"),
    };
    if let Some(irq) = fdt.as_ref().and_then(|f| f.timer_irq()) {
        timer::set_irq(irq);
    }
    gic::init_distributor(gicd, gicr, sched::smp::cpu_count());
    if !gic::init_cpu(cpu, sched::smp::cpu_mpidr(cpu)) {
        panic!("GIC redistributor for boot CPU not found");
    }
    gic::enable_percpu(cpu, timer::irq(), config::GIC_DEFAULT_PRIORITY);
    // UART RX: the handler moves bytes from the FIFO into the console ring buffer.
    if let Some(irq) = console::uart::init_rx(fdt.as_ref()) {
        arch::aarch64::irq::register(irq, console::uart::irq_handler);
        gic::enable_spi(irq, config::GIC_DEFAULT_PRIORITY, sched::smp::cpu_mpidr(cpu));
        kprintln!("UART RX ready on IRQ {}", irq);
    }
    if let Some(irq) = drivers::qcom::iommu::init_irqs() {
        kprintln!("iommu: fault IRQ {}", irq);
    }
    sched::init_cpu_idle(cpu, 0);
    kprintln!("GICv3 up, timer IRQ {}, {} CPUs described", timer::irq(), sched::smp::cpu_count());

    let started = sched::smp::bring_up_secondaries();
    kprintln!("SMP: {} secondary CPUs online", started);

    let cntfrq = timer::ensure_freq();
    if cntfrq == 0 {
        panic!("CNTFRQ_EL0 is zero: timer unusable");
    }
    kprintln!("timer: CNTFRQ = {} Hz", cntfrq);
    timer::init_cpu();
    if sched::spawn("ktest", sched::selftest::ktest_main, 0, config::DEFAULT_PRIORITY).is_none() {
        panic!("cannot spawn ktest");
    }
    if config::BOOT_SHELL {
        // init/shell — the first interactive EL0 program. Selftests run in
        // parallel; the shell waits 2 s, so the log does not interleave.
        if let Err(e) = user::spawn(9) {
            kprintln!("shell: cannot spawn (errno {})", e);
        }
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
    if console::uart::present() {
        kprintln!("  UART {} at {:#x}", console::uart::name(), console::uart::base());
    } else {
        kprintln!("  UART: none enabled in DTB");
    }
    if let Some((s, e)) = fdt.initrd() {
        kprintln!("  initrd [{:#x}, {:#x})", s, e);
    }
    if let Some(args) = fdt.bootargs() {
        kprintln!("  bootargs: {}", args);
    }
}
