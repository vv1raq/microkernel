//! `input_read`: очередь touch-событий для EL0.
use super::{abi, proc, SysResult};
use crate::input::TouchEvent;

const MAX_EVENTS: usize = 64;

pub fn read(buf_va: usize, max: usize) -> SysResult<isize> {
    let pid = proc::current().ok_or(abi::ESRCH)?;
    if buf_va == 0 || max == 0 {
        return Err(abi::EINVAL);
    }
    let n = max.min(MAX_EVENTS);
    let mut events = [TouchEvent::default(); MAX_EVENTS];
    let mut k = 0;
    while k < n {
        match crate::input::touch::pop() {
            Some(e) => {
                events[k] = e;
                k += 1;
            }
            None => break,
        }
    }
    if k == 0 {
        return Ok(0);
    }
    let bytes = unsafe {
        core::slice::from_raw_parts(events.as_ptr() as *const u8, k * core::mem::size_of::<TouchEvent>())
    };
    proc::with_sys(pid, |p| p.write_user_checked(buf_va, bytes))?;
    Ok(k as isize)
}
