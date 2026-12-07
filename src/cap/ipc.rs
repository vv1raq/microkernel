//! Синхронный IPC поверх Endpoint (рандеву без буферизации).
//!
//! * `send`       — передать сообщение получателю; ждёт, пока его кто-то примет.
//! * `recv`       — принять сообщение; ждёт отправителя.
//! * `call`       — send + ожидание ответа (клиент блокируется до `reply`).
//! * `reply`      — ответить на последний принятый `call` (одноразово).
//! * `reply_recv` — ответить и сразу принять следующий запрос (цикл сервера).
//!
//! Состояние IPC каждого потока лежит в таблице `ObjTable::ipc` и защищено тем
//! же локом, что и объекты, поэтому передача сообщения + смена состояний обоих
//! потоков атомарны. Пробуждения и изменения приоритета делаются после
//! отпускания лока.
//!
//! Наследование приоритета: когда сервер принимает `call`, его приоритет
//! поднимается до приоритета клиента (`sched::boost`); `reply` возвращает базовый.
//!
#![allow(clippy::needless_pass_by_ref_mut, clippy::unnecessary_mut_passed)]
//! Ожидание: `Wait::Poll` не ждёт партнёра (`WouldBlock`), `Wait::Ticks(n)`
//! ограничивает ожидание рандеву. Ожидание ответа на `call` после того, как
//! сервер принял запрос, безусловное: сервер обязан ответить, а при его
//! завершении клиент получает `PeerDead` (см. `thread_exit`).
use super::cspace::{CSpace, Handle};
use super::object::{self, Message, ObjRef, ObjTable, ObjType};
use super::ops::Wait;
use super::{CapError, Rights};
use crate::config::{self, IPC_MSG_WORDS};
use crate::sched;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum St {
    /// Поток не участвует в IPC.
    Idle,
    /// Стоит в очереди endpoint (send_q или recv_q).
    Queued,
    /// call принят сервером; ждём reply.
    AwaitReply,
    /// Партнёр завершил обмен: в `msg`/`err` результат.
    Done,
}

/// IPC-состояние потока.
#[derive(Clone, Copy)]
pub struct ThreadIpc {
    pub(super) st: St,
    /// Endpoint, в очереди которого стоит поток (при `Queued`).
    pub(super) ep: ObjRef,
    pub(super) is_call: bool,
    /// Исходящее сообщение (пока в очереди) / принятое (после `Done`).
    pub(super) msg: Message,
    pub(super) err: Option<CapError>,
    /// tid + 1 клиента, которому сервер ещё должен ответить (0 — нет).
    pub(super) reply_to1: usize,
}

impl ThreadIpc {
    pub const NEW: ThreadIpc =
        ThreadIpc { st: St::Idle, ep: ObjRef::NULL, is_call: false, msg: Message::ZERO, err: None, reply_to1: 0 };
}

/// Что сделать после отпускания лока.
struct Out {
    wake: Option<usize>,
    /// (кого, чей приоритет взять)
    boost: Option<(usize, usize)>,
    /// Обмен завершён без ожидания.
    immediate: bool,
}

fn apply(o: &Out) {
    // сначала приоритет, потом пробуждение: разбуженный поток сразу видит его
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

/// Выйти из очереди (таймаут/уничтожение). false — партнёр успел раньше.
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

/// Забрать результат обмена и вернуть поток в Idle (долг ответа сохраняется).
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

/// Дождаться `Done`. Capability перепроверяется на каждой итерации.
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

/// Отправить сообщение; вернуться, когда его принял получатель.
pub fn send(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<(), CapError> {
    send_like(cs, h, words, wait, false).map(|_| ())
}

/// Запрос-ответ: отправить и дождаться `reply` сервера.
pub fn call(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<Message, CapError> {
    send_like(cs, h, words, wait, true)
}

/// Принять сообщение. Если это `call`, за потоком остаётся долг `reply`.
/// Пока долг не погашен, новый `recv` невозможен (`Busy`) — используйте `reply_recv`.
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

/// Ответить на последний принятый `call`.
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
    // базовый приоритет возвращаем до пробуждения клиента
    sched::unboost(me);
    sched::wake(client);
    Ok(())
}

/// Есть ли у потока неотвеченный `call`.
pub fn has_pending_reply(tid: usize) -> bool {
    tid < config::MAX_THREADS && object::with(|t| t.ipc[tid].reply_to1 != 0)
}

/// Ответить и принять следующий запрос (основной цикл сервера).
pub fn reply_recv(cs: &CSpace, h: Handle, words: &[u64], wait: Wait) -> Result<Message, CapError> {
    reply(words)?;
    recv(cs, h, wait)
}

/// Вызывается при завершении потока: клиент, ждущий ответа, получает `PeerDead`,
/// ожидание в очередях отменяется, состояние сбрасывается.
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
