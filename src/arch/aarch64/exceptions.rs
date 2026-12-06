//! Обработчик исключений: вывод вектора, ESR/ELR/FAR, регистров, backtrace, halt.
//! Дамп таблиц страниц добавится вместе с MMU (этап 2).
use crate::arch::aarch64::cpu;
use crate::{config, emergency_println};
use core::arch::global_asm;
use core::ptr::{addr_of, read_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

global_asm!(include_str!("vectors.S"));

#[repr(C)]
pub struct TrapFrame {
    pub x: [u64; 31],
    /// Стек ядра на момент входа (не пользовательский SP).
    pub sp: u64,
    pub elr: u64,
    pub spsr: u64,
    pub esr: u64,
    pub far: u64,
    /// SP_EL0: пользовательский стек. Обязателен при переключении потоков.
    pub sp_el0: u64,
}

extern "C" {
    static __boot_stack_bottom: u8;
    static __boot_stack_top: u8;
}

static IN_EXCEPTION: AtomicBool = AtomicBool::new(false);

fn vector_name(idx: u64) -> (&'static str, &'static str) {
    const GROUP: [&str; 4] = [
        "Current EL, SP0",
        "Current EL, SPx",
        "Lower EL, AArch64",
        "Lower EL, AArch32",
    ];
    const KIND: [&str; 4] = ["Synchronous", "IRQ", "FIQ", "SError"];
    (GROUP[((idx >> 2) & 3) as usize], KIND[(idx & 3) as usize])
}

fn ec_name(ec: u64) -> &'static str {
    match ec {
        0x00 => "Unknown reason",
        0x01 => "Trapped WFI/WFE",
        0x0e => "Illegal execution state",
        0x15 => "SVC (AArch64)",
        0x18 => "Trapped MSR/MRS/system instruction",
        0x20 => "Instruction abort (lower EL)",
        0x21 => "Instruction abort (same EL)",
        0x22 => "PC alignment fault",
        0x24 => "Data abort (lower EL)",
        0x25 => "Data abort (same EL)",
        0x26 => "SP alignment fault",
        0x2f => "SError",
        0x30 | 0x31 => "Breakpoint",
        0x3c => "BRK instruction",
        _ => "Other",
    }
}

#[no_mangle]
pub extern "C" fn exception_dispatch(vector: u64, frame: &TrapFrame) -> ! {
    if IN_EXCEPTION.swap(true, Ordering::SeqCst) {
        emergency_println!("\n*** NESTED EXCEPTION (vector {}), halting ***", vector);
        cpu::halt();
    }
    let (group, kind) = vector_name(vector);
    let ec = (frame.esr >> 26) & 0x3f;
    emergency_println!("\n*** KERNEL EXCEPTION ***");
    emergency_println!("vector {}: {} / {}", vector, group, kind);
    emergency_println!("ESR_EL1 = {:#018x}  EC = {:#04x} ({})", frame.esr, ec, ec_name(ec));
    emergency_println!("ISS     = {:#010x}", frame.esr & 0x1ff_ffff);
    emergency_println!("ELR_EL1 = {:#018x}", frame.elr);
    emergency_println!("FAR_EL1 = {:#018x}", frame.far);
    emergency_println!("SPSR    = {:#018x}", frame.spsr);
    emergency_println!("SP      = {:#018x}", frame.sp);
    let mut i = 0;
    while i < 31 {
        if i + 1 < 31 {
            emergency_println!("x{:<2} = {:#018x}   x{:<2} = {:#018x}", i, frame.x[i], i + 1, frame.x[i + 1]);
        } else {
            emergency_println!("x{:<2} = {:#018x}", i, frame.x[i]);
        }
        i += 2;
    }
    backtrace(frame.x[29], Some(frame.elr));
    if matches!(ec, 0x20 | 0x21 | 0x24 | 0x25) {
        crate::mm::mmu::dump_va(frame.far as usize);
    }
    if matches!(ec, 0x20 | 0x21) {
        crate::mm::mmu::dump_va(frame.elr as usize);
    }
    cpu::halt()
}

/// Backtrace по цепочке frame pointer; границы — загрузочный стек
/// (в этапе 3 добавятся стеки потоков).
pub fn backtrace(mut fp: u64, pc: Option<u64>) {
    let (lo, hi) = unsafe {
        (addr_of!(__boot_stack_bottom) as u64, addr_of!(__boot_stack_top) as u64)
    };
    emergency_println!("Backtrace:");
    if let Some(pc) = pc {
        emergency_println!("  #0  {:#018x}", pc);
    }
    for n in 1..=config::BACKTRACE_MAX_DEPTH {
        let in_boot = fp >= lo && fp + 16 <= hi;
        if fp & 0xf != 0 || !(in_boot || crate::sched::stack_contains(fp as usize)) {
            break;
        }
        let rec = fp as *const u64;
        let (next, lr) = unsafe { (read_volatile(rec), read_volatile(rec.add(1))) };
        if lr == 0 {
            break;
        }
        emergency_println!("  #{:<2} {:#018x}", n, lr);
        if next <= fp {
            break;
        }
        fp = next;
    }
}
