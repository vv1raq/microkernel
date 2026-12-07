//! Capability access rights (bit mask).
use core::ops::BitOr;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rights(pub u32);

impl Rights {
    pub const NONE: Rights = Rights(0);
    /// Read (shm, object data).
    pub const READ: Rights = Rights(1 << 0);
    /// Write.
    pub const WRITE: Rights = Rights(1 << 1);
    /// Execute (shm -> PROT_EXEC).
    pub const EXEC: Rights = Rights(1 << 2);
    /// Send (Port/Endpoint).
    pub const SEND: Rights = Rights(1 << 3);
    /// Receive (Port/Endpoint).
    pub const RECV: Rights = Rights(1 << 4);
    /// Map into an address space.
    pub const MAP: Rights = Rights(1 << 5);
    /// Right to create copies (dup/mint).
    pub const DUP: Rights = Rights(1 << 6);
    /// Right to transfer a capability to another process (transfer).
    pub const GRANT: Rights = Rights(1 << 7);
    /// Right to destroy the object (destroy).
    pub const MANAGE: Rights = Rights(1 << 8);
    /// Right to revoke all other capabilities for the object (revoke).
    pub const REVOKE: Rights = Rights(1 << 9);
    pub const ALL: Rights = Rights((1 << 10) - 1);

    pub const fn or(self, o: Rights) -> Rights {
        Rights(self.0 | o.0)
    }
    pub const fn and(self, o: Rights) -> Rights {
        Rights(self.0 & o.0)
    }
    /// Whether `self` contains all bits of `o`.
    pub const fn contains(self, o: Rights) -> bool {
        self.0 & o.0 == o.0
    }
    /// Whether `self` is a subset of `o`.
    pub const fn subset_of(self, o: Rights) -> bool {
        self.0 & !o.0 == 0
    }
    pub const fn is_valid(self) -> bool {
        self.0 & !Self::ALL.0 == 0
    }
}

impl BitOr for Rights {
    type Output = Rights;
    fn bitor(self, o: Rights) -> Rights {
        self.or(o)
    }
}
