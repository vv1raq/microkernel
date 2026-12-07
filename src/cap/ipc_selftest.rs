//! Synchronous IPC selftest. Called from `cap::selftest::run` (the ktest thread,
//! priority DEFAULT_PRIORITY). Each test thread is given its own
//! CSpace with reduced rights through the static "mailbox" `MAILBOX`.
use super::cspace::{CSpace, Handle};
use super::ipc;
use super::ops::{self, Wait};
use super::{CapError, Rights};
use crate::config;
use crate::kprintln;
use crate::sched;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

macro_rules! check {
    ($ok:ident, $cond:expr, $name:expr) => {
        if $cond {
            kprintln!("  [ ok ] {}", $name);
        } else {
            kprintln!("  [FAIL] {}", $name);
            $ok = false;
        }
    };
}

static MAILBOX: SpinLock<Option<CSpace>> = SpinLock::new(None);
static BADGE: AtomicU64 = AtomicU64::new(0);
static SRV_PRIO: AtomicU32 = AtomicU32::new(0);
static GOT: AtomicU64 = AtomicU64::new(0);
static RES: AtomicU32 = AtomicU32::new(0);
static DELAY: AtomicU64 = AtomicU64::new(0);

fn take_cs() -> Option<CSpace> {
    MAILBOX.lock().take()
}

/// Give the thread a copy of capability `src` with rights `rights` and start it.
fn launch(a: &mut CSpace, src: Handle, rights: Rights, entry: extern "C" fn(usize), prio: u8) -> Option<usize> {
    // the previous thread must have picked up its CSpace already
    while MAILBOX.lock().is_some() {
        sched::sleep_ticks(1);
    }
    let mut c = CSpace::new();
    let h = a.transfer(src, &mut c, rights, false).ok()?;
    *MAILBOX.lock() = Some(c);
    let t = sched::spawn("ipctest", entry, h.0 as usize, prio);
    if t.is_none() {
        drop(take_cs());
    }
    t
}

fn wait_zombie(tid: usize, max_ticks: u64) -> bool {
    let end = sched::ticks() + max_ticks;
    while sched::ticks() < end {
        if sched::thread_state(tid) == sched::State::Zombie {
            return true;
        }
        sched::sleep_ticks(1);
    }
    false
}

fn finish(tid: Option<usize>) -> bool {
    match tid {
        Some(t) => {
            let z = wait_zombie(t, 200);
            if z {
                sched::reap(t);
            }
            z
        }
        None => false,
    }
}

// ---------- test threads ----------

/// Echo server: three requests, replies with word+1, records the badge and its own priority.
extern "C" fn echo_server(h: usize) {
    let Some(cs) = take_cs() else { return };
    let h = Handle(h as u32);
    let me = sched::current();
    sched::sleep_ticks(3); // let the first client queue up among the senders
    let mut next = ipc::recv(&cs, h, Wait::Ticks(200));
    let mut n = 0;
    while let Ok(msg) = next {
        if n == 0 {
            BADGE.store(msg.badge, Ordering::SeqCst);
            SRV_PRIO.store(sched::thread_prio(me) as u32, Ordering::SeqCst);
        }
        let r = [msg.words[0] + 1];
        if n == 2 {
            let _ = ipc::reply(&r);
            break;
        }
        next = ipc::reply_recv(&cs, h, &r, Wait::Ticks(200));
        n += 1;
    }
}

/// Receiver without a reply (send).
extern "C" fn rx_thread(h: usize) {
    let Some(cs) = take_cs() else { return };
    sched::sleep_ticks(DELAY.load(Ordering::SeqCst));
    match ipc::recv(&cs, Handle(h as u32), Wait::Ticks(200)) {
        Ok(m) => {
            GOT.store(m.words[0], Ordering::SeqCst);
            RES.store(1, Ordering::SeqCst);
        }
        Err(_) => RES.store(9, Ordering::SeqCst),
    }
}

/// Server accepts a request and dies without replying.
extern "C" fn dead_server(h: usize) {
    let Some(cs) = take_cs() else { return };
    sched::sleep_ticks(2);
    let _ = ipc::recv(&cs, Handle(h as u32), Wait::Ticks(200));
}

