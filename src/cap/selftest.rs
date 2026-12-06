//! Самотест capabilities. Запускается из потока ядра ktest (нужен планировщик
//! для проверки блокирующего приёма).
use super::cspace::{CSpace, Handle};
use super::object::{self, ObjType};
use super::ops::{self, Dir, Wait};
use super::{CapError, Rights};
use crate::config::{self, PAGE_SIZE};
use crate::kprintln;
use crate::mm::aspace::{AddressSpace, PROT_READ, PROT_WRITE};
use crate::mm::pmm;
use crate::sched;
use crate::sync::SpinLock;
use core::sync::atomic::{AtomicBool, Ordering};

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

static SENDER_CS: SpinLock<Option<CSpace>> = SpinLock::new(None);
static SENDER_DONE: AtomicBool = AtomicBool::new(false);

/// Поток-отправитель: имеет собственную CSpace с capability только на SEND.
extern "C" fn sender(h: usize) {
    let cs = SENDER_CS.lock().take();
    if let Some(cs) = cs {
        sched::sleep_ticks(4);
        let _ = ops::port_send(&cs, Handle(h as u32), &[0xfeed, 0xbeef]);
    } // CSpace закрывается здесь (Drop) — ссылки на порт отпускаются
    SENDER_DONE.store(true, Ordering::SeqCst);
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

pub fn run() -> bool {
    let mut ok = true;
    kprintln!("capability selftest:");
    let base_objs = object::live_count();
    let (_, free0) = pmm::stats();

    let mut a = CSpace::new();
    let mut b = CSpace::new();

    // ---- создание объектов ----
    let ep = ops::create_endpoint(&mut a, Rights::ALL);
    let port = ops::create_port(&mut a, Rights::ALL);
    let shm = ops::create_shm(&mut a, 2, Rights::ALL);
    let prc = ops::create_process(&mut a, 7, Rights::ALL);
    let thr = ops::create_thread(&mut a, 9, Rights::ALL);
    check!(ok, ep.is_ok() && port.is_ok() && shm.is_ok() && prc.is_ok() && thr.is_ok(), "create endpoint/port/shm/process/thread");
    let (ep, port, shm, prc, thr) = (
        ep.unwrap_or(Handle::INVALID),
        port.unwrap_or(Handle::INVALID),
        shm.unwrap_or(Handle::INVALID),
        prc.unwrap_or(Handle::INVALID),
        thr.unwrap_or(Handle::INVALID),
    );
    check!(ok, a.count() == 5 && object::live_count() == base_objs + 5, "5 capabilities -> 5 live objects");
    check!(
        ok,
        a.info(ep).map(|c| c.ty) == Ok(ObjType::Endpoint)
            && a.info(port).map(|c| c.ty) == Ok(ObjType::Port)
            && a.info(shm).map(|c| c.ty) == Ok(ObjType::Shm),
        "info reports object types"
    );
    check!(
        ok,
        ops::object_id(&a, prc, ObjType::Process) == Ok(7) && ops::object_id(&a, thr, ObjType::Thread) == Ok(9),
        "process/thread objects keep their ids"
    );
    check!(ok, ops::create_shm(&mut a, 0, Rights::ALL).err() == Some(CapError::BadArgs), "shm of 0 pages rejected");

    // ---- проверки handle / типов / прав ----
    check!(ok, a.info(Handle::INVALID).err() == Some(CapError::InvalidHandle), "invalid handle rejected");
    check!(ok, a.info(Handle(63)).err() == Some(CapError::InvalidHandle), "unused slot rejected");
    check!(ok, a.lookup(ep, ObjType::Port, Rights::NONE).err() == Some(CapError::WrongType), "wrong object type rejected");

    // ---- dup: права только уменьшаются ----
    let send_only = a.dup(port, Rights::SEND).unwrap_or(Handle::INVALID);
    check!(ok, a.lookup(send_only, ObjType::Port, Rights::SEND).is_ok(), "dup with reduced rights");
    check!(ok, a.lookup(send_only, ObjType::Port, Rights::RECV).err() == Some(CapError::NoRights), "reduced cap lacks RECV");
    check!(ok, a.dup(send_only, Rights::SEND).err() == Some(CapError::NoRights), "dup without DUP right rejected");
    let sd = a.dup(port, Rights::SEND | Rights::DUP | Rights::GRANT).unwrap_or(Handle::INVALID);
    check!(ok, a.dup(sd, Rights::SEND | Rights::RECV).err() == Some(CapError::NoRights), "rights escalation rejected");
    check!(ok, a.dup(port, Rights(1 << 20)).err() == Some(CapError::NoRights), "unknown rights bits rejected");

    // ---- close / поколения handle ----
    let tmp = a.dup(ep, Rights::SEND).unwrap_or(Handle::INVALID);
    check!(ok, a.close(tmp).is_ok() && a.info(tmp).err() == Some(CapError::InvalidHandle), "closed handle becomes invalid");
    let tmp2 = a.dup(ep, Rights::SEND).unwrap_or(Handle::INVALID);
    check!(ok, tmp2 != tmp && a.info(tmp).err() == Some(CapError::InvalidHandle), "reused slot gets a new generation");
    check!(ok, a.close(tmp2).is_ok() && a.close(tmp2).err() == Some(CapError::InvalidHandle), "double close rejected");

    // ---- счётчик ссылок и освобождение ----
    {
        let before = object::live_count();
        let p3 = ops::create_port(&mut a, Rights::ALL).unwrap_or(Handle::INVALID);
        let p3b = a.dup(p3, Rights::ALL).unwrap_or(Handle::INVALID);
        check!(ok, object::live_count() == before + 1, "dup does not create a new object");
        let _ = a.close(p3);
        check!(ok, object::live_count() == before + 1 && a.info(p3b).is_ok(), "object survives while a capability remains");
        let _ = a.close(p3b);
        check!(ok, object::live_count() == before, "last close frees the object");
    }

    // ---- transfer ----
    let g = a.dup(port, Rights::SEND | Rights::GRANT | Rights::DUP).unwrap_or(Handle::INVALID);
    let hb = a.transfer(g, &mut b, Rights::SEND, false).unwrap_or(Handle::INVALID);
    check!(ok, b.lookup(hb, ObjType::Port, Rights::SEND).is_ok() && a.info(g).is_ok(), "transfer (copy) keeps the source");
    check!(ok, b.lookup(hb, ObjType::Port, Rights::RECV).err() == Some(CapError::NoRights), "receiver gets reduced rights");
    let ng = a.dup(port, Rights::SEND | Rights::DUP).unwrap_or(Handle::INVALID);
    check!(ok, a.transfer(ng, &mut b, Rights::SEND, false).err() == Some(CapError::NoRights), "transfer without GRANT rejected");
    let mv = a.dup(port, Rights::SEND | Rights::GRANT).unwrap_or(Handle::INVALID);
    let hm = a.transfer(mv, &mut b, Rights::SEND, true).unwrap_or(Handle::INVALID);
    check!(ok, b.info(hm).is_ok() && a.info(mv).err() == Some(CapError::InvalidHandle), "transfer (move) closes the source");
    let nodup = a.dup(port, Rights::SEND | Rights::GRANT).unwrap_or(Handle::INVALID);
    check!(ok, a.transfer(nodup, &mut b, Rights::SEND, false).err() == Some(CapError::NoRights), "copy-transfer needs DUP");

    // ---- badge (mint) ----
    let bh = a.mint(port, Rights::SEND, 0x42).unwrap_or(Handle::INVALID);
    check!(ok, ops::port_send(&a, bh, &[1, 2, 3]).is_ok(), "send through badged capability");
    let m = ops::port_recv(&a, port, Wait::Poll);
    check!(
        ok,
        matches!(&m, Ok(m) if m.badge == 0x42 && m.len == 3 && m.words[..3] == [1, 2, 3]),
        "receiver sees badge and payload"
    );
    let bh2 = a.mint(port, Rights::SEND | Rights::DUP, 0x43).unwrap_or(Handle::INVALID);
    check!(ok, a.mint(bh2, Rights::SEND, 7).err() == Some(CapError::BadArgs), "re-minting a badged capability rejected");
    check!(ok, a.mint(port, Rights::SEND, 0).err() == Some(CapError::BadArgs), "zero badge rejected");
    check!(ok, a.mint(bh, Rights::SEND, 9).err() == Some(CapError::NoRights), "mint without DUP rejected");

    // ---- очередь порта ----
    let depth = config::PORT_QUEUE_DEPTH;
    let mut filled = true;
    for i in 0..depth {
        filled &= ops::port_send(&a, port, &[i as u64]).is_ok();
    }
    check!(ok, filled && ops::port_pending(&a, port) == Ok(depth), "port queue fills to its depth");
    check!(ok, ops::port_send(&a, port, &[0]).err() == Some(CapError::QueueFull), "full queue rejects send");
    check!(ok, ops::port_send(&a, port, &[0u64; config::IPC_MSG_WORDS + 1]).err() == Some(CapError::BadArgs), "oversized message rejected");
    let mut fifo = true;
    for i in 0..depth {
        fifo &= matches!(ops::port_recv(&a, port, Wait::Poll), Ok(m) if m.words[0] == i as u64 && m.len == 1);
    }
    check!(ok, fifo, "messages are received in FIFO order");
    check!(ok, ops::port_recv(&a, port, Wait::Poll).err() == Some(CapError::QueueEmpty), "empty queue: poll returns QueueEmpty");
    check!(ok, ops::port_send(&a, send_only, &[1]).is_ok() && ops::port_recv(&a, send_only, Wait::Poll).err() == Some(CapError::NoRights), "recv needs RECV right");
    let _ = ops::port_recv(&a, port, Wait::Poll);

    // ---- блокирующий приём ----
    let t0 = sched::ticks();
    check!(ok, ops::port_recv(&a, port, Wait::Ticks(3)).err() == Some(CapError::Timeout) && sched::ticks() - t0 >= 3, "timed recv on empty port times out");
    {
        let mut c = CSpace::new();
        let hs = a.transfer(sd, &mut c, Rights::SEND, false).unwrap_or(Handle::INVALID);
        *SENDER_CS.lock() = Some(c);
        SENDER_DONE.store(false, Ordering::SeqCst);
        let t = sched::spawn("capsend", sender, hs.0 as usize, config::DEFAULT_PRIORITY);
        check!(ok, t.is_some() && hs != Handle::INVALID, "spawn sender thread");
        let t1 = sched::ticks();
        let r = ops::port_recv(&a, port, Wait::Ticks(200));
        let dt = sched::ticks() - t1;
        check!(
            ok,
            matches!(&r, Ok(m) if m.len == 2 && m.words[0] == 0xfeed && m.words[1] == 0xbeef),
            "blocking recv gets message from another thread"
        );
        check!(ok, dt >= 3 && dt < 100, "receiver was blocked until the send");
        if let Some(t) = t {
            check!(ok, wait_zombie(t, 100) && SENDER_DONE.load(Ordering::SeqCst), "sender finished");
            sched::reap(t);
        }
    }

    // ---- endpoint: очереди ожидания ----
    check!(ok, ops::endpoint_enqueue(&a, ep, Dir::Recv, 20).is_ok() && ops::endpoint_enqueue(&a, ep, Dir::Recv, 21).is_ok(), "endpoint: enqueue receivers");
    check!(
        ok,
        ops::endpoint_dequeue(&a, ep, Dir::Recv) == Ok(Some(20)) && ops::endpoint_dequeue(&a, ep, Dir::Recv) == Ok(Some(21)) && ops::endpoint_dequeue(&a, ep, Dir::Recv) == Ok(None),
        "endpoint: waiters dequeued FIFO"
    );
    check!(ok, ops::endpoint_enqueue(&a, port, Dir::Send, 1).err() == Some(CapError::WrongType), "endpoint ops reject other types");

    // ---- revoke ----
    {
        let nr = a.dup(ep, Rights::SEND | Rights::RECV | Rights::DUP).unwrap_or(Handle::INVALID);
        check!(ok, a.revoke(nr).err() == Some(CapError::NoRights), "revoke needs REVOKE right");
        let tr = a.dup(ep, Rights::ALL).unwrap_or(Handle::INVALID);
        let hr = a.transfer(tr, &mut b, Rights::SEND | Rights::RECV, false).unwrap_or(Handle::INVALID);
        check!(ok, b.lookup(hr, ObjType::Endpoint, Rights::SEND).is_ok(), "foreign copy works before revoke");
        check!(ok, a.revoke(ep).is_ok(), "revoke");
        check!(ok, b.lookup(hr, ObjType::Endpoint, Rights::SEND).err() == Some(CapError::Revoked), "foreign copy is revoked");
        check!(ok, a.info(tr).err() == Some(CapError::Revoked) && a.info(nr).err() == Some(CapError::Revoked), "sibling copies are revoked");
        check!(ok, a.lookup(ep, ObjType::Endpoint, Rights::ALL).is_ok(), "revoking capability stays valid");
        let fresh = a.dup(ep, Rights::SEND).unwrap_or(Handle::INVALID);
        check!(ok, a.info(fresh).is_ok(), "new copies after revoke are valid");
        let _ = a.close(fresh);
        check!(ok, b.close(hr).is_ok() && a.close(tr).is_ok() && a.close(nr).is_ok(), "revoked capabilities can be closed");
    }

    // ---- destroy ----
    {
        let before = object::live_count();
        let p2 = ops::create_port(&mut a, Rights::ALL).unwrap_or(Handle::INVALID);
        let p2g = a.dup(p2, Rights::ALL).unwrap_or(Handle::INVALID);
        let hd = a.transfer(p2g, &mut b, Rights::RECV, false).unwrap_or(Handle::INVALID);
        let nm = a.dup(p2, Rights::SEND).unwrap_or(Handle::INVALID);
        check!(ok, a.destroy(nm).err() == Some(CapError::NoRights), "destroy needs MANAGE right");
        check!(ok, a.destroy(p2).is_ok() && object::live_count() == before, "destroy frees the object");
        check!(ok, b.info(hd).err() == Some(CapError::Stale) && a.info(nm).err() == Some(CapError::Stale), "all capabilities become stale");
        check!(ok, ops::port_recv(&b, hd, Wait::Poll).err() == Some(CapError::Stale), "operations on stale capability fail");
        check!(ok, b.close(hd).is_ok() && a.close(nm).is_ok() && a.info(p2).err() == Some(CapError::InvalidHandle), "stale capabilities can be closed");
        // новый объект в том же слоте не воскрешает старые capability
        let p4 = ops::create_port(&mut a, Rights::ALL).unwrap_or(Handle::INVALID);
        check!(ok, b.info(hd).err() == Some(CapError::InvalidHandle), "stale handle does not alias a new object");
        let _ = a.close(p4);
    }

    // ---- shared memory ----
    match AddressSpace::new() {
        Err(_) => check!(ok, false, "aspace for shm test"),
        Ok(mut asp) => {
            let va = config::USER_VA_BASE;
            let rw = a.dup(shm, Rights::MAP | Rights::READ | Rights::WRITE).unwrap_or(Handle::INVALID);
            let ro = a.dup(shm, Rights::MAP | Rights::READ).unwrap_or(Handle::INVALID);
            check!(ok, ops::shm_map(&a, ro, &mut asp, va, PROT_READ | PROT_WRITE).err() == Some(CapError::NoRights), "map RW through read-only capability rejected");
            check!(ok, ops::shm_map(&a, port, &mut asp, va, PROT_READ).err() == Some(CapError::WrongType), "map of a non-shm object rejected");
            let mapping = ops::shm_map(&a, rw, &mut asp, va, PROT_READ | PROT_WRITE);
            check!(ok, mapping.is_ok(), "shm_map RW");
            if let Ok(mp) = mapping {
                check!(ok, mp.len == 2 * PAGE_SIZE && asp.translate(va + PAGE_SIZE).is_some(), "both pages are mapped");
                let (pa, len) = ops::shm_phys(&a, rw, Rights::READ).unwrap_or((0, 0));
                check!(ok, pa != 0 && len == 2 * PAGE_SIZE, "shm_phys reports region");
                unsafe { *(pa as *mut u32) = 0xcafe_f00d };
                let mut buf = [0u8; 4];
                check!(ok, asp.read_user(va, &mut buf).is_ok() && u32::from_le_bytes(buf) == 0xcafe_f00d, "user mapping sees kernel writes");
                check!(ok, a.destroy(shm).err() == Some(CapError::Busy), "destroy of a mapped region is Busy");
                // закрыть все capability: страницы остаются, пока есть отображение
                let (_, free_mapped) = pmm::stats();
                let _ = a.close(rw);
                let _ = a.close(ro);
                let _ = a.close(shm);
                let (_, free_after_close) = pmm::stats();
                check!(ok, free_after_close == free_mapped && asp.translate(va).is_some(), "mapping keeps region alive after close");
                check!(ok, ops::shm_unmap(&mut asp, mp).is_ok() && asp.translate(va).is_none(), "shm_unmap");
                let (_, free_freed) = pmm::stats();
                check!(ok, free_freed == free_after_close + 2, "region freed after the last unmap");
            }
            drop(asp);
        }
    }

    // ---- переполнение таблиц ----
    {
        let mut c = CSpace::new();
        let r0 = a.info(ep).map(|x| x.obj).ok().and_then(object::refs).unwrap_or(0);
        let mut n = 0;
        let mut last = Ok(Handle::INVALID);
        while n <= config::MAX_CAPS_PER_PROC {
            last = a.transfer_dup_for_test(ep, &mut c);
            if last.is_err() {
                break;
            }
            n += 1;
        }
        check!(ok, n == config::MAX_CAPS_PER_PROC && last.err() == Some(CapError::TableFull), "capability table has a hard limit");
        let r1 = a.info(ep).map(|x| x.obj).ok().and_then(object::refs).unwrap_or(0);
        check!(ok, r1 == r0 + config::MAX_CAPS_PER_PROC as u32, "each capability holds one reference");
        drop(c);
        let r2 = a.info(ep).map(|x| x.obj).ok().and_then(object::refs).unwrap_or(0);
        check!(ok, r2 == r0, "dropping a CSpace releases its references");
    }
    {
        let before = object::live_count();
        let mut d = CSpace::new();
        let mut err = None;
        for _ in 0..config::MAX_CAPS_PER_PROC {
            if let Err(e) = ops::create_port(&mut d, Rights::ALL) {
                err = Some(e);
                break;
            }
        }
        check!(ok, err == Some(CapError::NoObjects), "port pool exhaustion reported as NoObjects");
        drop(d);
        check!(ok, object::live_count() == before, "pool recovers after release");
    }

    // ---- синхронный IPC и блокирующая отправка в порт ----
    ok &= super::ipc_selftest::run(&mut a);

    // ---- итоговая утечка ----
    drop(a);
    drop(b);
    check!(ok, object::live_count() == base_objs, "no object leak");
    let (_, free1) = pmm::stats();
    check!(ok, free1 == free0, "no page leak");
    let (live, max) = ops::object_stats();
    kprintln!("  objects: {} / {} live", live, max);
    kprintln!("{}", if ok { "capability selftest PASSED" } else { "capability selftest FAILED" });
    ok
}

impl CSpace {
    /// Тестовый помощник: скопировать capability в чужую таблицу с полными правами.
    fn transfer_dup_for_test(&mut self, h: Handle, dst: &mut CSpace) -> Result<Handle, CapError> {
        let c = self.info(h)?;
        dst.insert(c.obj, Rights::SEND, c.badge)
    }
}
