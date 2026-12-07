//! SMP: per-CPU state, global scheduler lock, PSCI CPU_ON, IPI via SGI.
use crate::arch::aarch64::cpu;
use crate::config;
use crate::drivers::{gic, timer};
use crate::fdt::Fdt;
use crate::mm::{mmu, pmm};
use crate::sched;
use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::RawSpin;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

pub const NO_THREAD: usize = usize::MAX;

pub struct PerCpu {
    pub id: usize,
    pub mpidr: u64,
    /// Current thread (protected by SCHED_LOCK).
    pub current: usize,
    pub idle: usize,
    /// Thread that was just switched away from (stage 2 of the switch).
    pub prev: usize,
    pub online: AtomicBool,
    /// Ticks handled by this CPU (per-CPU time).
    pub ticks: AtomicU64,
}

struct CpuCell(UnsafeCell<PerCpu>);
unsafe impl Sync for CpuCell {}

const CPU_INIT: CpuCell = CpuCell(UnsafeCell::new(PerCpu {
    id: 0,
    mpidr: 0,
    current: NO_THREAD,
    idle: NO_THREAD,
    prev: NO_THREAD,
    online: AtomicBool::new(false),
    ticks: AtomicU64::new(0),
}));
static CPUS: [CpuCell; config::MAX_CPUS] = [CPU_INIT; config::MAX_CPUS];
static MPIDRS: [AtomicU64; config::MAX_CPUS] = [const { AtomicU64::new(0) }; config::MAX_CPUS];
static NCPUS: AtomicUsize = AtomicUsize::new(1);
static BOOT_CPU: AtomicUsize = AtomicUsize::new(0);
static PSCI: AtomicU8 = AtomicU8::new(0); // 0 none, 1 hvc, 2 smc

/// The single global scheduler lock.
static SCHED_LOCK: RawSpin = RawSpin::new();

pub fn lock_irq() -> u64 {
    let d = irq_save();
    SCHED_LOCK.lock();
    d
}
pub fn unlock_irq(d: u64) {
    SCHED_LOCK.unlock();
    irq_restore(d);
}
/// Release the lock without touching IRQ (the context-switch tail clears it).
pub fn raw_unlock() {
    SCHED_LOCK.unlock();
}
pub fn raw_lock() {
    SCHED_LOCK.lock();
}

/// State of the current core (via TPIDR_EL1). The kernel only accesses its own.
pub fn this() -> &'static mut PerCpu {
    let p: usize;
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) p, options(nomem, nostack, preserves_flags)) };
    unsafe { &mut *(p as *mut PerCpu) }
}

pub fn percpu_ready() -> bool {
    let p: usize;
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) p, options(nomem, nostack, preserves_flags)) };
    p != 0
}

pub fn this_id() -> usize {
    this().id
}

pub fn cpu_count() -> usize {
    NCPUS.load(Ordering::Relaxed)
}

pub fn online_count() -> usize {
    (0..cpu_count()).filter(|&i| unsafe { &*CPUS[i].0.get() }.online.load(Ordering::Acquire)).count()
}

pub fn cpu_mpidr(id: usize) -> u64 {
    MPIDRS[id].load(Ordering::Relaxed)
}

/// Ticks handled by CPU `id` (diagnostics/selftests).
pub fn cpu_ticks(id: usize) -> u64 {
    if id >= config::MAX_CPUS {
        return 0;
    }
    unsafe { &*CPUS[id].0.get() }.ticks.load(Ordering::Relaxed)
}

pub fn cpu_state(id: usize) -> &'static mut PerCpu {
    unsafe { &mut *CPUS[id].0.get() }
}

fn set_tpidr(c: &PerCpu) {
    unsafe { asm!("msr tpidr_el1, {}", in(reg) c as *const PerCpu as usize, options(nostack)) };
}

fn setup_cpu(id: usize, mpidr: u64) {
    let c = cpu_state(id);
    c.id = id;
    c.mpidr = mpidr;
    set_tpidr(c);
}

/// Determine the CPU list and PSCI from the DTB, and bind the boot core.
pub fn init_boot_cpu(fdt: Option<&Fdt>) {
    let boot_aff = cpu::mpidr() & gic::AFF_MASK;
    let mut list = [0u64; config::MAX_CPUS];
    let mut n = fdt.map_or(0, |f| f.cpus(&mut list));
    if n == 0 {
        list[0] = boot_aff;
        n = 1;
    }
    for v in list.iter_mut() {
        *v &= gic::AFF_MASK;
    }
    let boot = (0..n).find(|&i| list[i] == boot_aff).unwrap_or_else(|| {
        list[0] = boot_aff;
        0
    });
    for i in 0..n {
        MPIDRS[i].store(list[i], Ordering::Relaxed);
    }
    NCPUS.store(n, Ordering::Relaxed);
    BOOT_CPU.store(boot, Ordering::Relaxed);
    if let Some(f) = fdt {
        match f.psci_method() {
            Some("hvc") => PSCI.store(1, Ordering::Relaxed),
            Some("smc") => PSCI.store(2, Ordering::Relaxed),
            _ => {}
        }
    }
    setup_cpu(boot, boot_aff);
    cpu_state(boot).online.store(true, Ordering::Release);
}

pub fn boot_cpu() -> usize {
    BOOT_CPU.load(Ordering::Relaxed)
}

// ---------- IPI ----------
pub fn send_ipi(target: usize, intid: u32) {
    gic::send_sgi(cpu_mpidr(target), intid);
}

