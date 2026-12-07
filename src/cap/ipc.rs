//! Synchronous IPC on top of Endpoint (unbuffered rendezvous).
//!
//! * `send`       — deliver a message to the receiver; waits until someone accepts it.
//! * `recv`       — accept a message; waits for a sender.
//! * `call`       — send + wait for a reply (the client blocks until `reply`).
//! * `reply`      — reply to the last accepted `call` (one-shot).
//! * `reply_recv` — reply and immediately accept the next request (server loop).
//!
//! Each thread's IPC state lives in the `ObjTable::ipc` table and is protected by the
//! same lock as the objects, so delivering a message + changing the states of both
//! threads is atomic. Wakes and priority changes are done after
//! releasing the lock.
//!
//! Priority inheritance: when the server accepts a `call`, its priority
//! is raised to the client's priority (`sched::boost`); `reply` restores the base priority.
//!
#![allow(clippy::needless_pass_by_ref_mut, clippy::unnecessary_mut_passed)]
//! Waiting: `Wait::Poll` does not wait for a partner (`WouldBlock`), `Wait::Ticks(n)`
//! bounds the rendezvous wait. Waiting for a reply to a `call` after the
//! server has accepted the request is unconditional: the server must reply, and if it
//! exits the client gets `PeerDead` (see `thread_exit`).
use super::cspace::{CSpace, Handle};
use super::object::{self, Message, ObjRef, ObjTable, ObjType};
use super::ops::Wait;
use super::{CapError, Rights};
use crate::config::{self, IPC_MSG_WORDS};
use crate::sched;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum St {
    /// The thread is not participating in IPC.
    Idle,
    /// Sitting in an endpoint queue (send_q or recv_q).
    Queued,
    /// The call was accepted by the server; waiting for reply.
    AwaitReply,
    /// The partner finished the exchange: the result is in `msg`/`err`.
    Done,
}

/// A thread's IPC state.
#[derive(Clone, Copy)]
pub struct ThreadIpc {
    pub(super) st: St,
    /// Endpoint in whose queue the thread sits (when `Queued`).
    pub(super) ep: ObjRef,
    pub(super) is_call: bool,
    /// Outgoing message (while queued) / received message (after `Done`).
    pub(super) msg: Message,
    pub(super) err: Option<CapError>,
    /// tid + 1 of the client the server still owes a reply to (0 — none).
    pub(super) reply_to1: usize,
}

impl ThreadIpc {
    pub const NEW: ThreadIpc =
        ThreadIpc { st: St::Idle, ep: ObjRef::NULL, is_call: false, msg: Message::ZERO, err: None, reply_to1: 0 };
}

/// What to do after releasing the lock.
struct Out {
    wake: Option<usize>,
    /// (whom, whose priority to take)
    boost: Option<(usize, usize)>,
    /// The exchange completed without waiting.
    immediate: bool,
}

fn apply(o: &Out) {
    // priority first, then wake: the woken thread sees it immediately
    if let Some((who, from)) = o.boost {
        sched::boost(who, sched::thread_prio(from));
    }
    if let Some(w) = o.wake {
        sched::wake(w);
    }
}

fn make_msg(badge: u64, words: &[u64]) -> Message {
    let mut m = Message::ZERO;
    m.badge = badge;
    m.len = words.len();
    m.words[..words.len()].copy_from_slice(words);
    m
}

fn dequeue_self(t: &mut ObjTable, ep: ObjRef, tid: usize) {
    if let Ok(e) = t.ep_mut(ep) {
        e.send_q.remove(tid);
        e.recv_q.remove(tid);
    }
}

/// Leave the queue (timeout/destruction). false — the partner got there first.
fn cancel_queued(me: usize) -> bool {
    object::with(|t| {
        if t.ipc[me].st != St::Queued {
            return false;
        }
        let ep = t.ipc[me].ep;
        dequeue_self(t, ep, me);
        let i = &mut t.ipc[me];
        let keep = i.reply_to1;
        *i = ThreadIpc::NEW;
        i.reply_to1 = keep;
        true
    })
}

