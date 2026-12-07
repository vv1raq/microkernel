//! Кольцевой буфер ввода консоли.
//!
//! Байты кладёт обработчик прерывания UART, забирает поток шелла через
//! `read_byte`. Буфер переживает переполнение (старые байты теряются, новые
//! сохраняются), поэтому ввод не блокирует IRQ.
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

/// Положить байт в очередь (из IRQ). При переполнении байт отбрасывается.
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

/// Забрать байт, если он есть.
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

/// Сколько байт потеряно из-за переполнения (диагностика).
pub fn lost() -> u32 {
    RX.lock().lost
}
