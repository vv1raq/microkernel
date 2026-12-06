//! Глобальная таблица объектов ядра.
//!
//! Слот объекта: тип, поколение (`gen`), счётчик ссылок (`refs`, по одной на
//! каждую capability), эпоха отзыва (`epoch`) и индекс в пуле состояния.
//! `ObjRef` = (индекс слота, поколение): после освобождения слота поколение
//! растёт, поэтому устаревшие ссылки обнаруживаются (`Stale`).
//!
//! Блокировка: один спинлок под маскированием IRQ. Внутри лока нельзя вызывать
//! планировщик и PMM — отложенные действия возвращаются в `Cleanup` и
//! выполняются уже после отпускания лока. Порядок локов: OBJECTS -> SCHED.
use super::ipc::ThreadIpc;
use super::CapError;
use crate::config::{self, IPC_MSG_WORDS};
use crate::mm::pmm;
use crate::sched;
use crate::sync::irq::{irq_restore, irq_save};
use crate::sync::SpinLock;

pub const WQ_LEN: usize = config::WAIT_QUEUE_LEN;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum ObjType {
    Free = 0,
    Process = 1,
    Thread = 2,
    Endpoint = 3,
    Port = 4,
    Shm = 5,
    Notification = 6,
    Device = 7,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ObjRef {
    pub idx: u16,
    pub gen: u32,
}

impl ObjRef {
    pub const NULL: ObjRef = ObjRef { idx: 0, gen: 0 };
}

#[derive(Clone, Copy)]
struct ObjSlot {
    ty: ObjType,
    gen: u32,
    refs: u32,
    epoch: u32,
    /// Индекс в пуле (Endpoint/Port/Shm) либо идентификатор (Process/Thread).
    data: u32,
}

const OBJ_INIT: ObjSlot = ObjSlot { ty: ObjType::Free, gen: 0, refs: 0, epoch: 0, data: 0 };

// ---------- очередь ожидающих потоков ----------

#[derive(Clone, Copy)]
pub struct WaitQueue {
    t: [u16; WQ_LEN],
    n: usize,
}

impl WaitQueue {
    pub const NEW: WaitQueue = WaitQueue { t: [0; WQ_LEN], n: 0 };

    /// Добавить поток (повторное добавление игнорируется). false — очередь полна.
    pub fn push(&mut self, tid: usize) -> bool {
        let v = tid as u16;
        if self.t[..self.n].contains(&v) {
            return true;
        }
        if self.n == WQ_LEN {
            return false;
        }
        self.t[self.n] = v;
        self.n += 1;
        true
    }

    pub fn pop(&mut self) -> Option<usize> {
        if self.n == 0 {
            return None;
        }
        let v = self.t[0];
        for i in 1..self.n {
            self.t[i - 1] = self.t[i];
        }
        self.n -= 1;
        Some(v as usize)
    }

    pub fn remove(&mut self, tid: usize) {
        let v = tid as u16;
        if let Some(p) = self.t[..self.n].iter().position(|&x| x == v) {
            for i in p + 1..self.n {
                self.t[i - 1] = self.t[i];
            }
            self.n -= 1;
        }
    }

    pub fn len(&self) -> usize {
        self.n
    }

    /// Стоит ли поток в очереди (используется futex-слоем).
    pub fn contains(&self, tid: usize) -> bool {
        self.t[..self.n].contains(&(tid as u16))
    }

    fn drain_into(&mut self, out: &mut [u16], k: &mut usize) {
        for i in 0..self.n {
            if *k < out.len() {
                out[*k] = self.t[i];
                *k += 1;
            }
        }
        self.n = 0;
    }
}

// ---------- состояние объектов ----------

/// Endpoint: очереди потоков, ожидающих отправки/приёма (для синхронного IPC).
#[derive(Clone, Copy)]
pub struct EndpointState {
    used: bool,
    pub send_q: WaitQueue,
    pub recv_q: WaitQueue,
}

impl EndpointState {
    const NEW: EndpointState = EndpointState { used: false, send_q: WaitQueue::NEW, recv_q: WaitQueue::NEW };
}

/// Сообщение порта. `badge` берётся из capability отправителя (получатель
/// видит, через какую capability пришло сообщение, и не может его подделать).
#[derive(Clone, Copy, Debug)]
pub struct Message {
    pub badge: u64,
    pub len: usize,
    pub words: [u64; IPC_MSG_WORDS],
}

impl Message {
    pub const ZERO: Message = Message { badge: 0, len: 0, words: [0; IPC_MSG_WORDS] };
}

/// Port: асинхронная очередь сообщений фиксированной глубины.
#[derive(Clone, Copy)]
pub struct PortState {
    used: bool,
    head: usize,
    count: usize,
    q: [Message; config::PORT_QUEUE_DEPTH],
    /// Потоки, ждущие данных (приём).
    pub waiter: WaitQueue,
    /// Потоки, ждущие места в очереди (отправка).
    pub send_waiter: WaitQueue,
}

impl PortState {
    const NEW: PortState = PortState {
        used: false,
        head: 0,
        count: 0,
        q: [Message::ZERO; config::PORT_QUEUE_DEPTH],
        waiter: WaitQueue::NEW,
        send_waiter: WaitQueue::NEW,
    };

    pub fn push(&mut self, m: Message) -> bool {
        if self.count == config::PORT_QUEUE_DEPTH {
            return false;
        }
        let i = (self.head + self.count) % config::PORT_QUEUE_DEPTH;
        self.q[i] = m;
        self.count += 1;
        true
    }

    pub fn pop(&mut self) -> Option<Message> {
        if self.count == 0 {
            return None;
        }
        let m = self.q[self.head];
        self.head = (self.head + 1) % config::PORT_QUEUE_DEPTH;
        self.count -= 1;
        Some(m)
    }

    pub fn len(&self) -> usize {
        self.count
    }
}

/// Notification: битовое множество 64 сигналов + очередь ожидающих.
/// `signal(bits)` делает `bits |= bits`; `wait(mask)` возвращает и сбрасывает
/// биты, пересекающиеся с `mask`.
#[derive(Clone, Copy)]
pub struct NotificationState {
    used: bool,
    pub bits: u64,
    pub waiter: WaitQueue,
}

impl NotificationState {
    const NEW: NotificationState = NotificationState { used: false, bits: 0, waiter: WaitQueue::NEW };
}

/// Device: MMIO-регион и (опционально) аппаратное прерывание.
/// Capability на устройство даёт EL0-драйверу право замапить MMIO и получать IRQ.
#[derive(Clone, Copy)]
pub struct DeviceState {
    used: bool,
    pub base: usize,
    pub size: usize,
    /// INTID (0 — нет прерывания).
    pub irq: u32,
}

impl DeviceState {
    const NEW: DeviceState = DeviceState { used: false, base: 0, size: 0, irq: 0 };
}

/// Shm: непрерывный физический регион. `pins` — число активных отображений.
#[derive(Clone, Copy)]
pub struct ShmState {
    used: bool,
    pub base: usize,
    pub pages: usize,
    pub pins: u32,
}

impl ShmState {
    const NEW: ShmState = ShmState { used: false, base: 0, pages: 0, pins: 0 };
}

// ---------- отложенные действия ----------

/// Действия, которые нельзя делать под локом таблицы.
pub struct Cleanup {
    wake: [u16; 2 * WQ_LEN],
    nwake: usize,
    free_base: usize,
    free_pages: usize,
}

impl Cleanup {
    const NONE: Cleanup = Cleanup { wake: [0; 2 * WQ_LEN], nwake: 0, free_base: 0, free_pages: 0 };

    /// Разбудить ожидавших (они перепроверят capability и получат `Stale`)
    /// и вернуть страницы PMM.
    pub fn run(self) {
        for i in 0..self.nwake {
            sched::wake(self.wake[i] as usize);
        }
        if self.free_pages > 0 {
            pmm::free_contiguous(self.free_base, self.free_pages);
        }
    }
}

// ---------- таблица ----------

pub struct ObjTable {
    objs: [ObjSlot; config::MAX_KERNEL_OBJECTS],
    pub(super) eps: [EndpointState; config::MAX_ENDPOINTS],
    pub(super) ports: [PortState; config::MAX_PORTS],
    pub(super) shms: [ShmState; config::MAX_SHM_REGIONS],
    pub(super) notifs: [NotificationState; config::MAX_NOTIFICATIONS],
    pub(super) devices: [DeviceState; config::MAX_DEVICES],
    /// IPC-состояние потоков (индекс — tid).
    pub(super) ipc: [ThreadIpc; config::MAX_THREADS],
    live: usize,
}

static TABLE: SpinLock<ObjTable> = SpinLock::new(ObjTable::new());

/// Выполнить `f` под локом таблицы (IRQ замаскированы на время вызова).
pub fn with<R>(f: impl FnOnce(&mut ObjTable) -> R) -> R {
    let d = irq_save();
    let r = {
        let mut g = TABLE.lock();
        f(&mut g)
    };
    irq_restore(d);
    r
}

impl ObjTable {
    const fn new() -> Self {
        Self {
            objs: [OBJ_INIT; config::MAX_KERNEL_OBJECTS],
            eps: [EndpointState::NEW; config::MAX_ENDPOINTS],
            ports: [PortState::NEW; config::MAX_PORTS],
            shms: [ShmState::NEW; config::MAX_SHM_REGIONS],
            notifs: [NotificationState::NEW; config::MAX_NOTIFICATIONS],
            devices: [DeviceState::NEW; config::MAX_DEVICES],
            ipc: [ThreadIpc::NEW; config::MAX_THREADS],
            live: 0,
        }
    }

    fn slot(&self, r: ObjRef) -> Result<&ObjSlot, CapError> {
        match self.objs.get(r.idx as usize) {
            Some(s) if s.ty != ObjType::Free && s.gen == r.gen => Ok(s),
            _ => Err(CapError::Stale),
        }
    }

    fn slot_mut(&mut self, r: ObjRef) -> Result<&mut ObjSlot, CapError> {
        match self.objs.get_mut(r.idx as usize) {
            Some(s) if s.ty != ObjType::Free && s.gen == r.gen => Ok(s),
            _ => Err(CapError::Stale),
        }
    }

    /// Индекс данных объекта, если ссылка жива и тип совпадает.
    pub fn typed(&self, r: ObjRef, ty: ObjType) -> Result<usize, CapError> {
        let s = self.slot(r)?;
        if s.ty != ty {
            return Err(CapError::WrongType);
        }
        Ok(s.data as usize)
    }

    pub fn ep_mut(&mut self, r: ObjRef) -> Result<&mut EndpointState, CapError> {
        let d = self.typed(r, ObjType::Endpoint)?;
        Ok(&mut self.eps[d])
    }

    pub fn port_mut(&mut self, r: ObjRef) -> Result<&mut PortState, CapError> {
        let d = self.typed(r, ObjType::Port)?;
        Ok(&mut self.ports[d])
    }

    pub fn shm_mut(&mut self, r: ObjRef) -> Result<&mut ShmState, CapError> {
        let d = self.typed(r, ObjType::Shm)?;
        Ok(&mut self.shms[d])
    }

    pub fn notif_mut(&mut self, r: ObjRef) -> Result<&mut NotificationState, CapError> {
        let d = self.typed(r, ObjType::Notification)?;
        Ok(&mut self.notifs[d])
    }

    pub fn device_mut(&mut self, r: ObjRef) -> Result<&mut DeviceState, CapError> {
        let d = self.typed(r, ObjType::Device)?;
        Ok(&mut self.devices[d])
    }

    /// Создать объект (refs = 0). Для Shm: `a` = физический адрес, `b` = число
    /// страниц; для Process/Thread: `a` = идентификатор.
    fn alloc(&mut self, ty: ObjType, a: usize, b: usize) -> Result<ObjRef, CapError> {
        if ty == ObjType::Free {
            return Err(CapError::BadArgs);
        }
        let oi = self.objs.iter().position(|s| s.ty == ObjType::Free).ok_or(CapError::NoObjects)?;
        let data = match ty {
            ObjType::Endpoint => {
                let i = self.eps.iter().position(|e| !e.used).ok_or(CapError::NoObjects)?;
                self.eps[i] = EndpointState::NEW;
                self.eps[i].used = true;
                i
            }
            ObjType::Port => {
                let i = self.ports.iter().position(|p| !p.used).ok_or(CapError::NoObjects)?;
                self.ports[i] = PortState::NEW;
                self.ports[i].used = true;
                i
            }
            ObjType::Shm => {
                let i = self.shms.iter().position(|s| !s.used).ok_or(CapError::NoObjects)?;
                self.shms[i] = ShmState { used: true, base: a, pages: b, pins: 0 };
                i
            }
            ObjType::Notification => {
                let i = self.notifs.iter().position(|n| !n.used).ok_or(CapError::NoObjects)?;
                self.notifs[i] = NotificationState::NEW;
                self.notifs[i].used = true;
                i
            }
            ObjType::Device => {
                let i = self.devices.iter().position(|d| !d.used).ok_or(CapError::NoObjects)?;
                self.devices[i] = DeviceState { used: true, base: a, size: b, irq: 0 };
                i
            }
            _ => a,
        };
        let s = &mut self.objs[oi];
        s.gen = s.gen.wrapping_add(1); // gen 0 никогда не выдаётся живому объекту
        s.ty = ty;
        s.refs = 0;
        s.epoch = 0;
        s.data = data as u32;
        self.live += 1;
        Ok(ObjRef { idx: oi as u16, gen: s.gen })
    }

    /// Освободить объект независимо от счётчика ссылок.
    fn free_obj(&mut self, idx: usize) -> Cleanup {
        let (ty, data) = (self.objs[idx].ty, self.objs[idx].data as usize);
        let mut c = Cleanup::NONE;
        match ty {
            ObjType::Endpoint => {
                let e = &mut self.eps[data];
                e.send_q.drain_into(&mut c.wake, &mut c.nwake);
                e.recv_q.drain_into(&mut c.wake, &mut c.nwake);
                *e = EndpointState::NEW;
            }
            ObjType::Port => {
                let p = &mut self.ports[data];
                p.waiter.drain_into(&mut c.wake, &mut c.nwake);
                p.send_waiter.drain_into(&mut c.wake, &mut c.nwake);
                *p = PortState::NEW;
            }
            ObjType::Shm => {
                let s = &mut self.shms[data];
                c.free_base = s.base;
                c.free_pages = s.pages;
                *s = ShmState::NEW;
            }
            ObjType::Notification => {
                let n = &mut self.notifs[data];
                n.waiter.drain_into(&mut c.wake, &mut c.nwake);
                *n = NotificationState::NEW;
            }
            ObjType::Device => {
                self.devices[data] = DeviceState::NEW;
            }
            _ => {}
        }
        let s = &mut self.objs[idx];
        s.ty = ObjType::Free;
        s.gen = s.gen.wrapping_add(1);
        s.refs = 0;
        s.epoch = 0;
        s.data = 0;
        self.live -= 1;
        c
    }

    /// Взять ссылку. `expect` — ожидаемая эпоха (для копирования capability).
    pub fn retain(&mut self, r: ObjRef, expect: Option<u32>) -> Result<u32, CapError> {
        let s = self.slot_mut(r)?;
        if let Some(e) = expect {
            if s.epoch != e {
                return Err(CapError::Revoked);
            }
        }
        s.refs += 1;
        Ok(s.epoch)
    }

    pub fn release(&mut self, r: ObjRef) -> Option<Cleanup> {
        let zero = match self.slot_mut(r) {
            Ok(s) => {
                s.refs = s.refs.saturating_sub(1);
                s.refs == 0
            }
            Err(_) => false, // объект уже уничтожен — ссылка была «виртуальной»
        };
        if zero {
            Some(self.free_obj(r.idx as usize))
        } else {
            None
        }
    }
}

// ---------- публичный API ----------

/// Создать объект (refs = 0; ссылку берёт `CSpace::insert`).
pub fn create(ty: ObjType, a: usize, b: usize) -> Result<ObjRef, CapError> {
    with(|t| t.alloc(ty, a, b))
}

pub fn retain(r: ObjRef, expect: Option<u32>) -> Result<u32, CapError> {
    with(|t| t.retain(r, expect))
}

pub fn release(r: ObjRef) {
    if let Some(c) = with(|t| t.release(r)) {
        c.run();
    }
}

/// Уничтожить объект, на который никто не успел сослаться (откат создания).
pub fn discard(r: ObjRef) {
    let c = with(|t| {
        let alive = t.slot(r).is_ok();
        if alive {
            Some(t.free_obj(r.idx as usize))
        } else {
            None
        }
    });
    if let Some(c) = c {
        c.run();
    }
}

/// Явное уничтожение: все capability на объект становятся `Stale`.
/// Shm с активными отображениями уничтожить нельзя (`Busy`).
pub fn destroy(r: ObjRef) -> Result<(), CapError> {
    let c = with(|t| {
        let (ty, data) = {
            let s = t.slot(r)?;
            (s.ty, s.data as usize)
        };
        if ty == ObjType::Shm && t.shms[data].pins > 0 {
            return Err(CapError::Busy);
        }
        Ok(t.free_obj(r.idx as usize))
    })?;
    c.run();
    Ok(())
}

/// Проверить, что объект жив и эпоха capability актуальна; вернуть тип.
pub fn check_any(r: ObjRef, epoch: u32) -> Result<ObjType, CapError> {
    with(|t| {
        let s = t.slot(r)?;
        if s.epoch != epoch {
            return Err(CapError::Revoked);
        }
        Ok(s.ty)
    })
}

/// Поднять эпоху: все capability со старой эпохой перестают работать.
pub fn bump_epoch(r: ObjRef) -> Result<u32, CapError> {
    with(|t| {
        let s = t.slot_mut(r)?;
        s.epoch = s.epoch.wrapping_add(1);
        Ok(s.epoch)
    })
}

/// Сведения об объекте для `cap_info`: (тип, данные/id, ссылки, эпоха).
pub fn describe(r: ObjRef) -> Option<(ObjType, u64, u32, u32)> {
    with(|t| {
        let s = t.slot(r).ok()?;
        Some((s.ty, s.data as u64, s.refs, s.epoch))
    })
}

/// Число живых объектов (для самотестов и диагностики).
pub fn live_count() -> usize {
    with(|t| t.live)
}

/// Текущий счётчик ссылок (None, если объект мёртв).
pub fn refs(r: ObjRef) -> Option<u32> {
    with(|t| t.slot(r).ok().map(|s| s.refs))
}