/// Take the exchange result and return the thread to Idle (the reply debt is preserved).
fn collect(me: usize) -> Result<Message, CapError> {
    object::with(|t| {
        let i = &mut t.ipc[me];
        let (err, msg) = (i.err, i.msg);
        i.st = St::Idle;
        i.is_call = false;
        i.err = None;
        i.ep = ObjRef::NULL;
        match err {
            Some(e) => Err(e),
            None => Ok(msg),
        }
    })
}

/// Wait for `Done`. The capability is rechecked on every iteration.
fn wait_done(cs: &CSpace, h: Handle, wait: Wait, me: usize) -> Result<Message, CapError> {
    let deadline = match wait {
        Wait::Ticks(n) => sched::ticks().saturating_add(n),
        _ => 0,
    };
    loop {
        let st = object::with(|t| t.ipc[me].st);
        match st {
            St::Done => break,
            St::Idle => return Err(CapError::BadArgs),
            St::AwaitReply => sched::block_current(),
            St::Queued => {
                if let Err(e) = cs.info(h) {
                    if cancel_queued(me) {
                        return Err(e);
                    }
                    continue;
                }
                match wait {
                    Wait::Ticks(_) => {
                        if sched::ticks() >= deadline {
                            if cancel_queued(me) {
                                return Err(CapError::Timeout);
                            }
                            continue;
                        }
                        sched::sleep_ticks(1);
                    }
                    _ => sched::block_current(),
                }
            }
        }
    }
    collect(me)
}

fn send_like(cs: &CSpace, h: Handle, words: &[u64], wait: Wait, call: bool) -> Result<Message, CapError> {
    if words.len() > IPC_MSG_WORDS {
        return Err(CapError::BadArgs);
    }
    let me = sched::current();
    let cap = cs.lookup(h, ObjType::Endpoint, Rights::SEND)?;
    let msg = make_msg(cap.badge, words);
    let out = object::with(|t| -> Result<Out, CapError> {
        if t.ipc[me].st != St::Idle {
            return Err(CapError::Busy);
        }
        let rcv = {
            let e = t.ep_mut(cap.obj)?;
            e.recv_q.pop()
        };
        match rcv {
            Some(r) => {
                {
                    let ri = &mut t.ipc[r];
                    ri.msg = msg;
                    ri.st = St::Done;
                    ri.err = None;
                    if call {
                        ri.reply_to1 = me + 1;
                    }
                }
                if call {
                    let mi = &mut t.ipc[me];
                    mi.st = St::AwaitReply;
                    mi.is_call = true;
                    mi.err = None;
                }
                Ok(Out { wake: Some(r), boost: if call { Some((r, me)) } else { None }, immediate: !call })
            }
            None => {
                if wait == Wait::Poll {
                    return Err(CapError::WouldBlock);
                }
                {
                    let e = t.ep_mut(cap.obj)?;
                    if !e.send_q.push(me) {
                        return Err(CapError::QueueFull);
                    }
                }
                let mi = &mut t.ipc[me];
                mi.st = St::Queued;
                mi.ep = cap.obj;
                mi.is_call = call;
                mi.msg = msg;
                mi.err = None;
                Ok(Out { wake: None, boost: None, immediate: false })
            }
        }
    })?;
    apply(&out);
    if out.immediate {
        return Ok(Message::ZERO);
    }
    wait_done(cs, h, wait, me)
}