/// Wake the other cores to reschedule.
pub fn kick_others() {
    let me = this_id();
    for i in 0..cpu_count() {
        if i != me && cpu_state(i).online.load(Ordering::Acquire) {
            send_ipi(i, config::IPI_RESCHED);
        }
    }
}

// ---------- PSCI ----------
const PSCI_CPU_ON_64: u64 = 0xC400_0003;

fn psci_call(fid: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let mut r0 = fid;
    unsafe {
        match PSCI.load(Ordering::Relaxed) {
            1 => asm!("hvc #0", inout("x0") r0, in("x1") a1, in("x2") a2, in("x3") a3, clobber_abi("C"), options(nostack)),
            2 => asm!("smc #0", inout("x0") r0, in("x1") a1, in("x2") a2, in("x3") a3, clobber_abi("C"), options(nostack)),
            _ => return -1,
        }
    }
    r0 as i64
}

#[repr(C, align(64))]
pub struct SecondaryBoot {
    pub stack_top: u64,
    pub cpu: u64,
}

struct BootCell(UnsafeCell<[SecondaryBoot; config::MAX_CPUS]>);
unsafe impl Sync for BootCell {}
static BOOT_INFO: BootCell = BootCell(UnsafeCell::new([const { SecondaryBoot { stack_top: 0, cpu: 0 } }; config::MAX_CPUS]));

extern "C" {
    fn secondary_entry();
    static secondary_code_end: u8;
}

/// Clean the data cache for code/data that the secondary core will execute
/// before the MMU and caches are enabled. PSCI does not do this for us: on real
/// Cortex-A78/A55 hardware, dirty lines from the boot CPU can produce stale
/// instructions.
fn clean_secondary_region(stack: usize, stack_top: usize) {
    let start = secondary_entry as usize;
    let end = core::ptr::addr_of!(secondary_code_end) as usize;
    crate::arch::aarch64::cache::clean_inval_dcache_range(start, end);
    // The stack was allocated and zeroed by the boot CPU: its lines must be flushed too.
    crate::arch::aarch64::cache::clean_inval_dcache_range(stack, stack_top);
    // The whole kernel image (page tables and .data), so the secondary core
    // sees a consistent state after enabling caches.
    let img = mmu::kernel_image();
    crate::arch::aarch64::cache::clean_inval_dcache_range(img.start, img.end);
    let span = pmm::bump_span();
    if span.end > span.start {
        crate::arch::aarch64::cache::clean_inval_dcache_range(span.start, span.end);
    }
}

/// Bring up all secondary cores via PSCI CPU_ON. Returns the number started.
pub fn bring_up_secondaries() -> usize {
    let me = boot_cpu();
    let pages = config::KERNEL_STACK_SIZE / config::PAGE_SIZE;
    let mut started = 0;
    for id in 0..cpu_count() {
        if id == me {
            continue;
        }
        let extra = if config::HARDEN_STACK_GUARD { 1 } else { 0 };
        let raw = match pmm::alloc_contiguous(pages + extra, 1) {
            Some(s) => s,
            None => break,
        };
        let stack = raw + extra * config::PAGE_SIZE;
        if extra != 0 {
            let _ = mmu::guard_kernel_page(raw);
        }
        let info = unsafe { &mut (*BOOT_INFO.0.get())[id] };
        info.stack_top = (stack + config::KERNEL_STACK_SIZE) as u64;
        info.cpu = id as u64;
        let addr = info as *const SecondaryBoot as usize;
        // the secondary core reads the structure and code with caches disabled
        clean_secondary_region(raw, stack + config::KERNEL_STACK_SIZE);
        crate::arch::aarch64::cache::clean_inval_dcache_range(addr, addr + core::mem::size_of::<SecondaryBoot>());
        let rc = psci_call(PSCI_CPU_ON_64, cpu_mpidr(id), secondary_entry as usize as u64, addr as u64);
        if rc != 0 {
            crate::kprintln!("smp: CPU_ON cpu{} failed ({})", id, rc);
            continue;
        }
        let deadline = timer::counter() + timer::freq() / 1000 * config::SECONDARY_BOOT_TIMEOUT_MS;
        while !cpu_state(id).online.load(Ordering::Acquire) && timer::counter() < deadline {
            core::hint::spin_loop();
        }
        if cpu_state(id).online.load(Ordering::Acquire) {
            started += 1;
        } else {
            crate::kprintln!("smp: cpu{} did not come online", id);
        }
    }
    started
}

/// Secondary core entry from boot.S (MMU disabled, IRQ masked).
#[no_mangle]
pub extern "C" fn secondary_main(info: &SecondaryBoot) -> ! {
    let id = info.cpu as usize;
    // Enable caches with a full clean: the boot CPU already cleaned the image,
    // but the page tables may have been updated since the last clean.
    mmu::enable_on_this_cpu(true);
    let mpidr = cpu::mpidr() & gic::AFF_MASK;
    setup_cpu(id, mpidr);
    if !gic::init_cpu(id, mpidr) {
        cpu::halt();
    }
    gic::enable_percpu(id, timer::irq(), config::GIC_DEFAULT_PRIORITY);
    sched::init_cpu_idle(id, (info.stack_top as usize) - config::KERNEL_STACK_SIZE);
    timer::ensure_freq();
    timer::init_cpu();
    cpu_state(id).online.store(true, Ordering::Release);
    sched::run_idle()
}
