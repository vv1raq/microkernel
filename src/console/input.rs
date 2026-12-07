//! Console input ring buffer.
//!
//! The UART interrupt handler pushes bytes and the shell thread pulls them via
//! `read_byte`. The buffer survives overflow (old bytes are lost, new ones are
//! kept), so input never blocks IRQs.
use crate::sync::SpinLock;

const RX_CAP: usize = 256;

struct RxRing {
    buf: [u8; RX_CAP],
    head: usize,
    tail: usize,
    lost: u32,
}

static RX: SpinLock<RxRing> = SpinLock::new(RxRing {
    buf: [0; RX_CAP],
    head: 0,
    tail: 0,
    lost: 0,
});

/// Put a byte into the queue (from IRQ). On overflow the byte is dropped.
pub fn push(b: u8) {
    let mut r = RX.lock();
    let next = (r.head + 1) % RX_CAP;
    if next == r.tail {
        r.lost = r.lost.wrapping_add(1);
        return;
    }
    let head = r.head;
    r.buf[head] = b;
    r.head = next;
}

/// Take a byte if one is available.
pub fn pop() -> Option<u8> {
    let mut r = RX.lock();
    if r.head == r.tail {
        return None;
    }
    let b = r.buf[r.tail];
    r.tail = (r.tail + 1) % RX_CAP;
    Some(b)
}

pub fn available() -> usize {
    let r = RX.lock();
    (r.head + RX_CAP - r.tail) % RX_CAP
}

/// Number of bytes lost to overflow (diagnostics).
pub fn lost() -> u32 {
    RX.lock().lost
}
