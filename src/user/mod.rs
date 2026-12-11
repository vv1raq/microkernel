//! First user process (stage 6).
//!
//! The image is a small position-independent EL0 code blob from `init.S`. The
//! loader creates the process, maps the code (RX) and stack (RW) as anonymous
//! memory, copies the image via `write_user`, and starts a thread that does an
//! eret into EL0. The code and stack pages are created on page fault.
pub mod selftest;

use crate::config;
use crate::mm::aspace::{PROT_EXEC, PROT_READ, PROT_WRITE};
use crate::mm::range::align_up;
use crate::sched;
use crate::syscall::{abi, proc, SysResult};
use core::ptr::addr_of;

core::arch::global_asm!(include_str!("init.S"));

extern "C" {
    static __user_init_start: u8;
    static __user_init_end: u8;
}

fn image() -> &'static [u8] {
    unsafe {
        let start = addr_of!(__user_init_start) as *const u8;
        let end = addr_of!(__user_init_end) as *const u8;
        core::slice::from_raw_parts(start, end as usize - start as usize)
    }
}

/// Stage 3 EL0 framebuffer demo, built by `build.rs` and linked at
/// `USER_CODE_BASE`. It contains no writable data: state lives on its stack or
/// in an anonymous `mmap`.
static FB_DEMO_IMAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/fb_demo.bin"));

// The EL0 linker script hard-codes the loader's code address; catch drift here
// instead of producing a demo that jumps to the wrong place.
const _: () = assert!(config::USER_CODE_BASE == 0x10_0001_0000);

/// Create and start an EL0 process. `mode` is placed in x0 on entry.
pub fn spawn(mode: u64) -> Result<(u16, sched::Tid), isize> {
    spawn_image(image(), mode)
}

/// Launch the embedded EL0 framebuffer driver/demo on a fresh process.
pub fn spawn_fb_demo() -> Result<(u16, sched::Tid), isize> {
    spawn_image(FB_DEMO_IMAGE, 0)
}

fn spawn_image(code: &[u8], mode: u64) -> Result<(u16, sched::Tid), isize> {
    let pid = proc::create()?;
    match spawn_in(pid, code, mode) {
        Ok(tid) => Ok((pid, tid)),
        Err(e) => {
            let _ = proc::destroy(pid);
            Err(e)
        }
    }
}

fn spawn_in(pid: u16, code: &[u8], mode: u64) -> Result<sched::Tid, isize> {
    if code.is_empty() {
        return Err(abi::EINVAL);
    }
    let code_len = align_up(code.len(), config::PAGE_SIZE);
    let code_va = config::USER_CODE_BASE;
    let stack_va = config::USER_STACK_TOP - config::USER_STACK_SIZE;

    let ttbr0 = proc::with(pid, |p| -> SysResult<u64> {
        p.map_anon(code_va, code_len, PROT_READ | PROT_EXEC)?;
        p.map_anon(stack_va, config::USER_STACK_SIZE, PROT_READ | PROT_WRITE)?;
        // Guard page below the stack: a stack overflow hits it
        // instead of someone else's memory.
        p.create_stack_guard(stack_va)?;
        p.write_user_force(code_va, code)?;
        p.sync_exec(code_va, code.len());
        Ok(p.ttbr0())
    })??;

    let user_sp = config::USER_STACK_TOP - 16;
    let tid = sched::create_user_thread(
        code_va,
        user_sp,
        mode,
        config::DEFAULT_PRIORITY,
        ttbr0,
    )
    .ok_or(abi::ENOMEM)?;

    if let Err(e) = proc::bind(tid, pid) {
        sched::cancel_unstarted(tid);
        return Err(e);
    }
    sched::start(tid);
    Ok(tid)
}
