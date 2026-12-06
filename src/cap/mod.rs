//! Capabilities и объекты ядра (этап 4).
//!
//! * `object`  — глобальная таблица объектов ядра: типы, счётчики ссылок,
//!   поколения (generation) и эпохи отзыва (epoch), пулы состояния
//!   Endpoint / Port / Shm.
//! * `cspace`  — таблица capability процесса: слот = (объект, права, badge).
//!   Handle содержит индекс и поколение слота, поэтому закрытый handle
//!   никогда не совпадёт с повторно использованным слотом.
//! * `ipc`     — синхронный IPC (send/recv/call/reply) поверх Endpoint
//!   с наследованием приоритета.
//! * `ops`     — операции над объектами через capability: создание,
//!   очередь сообщений порта, отображение shared memory, очереди ожидания.
//!
//! Модель безопасности:
//! * доступ к объекту возможен только через capability с нужными правами;
//! * права можно только уменьшать (dup/mint/transfer);
//! * `revoke` делает недействительными все ДРУГИЕ capability на объект
//!   (поднимается эпоха объекта, у вызывающего слот обновляется);
//! * `destroy` уничтожает объект для всех держателей (поколение слота
//!   объекта растёт, старые capability дают `Stale`);
//! * последний `close` освобождает объект автоматически.
#![allow(dead_code)]

pub mod cspace;
pub mod ipc;
pub mod ipc_selftest;
pub mod object;
pub mod ops;
pub mod rights;
pub mod selftest;

pub use cspace::{Cap, CSpace, Handle};
pub use object::{Message, ObjRef, ObjType};
pub use rights::Rights;

use crate::mm::aspace::AspaceError;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CapError {
    /// Handle вне диапазона, закрыт или от другого поколения слота.
    InvalidHandle,
    /// Объект уничтожен (destroy) — capability «протухла».
    Stale,
    /// Capability отозвана (revoke) владельцем объекта.
    Revoked,
    /// Объект не того типа.
    WrongType,
    /// Не хватает прав (или попытка расширить права).
    NoRights,
    /// Таблица capability процесса заполнена.
    TableFull,
    /// Исчерпана глобальная таблица объектов или пул нужного типа.
    NoObjects,
    NoMemory,
    /// Объект занят (например, shm отображён в адресное пространство).
    Busy,
    QueueFull,
    QueueEmpty,
    Timeout,
    /// Партнёра для немедленного обмена нет, а ждать нельзя (`Wait::Poll`).
    WouldBlock,
    /// Поток-сервер завершился, не ответив на call.
    PeerDead,
    BadArgs,
    Aspace(AspaceError),
}

impl From<AspaceError> for CapError {
    fn from(e: AspaceError) -> Self {
        CapError::Aspace(e)
    }
}
