//! Goodix GT9896 (goodix-gtx8) + GENI I2C.
//!
//! Protocol from stock `goodix_ts_i2c.c`: read the report from 0x824E, header
//! [event, touch_num], then 8 bytes per point (id, x LE16, y LE16, w).
//! Controller on veux: I2C 0x4c88000, addr 0x5d, reset GPIO21, IRQ GPIO22,
//! AVDD GPIO51, DVDD GPIO44; raw coordinates 8640×19200.
use super::TouchEvent;
use crate::drivers::qcom::geni_i2c;
use crate::drivers::qcom::pinctrl;
use crate::fdt::Fdt;
use crate::sched;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicBool, Ordering};

const I2C_ADDR: u8 = 0x5d;
const REG_COORDS: u16 = 0x824E;
const REG_VERSION: u16 = 0x8240;
const RAW_MAX_X: u32 = 8640;
const RAW_MAX_Y: u32 = 19200;
const SCREEN_W: u32 = 1080;
const SCREEN_H: u32 = 2400;
const QUEUE: usize = 64;

struct State {
    q: [TouchEvent; QUEUE],
    head: usize,
    tail: usize,
    active: u32, // finger bitmask
    ready: bool,
}

static STATE: SpinLock<State> = SpinLock::new(State {
    q: [TouchEvent { x: 0, y: 0, pressure: 0, id: 0, down: 0, reserved: 0 }; QUEUE],
    head: 0,
    tail: 0,
    active: 0,
    ready: false,
});

static STARTED: AtomicBool = AtomicBool::new(false);

fn push(e: TouchEvent) {
    let mut s = STATE.lock();
    let next = (s.head + 1) % QUEUE;
    if next == s.tail {
        s.tail = (s.tail + 1) % QUEUE; // overflow: drop the old entry
    }
    let head = s.head;
    s.q[head] = e;
    s.head = next;
}

pub fn pop() -> Option<TouchEvent> {
    let mut s = STATE.lock();
    if s.head == s.tail {
        return None;
    }
    let e = s.q[s.tail];
    s.tail = (s.tail + 1) % QUEUE;
    Some(e)
}

pub fn ready() -> bool {
    STATE.lock().ready
}

fn gpio_cell(node: &crate::fdt::fdt::Node, prop: &str) -> Option<u32> {
    let p = node.prop(prop)?;
    if p.len() < 8 {
        return None;
    }
    Some(u32::from_be_bytes([p[4], p[5], p[6], p[7]]))
}

fn delay_ms(ms: u64) {
    let end = crate::drivers::timer::counter() + crate::drivers::timer::freq() / 1000 * ms;
    while crate::drivers::timer::counter() < end {
        core::hint::spin_loop();
    }
}

fn report() {
    let mut pre = [0u8; 12];
    if !geni_i2c::write_read(I2C_ADDR, REG_COORDS, &mut pre) {
        return;
    }
    let event = pre[0];
    if event & 0x80 == 0 {
        return;
    }
    let n = (pre[1] & 0x0f) as usize;
    if n > 10 {
        return;
    }
    let mut buf = [0u8; 2 + 8 * 10 + 2];
    let need = 2 + n * 8 + 2;
    buf[..12].copy_from_slice(&pre);
    if need > 12 {
        if !geni_i2c::read(I2C_ADDR, &mut buf[12..need]) {
            return;
        }
    }
    // checksum: sum of the first n*8+4 bytes == 0
    if n > 0 {
        let sum = buf[..n * 8 + 4].iter().fold(0u8, |a, &b| a.wrapping_add(b));
        if sum != 0 {
            return;
        }
    }
    let mut mask = 0u32;
    for i in 0..n {
        let p = &buf[2 + i * 8..2 + (i + 1) * 8];
        let id = (p[0] & 0x0f) as u32;
        let rx = u16::from_le_bytes([p[1], p[2]]) as u32;
        let ry = u16::from_le_bytes([p[3], p[4]]) as u32;
        let w = p[5] as u32;
        let x = (rx * SCREEN_W / RAW_MAX_X).min(SCREEN_W - 1);
        let y = (ry * SCREEN_H / RAW_MAX_Y).min(SCREEN_H - 1);
        mask |= 1 << id;
        push(TouchEvent { x, y, pressure: w, id, down: 1, reserved: 0 });
    }
    // releases for disappeared ids
    let prev = STATE.lock().active;
    let released = prev & !mask;
    if released != 0 {
        for id in 0..32 {
            if released & (1 << id) != 0 {
                push(TouchEvent { x: 0, y: 0, pressure: 0, id, down: 0, reserved: 0 });
            }
        }
    }
    STATE.lock().active = mask;
}

extern "C" fn poll_task(_: usize) {
    loop {
        report();
        sched::sleep_ticks(1);
    }
}

/// Goodix initialization: find the node, power it on, reset, verify the ID.
pub fn init(fdt: Option<&Fdt>) -> bool {
    let Some(fdt) = fdt else {
        return false;
    };
    let mut reset = 21u32;
    let mut irq_gpio = 22u32;
    let mut avdd = 51u32;
    let mut dvdd = 44u32;
    let mut addr = I2C_ADDR;
    let mut found = false;
    fdt.walk(|n| {
        if n.has_compatible("goodix,gt9896") || n.has_compatible("goodix,gtx8") {
            found = true;
            if let Some((a, _)) = n.reg(0) {
                addr = a as u8;
            }
            if let Some(v) = gpio_cell(n, "goodix,reset-gpio") {
                reset = v;
            }
            if let Some(v) = gpio_cell(n, "goodix,irq-gpio") {
                irq_gpio = v;
            }
            if let Some(v) = gpio_cell(n, "goodix,avdd-gpio") {
                avdd = v;
            }
            if let Some(v) = gpio_cell(n, "goodix,dvdd-gpio") {
                dvdd = v;
            }
        }
        true
    });
    if !found {
        return false;
    }
    if !geni_i2c::probe(fdt, 0x04c8_8000) {
        return false;
    }
    // Power and reset.
    pinctrl::gpio_out(avdd, true);
    pinctrl::gpio_out(dvdd, true);
    delay_ms(10);
    pinctrl::gpio_out(reset, false);
    delay_ms(10);
    pinctrl::gpio_out(reset, true);
    delay_ms(120);

    let mut id = [0u8; 4];
    let ok = geni_i2c::write_read(addr, REG_VERSION, &mut id);
    crate::kprintln!(
        "touch: goodix gt9896 @{:#x} i2c {} reset {} irq {} id {:02x?}",
        addr,
        geni_i2c::present(),
        reset,
        irq_gpio,
        id
    );
    if !ok {
        return false;
    }
    STATE.lock().ready = true;
    if !STARTED.swap(true, Ordering::AcqRel) {
        let _ = sched::spawn("touch", poll_task, 0, crate::config::DEFAULT_PRIORITY);
    }
    true
}
