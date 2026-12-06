use core::arch::global_asm;

global_asm!(include_str!("switch.S"));

/// Сохранённый контекст потока ядра: x19..x30 и sp.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Context {
    pub regs: [u64; 12],
    pub sp: u64,
}

impl Context {
    pub const ZERO: Context = Context { regs: [0; 12], sp: 0 };

    /// Контекст нового потока: первое переключение попадает в thread_start.
    pub fn new(entry: usize, arg: usize, stack_top: usize) -> Self {
        let mut c = Self::ZERO;
        c.regs[0] = entry as u64; // x19
        c.regs[1] = arg as u64; // x20
        c.regs[11] = thread_start as usize as u64; // x30
        c.sp = (stack_top & !0xf) as u64;
        c
    }
}

extern "C" {
    pub fn cpu_switch(prev: *mut Context, next: *const Context);
    fn thread_start();
}