/// Receiver that blocks forever (until the endpoint is destroyed).
extern "C" fn blocked_rx(h: usize) {
    let Some(cs) = take_cs() else { return };
    let code = match ipc::recv(&cs, Handle(h as u32), Wait::Forever) {
        Err(CapError::Stale) => 2,
        Err(_) => 3,
        Ok(_) => 4,
    };
    RES.store(code, Ordering::SeqCst);
}

/// Sender into a full port.
extern "C" fn port_sender(h: usize) {
    let Some(cs) = take_cs() else { return };
    let code = match ops::port_send_wait(&cs, Handle(h as u32), &[99], Wait::Forever) {
        Ok(()) => 1,
        Err(_) => 5,
    };
    RES.store(code, Ordering::SeqCst);
}

pub fn run(a: &mut CSpace) -> bool {
    let mut ok = true;
    kprintln!("sync IPC selftest:");
    let me_prio = config::DEFAULT_PRIORITY as u32;

    // ---- call / reply / reply_recv, badge, priority inheritance ----
    let ep = ops::create_endpoint(a, Rights::ALL).unwrap_or(Handle::INVALID);
    let client = a.mint(ep, Rights::SEND, 0x77).unwrap_or(Handle::INVALID);
    let src = a.dup(ep, Rights::ALL).unwrap_or(Handle::INVALID);
    check!(ok, ep != Handle::INVALID && client != Handle::INVALID && src != Handle::INVALID, "setup endpoint and badged client capability");

    check!(ok, ipc::send(a, client, &[1], Wait::Poll).err() == Some(CapError::WouldBlock), "send without receiver and Poll -> WouldBlock");
    check!(ok, ipc::recv(a, ep, Wait::Poll).err() == Some(CapError::WouldBlock), "recv without sender and Poll -> WouldBlock");
    let t0 = sched::ticks();
    check!(ok, ipc::recv(a, ep, Wait::Ticks(3)).err() == Some(CapError::Timeout) && sched::ticks() - t0 >= 3, "recv times out");
    check!(ok, ipc::recv(a, client, Wait::Poll).err() == Some(CapError::NoRights), "recv needs RECV right");
    check!(ok, ipc::send(a, ep, &[0u64; config::IPC_MSG_WORDS + 1], Wait::Poll).err() == Some(CapError::BadArgs), "oversized message rejected");
    check!(ok, ipc::reply(&[1]).err() == Some(CapError::BadArgs), "reply without a pending call rejected");
    check!(ok, ipc::call(a, client, &[1], Wait::Ticks(2)).err() == Some(CapError::Timeout), "call with no server times out");
    check!(ok, !ipc::has_pending_reply(sched::current()), "no stale reply debt after timeout");

    let srv = launch(a, src, Rights::RECV, echo_server, 1);
    check!(ok, srv.is_some(), "spawn echo server (prio 1)");
    // the server sleeps for 3 ticks: the call is queued among the senders
    let r1 = ipc::call(a, client, &[41], Wait::Ticks(200));
    check!(ok, matches!(&r1, Ok(m) if m.len == 1 && m.words[0] == 42), "call: queued sender gets reply (41 -> 42)");
    check!(ok, BADGE.load(Ordering::SeqCst) == 0x77, "server sees the client's badge");
    check!(ok, SRV_PRIO.load(Ordering::SeqCst) == me_prio, "server inherited the client's priority while serving");
    if let Some(s) = srv {
        check!(ok, sched::thread_prio(s) == 1, "server priority restored after reply");
    }
    sched::sleep_ticks(2); // by now the server is waiting in recv_q
    let r2 = ipc::call(a, client, &[100], Wait::Ticks(200));
    check!(ok, matches!(&r2, Ok(m) if m.words[0] == 101), "call: waiting receiver gets request directly (100 -> 101)");
    let r3 = ipc::call(a, client, &[7], Wait::Ticks(200));
    check!(ok, matches!(&r3, Ok(m) if m.words[0] == 8), "third call served");
    check!(ok, finish(srv), "server finished");

    // ---- send without a reply ----
    let ep2 = ops::create_endpoint(a, Rights::ALL).unwrap_or(Handle::INVALID);
    let src2 = a.dup(ep2, Rights::ALL).unwrap_or(Handle::INVALID);
    RES.store(0, Ordering::SeqCst);
    DELAY.store(0, Ordering::SeqCst);
    let rx = launch(a, src2, Rights::RECV, rx_thread, config::DEFAULT_PRIORITY);
    sched::sleep_ticks(3); // the receiver is already waiting
    check!(ok, ipc::send(a, ep2, &[5], Wait::Poll).is_ok(), "send to a waiting receiver (Poll)");
    check!(ok, finish(rx) && RES.load(Ordering::SeqCst) == 1 && GOT.load(Ordering::SeqCst) == 5, "receiver got the message");

    RES.store(0, Ordering::SeqCst);
    DELAY.store(4, Ordering::SeqCst);
    let rx = launch(a, src2, Rights::RECV, rx_thread, config::DEFAULT_PRIORITY);
    let t1 = sched::ticks();
    let sent = ipc::send(a, ep2, &[6], Wait::Ticks(200));
    check!(ok, sent.is_ok() && sched::ticks() - t1 >= 3, "send blocks until the receiver arrives");
    check!(ok, finish(rx) && RES.load(Ordering::SeqCst) == 1 && GOT.load(Ordering::SeqCst) == 6, "queued message delivered");
    check!(ok, ipc::send(a, ep2, &[1], Wait::Ticks(2)).err() == Some(CapError::Timeout), "send times out without a receiver");
    check!(ok, ipc::recv(a, ep2, Wait::Poll).err() == Some(CapError::WouldBlock), "timed-out sender left the queue");

    // ---- server death ----
    let ep3 = ops::create_endpoint(a, Rights::ALL).unwrap_or(Handle::INVALID);
    let src3 = a.dup(ep3, Rights::ALL).unwrap_or(Handle::INVALID);
    let ds = launch(a, src3, Rights::RECV, dead_server, config::DEFAULT_PRIORITY);
    let r = ipc::call(a, ep3, &[1], Wait::Ticks(200));
    check!(ok, r.err() == Some(CapError::PeerDead), "caller gets PeerDead when the server exits without reply");
    check!(ok, finish(ds), "dead server reaped");

    // ---- destroying an endpoint wakes the waiters ----
    let ep4 = ops::create_endpoint(a, Rights::ALL).unwrap_or(Handle::INVALID);
    let src4 = a.dup(ep4, Rights::ALL).unwrap_or(Handle::INVALID);
    RES.store(0, Ordering::SeqCst);
    let br = launch(a, src4, Rights::RECV, blocked_rx, config::DEFAULT_PRIORITY);
    sched::sleep_ticks(3);
    check!(ok, a.destroy(ep4).is_ok(), "destroy endpoint with a blocked receiver");
    check!(ok, finish(br) && RES.load(Ordering::SeqCst) == 2, "blocked receiver woke up with Stale");

    // ---- port: sending while waiting for space ----
    let port = ops::create_port(a, Rights::ALL).unwrap_or(Handle::INVALID);
    let psrc = a.dup(port, Rights::ALL).unwrap_or(Handle::INVALID);
    let depth = config::PORT_QUEUE_DEPTH;
    let mut filled = true;
    for i in 0..depth {
        filled &= ops::port_send(a, port, &[i as u64]).is_ok();
    }
    check!(ok, filled, "fill the port queue");
    check!(ok, ops::port_send_wait(a, port, &[0], Wait::Ticks(3)).err() == Some(CapError::Timeout), "send to a full port times out");
    RES.store(0, Ordering::SeqCst);
    let ps = launch(a, psrc, Rights::SEND, port_sender, config::DEFAULT_PRIORITY);
    sched::sleep_ticks(3);
    check!(ok, RES.load(Ordering::SeqCst) == 0, "sender is blocked on the full port");
    let first = ops::port_recv(a, port, Wait::Poll);
    check!(ok, matches!(&first, Ok(m) if m.words[0] == 0), "recv frees a slot");
    check!(ok, finish(ps) && RES.load(Ordering::SeqCst) == 1, "blocked sender completed after recv");
    check!(ok, ops::port_pending(a, port) == Ok(depth), "queue is full again");

    kprintln!("{}", if ok { "sync IPC selftest PASSED" } else { "sync IPC selftest FAILED" });
    ok
}