/// Send a message; return once the receiver has accepted it.
pub fn send(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<(), CapError> {
    send_like(cs, h, words, wait, false).map(|_| ())
}

/// Request-response: send and wait for the server's `reply`.
pub fn call(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<Message, CapError> {
    send_like(cs, h, words, wait, true)
}

/// Accept a message. If it is a `call`, the thread keeps a `reply` debt.
/// While the debt is outstanding, a new `recv` is impossible (`Busy`) — use `reply_recv`.
pub fn recv(cs: &CSpace, h: Handle, wait: Wait) -> Result<Message, CapError> {
    let me = sched::current();
    let cap = cs.lookup(h, ObjType::Endpoint, Rights::RECV)?;
    let out = object::with(|t| -> Result<Out, CapError> {
        if t.ipc[me].st != St::Idle || t.ipc[me].reply_to1 != 0 {
            return Err(CapError::Busy);
        }
        let snd = {
            let e = t.ep_mut(cap.obj)?;
            e.send_q.pop()
        };
        match snd {
            Some(s) => {
                let (msg, is_call) = {
                    let si = &t.ipc[s];
                    (si.msg, si.is_call)
                };
                {
                    let si = &mut t.ipc[s];
                    if is_call {
                        si.st = St::AwaitReply;
                    } else {
                        si.st = St::Done;
                        si.err = None;
                    }
                }
                {
                    let mi = &mut t.ipc[me];
                    mi.msg = msg;
                    mi.st = St::Done;
                    mi.err = None;
                    if is_call {
                        mi.reply_to1 = s + 1;
                    }
                }
                Ok(Out {
                    wake: if is_call { None } else { Some(s) },
                    boost: if is_call { Some((me, s)) } else { None },
                    immediate: true,
                })
            }
            None => {
                if wait == Wait::Poll {
                    return Err(CapError::WouldBlock);
                }
                {
                    let e = t.ep_mut(cap.obj)?;
                    if !e.recv_q.push(me) {
                        return Err(CapError::QueueFull);
                    }
                }
                let mi = &mut t.ipc[me];
                mi.st = St::Queued;
                mi.ep = cap.obj;
                mi.is_call = false;
                mi.err = None;
                Ok(Out { wake: None, boost: None, immediate: false })
            }
        }
    })?;
    apply(&out);
    if out.immediate {
        return collect(me);
    }
    wait_done(cs, h, wait, me)
}

/// Reply to the last accepted `call`.
pub fn reply(words: &[u64]) -> Result<(), CapError> {
    if words.len() > IPC_MSG_WORDS {
        return Err(CapError::BadArgs);
    }
    let me = sched::current();
    let client = object::with(|t| -> Result<usize, CapError> {
        let r1 = t.ipc[me].reply_to1;
        if r1 == 0 {
            return Err(CapError::BadArgs);
        }
        t.ipc[me].reply_to1 = 0;
        let c = r1 - 1;
        if t.ipc[c].st != St::AwaitReply {
            return Err(CapError::Stale);
        }
        let ci = &mut t.ipc[c];
        ci.msg = make_msg(0, words);
        ci.st = St::Done;
        ci.err = None;
        Ok(c)
    })?;
    // restore the base priority before waking the client
    sched::unboost(me);
    sched::wake(client);
    Ok(())
}

/// Whether the thread has an unanswered `call`.
pub fn has_pending_reply(tid: usize) -> bool {
    tid < config::MAX_THREADS && object::with(|t| t.ipc[tid].reply_to1 != 0)
}

/// Reply and accept the next request (the main server loop).
pub fn reply_recv(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<Message, CapError> {
    reply(words)?;
    recv(cs, h, wait)
}

/// Called when a thread exits: a client waiting for a reply gets `PeerDead`,
/// waiting in queues is cancelled, and the state is reset.
pub fn thread_exit(tid: usize) {
    if tid >= config::MAX_THREADS {
        return;
    }
    let wake = object::with(|t| {
        if t.ipc[tid].st == St::Queued {
            let ep = t.ipc[tid].ep;
            dequeue_self(t, ep, tid);
        }
        let mut w = None;
        let r1 = t.ipc[tid].reply_to1;
        if r1 != 0 {
            let c = r1 - 1;
            if t.ipc[c].st == St::AwaitReply {
                let ci = &mut t.ipc[c];
                ci.st = St::Done;
                ci.err = Some(CapError::PeerDead);
                w = Some(c);
            }
        }
        t.ipc[tid] = ThreadIpc::NEW;
        w
    });
    if let Some(c) = wake {
        sched::wake(c);
    }
}
