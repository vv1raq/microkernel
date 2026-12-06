//! Права доступа capability (битовая маска).
use core::ops::BitOr;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Rights(pub u32);

impl Rights {
    pub const NONE: Rights = Rights(0);
    /// Чтение (shm, данные объекта).
    pub const READ: Rights = Rights(1 << 0);
    /// Запись.
    pub const WRITE: Rights = Rights(1 << 1);
    /// Исполнение (shm → PROT_EXEC).
    pub const EXEC: Rights = Rights(1 << 2);
    /// Отправка (Port/Endpoint).
    pub const SEND: Rights = Rights(1 << 3);
    /// Приём (Port/Endpoint).
    pub const RECV: Rights = Rights(1 << 4);
    /// Отображение в адресное пространство.
    pub const MAP: Rights = Rights(1 << 5);
    /// Право создавать копии (dup/mint).
    pub const DUP: Rights = Rights(1 << 6);
    /// Право передавать capability другому процессу (transfer).
    pub const GRANT: Rights = Rights(1 << 7);
    /// Право уничтожить объект (destroy).
    pub const MANAGE: Rights = Rights(1 << 8);
    /// Право отозвать все остальные capability на объект (revoke).
    pub const REVOKE: Rights = Rights(1 << 9);
    pub const ALL: Rights = Rights((1 << 10) - 1);

    pub const fn or(self, o: Rights) -> Rights {
        Rights(self.0 | o.0)
    }
    pub const fn and(self, o: Rights) -> Rights {
        Rights(self.0 & o.0)
    }
    /// Содержит ли `self` все биты `o`.
    pub const fn contains(self, o: Rights) -> bool {
        self.0 & o.0 == o.0
    }
    /// Является ли `self` подмножеством `o`.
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
