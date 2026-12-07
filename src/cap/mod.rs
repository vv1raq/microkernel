//! Kernel capabilities and objects (stage 4).
//!
//! * `object`  — global kernel object table: types, reference counts,
//!   generations and revocation epochs, and the state pools for
//!   Endpoint / Port / Shm.
//! * `cspace`  — the process capability table: slot = (object, rights, badge).
//!   A handle contains the slot index and generation, so a closed handle
//!   never matches a reused slot.
//! * `ipc`     — synchronous IPC (send/recv/call/reply) on top of Endpoint
//!   with priority inheritance.
//! * `ops`     — object operations through capabilities: creation,
//!   port message queue, shared memory mapping, wait queues.
//!
//! Security model:
//! * an object can only be accessed through a capability with the required rights;
//! * rights can only be reduced (dup/mint/transfer);
//! * `revoke` invalidates all OTHER capabilities for the object
//!   (the object's epoch is bumped, the caller's slot is updated);
//! * `destroy` destroys the object for all holders (the object's slot
//!   generation grows, old capabilities yield `Stale`);
//! * the last `close` frees the object automatically.
#![allow(dead_code)]

pub mod cspace;
pub mod ipc;
pub mod ipc_selftest;
pub mod object;
pub mod ops;
pub mod rights;
pub mod selftest;

pub use rights::Rights;

use crate::mm::aspace::AspaceError;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CapError {
    /// Handle out of range, closed, or from another slot generation.
    InvalidHandle,
    /// The object was destroyed (destroy) — the capability is "stale".
    Stale,
    /// The capability was revoked (revoke) by the object's owner.
    Revoked,
    /// The object is of the wrong type.
    WrongType,
    /// Not enough rights (or an attempt to expand rights).
    NoRights,
    /// The process capability table is full.
    TableFull,
    /// The global object table or the pool of the required type is exhausted.
    NoObjects,
    NoMemory,
    /// The object is busy (for example, shm is mapped into an address space).
    Busy,
    QueueFull,
    QueueEmpty,
    Timeout,
    /// There is no partner for an immediate exchange, and waiting is not allowed (`Wait::Poll`).
    WouldBlock,
    /// The server thread exited without replying to a call.
    PeerDead,
    BadArgs,
    Aspace(AspaceError),
}

impl From<AspaceError> for CapError {
    fn from(e: AspaceError) -> Self {
        CapError::Aspace(e)
    }
}
