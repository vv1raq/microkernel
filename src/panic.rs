use crate::arch::aarch64::{cpu, exceptions};
use crate::emergency_println;
use core::panic::PanicInfo;

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    emergency_println!("\n*** KERNEL PANIC ***\n{}", info);
    exceptions::backtrace(cpu::read_fp(), None);
    cpu::halt()
}
