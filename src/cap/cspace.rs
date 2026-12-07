//! Process capability table (CSpace).
//!
//! Slot: object + rights + badge + object epoch at the time it was obtained.
//! `Handle` = (slot generation << 8) | index. Closing a slot increments its
//! generation, so a stale handle cannot open someone else's capability.
use super::object::{self, ObjRef, ObjType};
use super::{CapError, Rights};
use crate::config;

const _: () = assert!(config::MAX_CAPS_PER_PROC <= 256, "handle хранит индекс слота в 8 битах");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Handle(pub u32);

impl Handle {
    pub const INVALID: Handle = Handle(u32::MAX);

    fn new(idx: usize, gen: u16) -> Handle {
        Handle(((gen as u32) << 8) | idx as u32)
    }
    fn idx(self) -> usize {
        (self.0 & 0xff) as usize
    }
    fn gen(self) -> u32 {
        self.0 >> 8
    }
}

/// Result of a capability check.
#[derive(Clone, Copy, Debug)]
pub struct Cap {
    pub obj: ObjRef,
    pub ty: ObjType,
    pub rights: Rights,
    pub badge: u64,
    pub epoch: u32,
}

#[derive(Clone, Copy)]
struct CapSlot {
    used: bool,
    gen: u16,
    obj: ObjRef,
    rights: Rights,
    badge: u64,
    epoch: u32,
}

const EMPTY: CapSlot = CapSlot { used: false, gen: 0, obj: ObjRef::NULL, rights: Rights::NONE, badge: 0, epoch: 0 };

pub struct CSpace {
    slots: [CapSlot; config::MAX_CAPS_PER_PROC],
    count: usize,
}

impl CSpace {
    pub const fn new() -> Self {
        Self { slots: [EMPTY; config::MAX_CAPS_PER_PROC], count: 0 }
    }

    pub fn count(&self) -> usize {
        self.count
    }

    fn get(&self, h: Handle) -> Result<&CapSlot, CapError> {
        let s = self.slots.get(h.idx()).ok_or(CapError::InvalidHandle)?;
        if s.used && s.gen as u32 == h.gen() {
            Ok(s)
        } else {
            Err(CapError::InvalidHandle)
        }
    }

    /// Validate the handle and the liveness of the object/epoch, without checking rights.
    pub fn info(&self, h: Handle) -> Result<Cap, CapError> {
        let s = *self.get(h)?;
        let ty = object::check_any(s.obj, s.epoch)?;
        Ok(Cap { obj: s.obj, ty, rights: s.rights, badge: s.badge, epoch: s.epoch })
    }

    /// Find a capability of the required type with the required rights.
    pub fn lookup(&self, h: Handle, ty: ObjType, need: Rights) -> Result<Cap, CapError> {
        let c = self.info(h)?;
        if c.ty != ty {
            return Err(CapError::WrongType);
        }
        if !c.rights.contains(need) {
            return Err(CapError::NoRights);
        }
        Ok(c)
    }

    fn insert_inner(&mut self, obj: ObjRef, rights: Rights, badge: u64, expect: Option<u32>) -> Result<Handle, CapError> {
        if !rights.is_valid() {
            return Err(CapError::BadArgs);
        }
        let idx = self.slots.iter().position(|s| !s.used).ok_or(CapError::TableFull)?;
        let epoch = object::retain(obj, expect)?;
        self.count += 1;
        let s = &mut self.slots[idx];
        s.used = true;
        s.obj = obj;
        s.rights = rights;
        s.badge = badge;
        s.epoch = epoch;
        Ok(Handle::new(idx, s.gen))
    }

    /// Put a capability for the object into the table (takes a reference to the object).
    pub fn insert(&mut self, obj: ObjRef, rights: Rights, badge: u64) -> Result<Handle, CapError> {
        self.insert_inner(obj, rights, badge, None)
    }

    /// Same thing for a freshly created object: on failure the object is destroyed.
    pub fn insert_new(&mut self, obj: ObjRef, rights: Rights, badge: u64) -> Result<Handle, CapError> {
        match self.insert_inner(obj, rights, badge, None) {
            Ok(h) => Ok(h),
            Err(e) => {
                object::discard(obj);
                Err(e)
            }
        }
    }

    /// Close the handle. If this was the last reference, the object is freed.
    pub fn close(&mut self, h: Handle) -> Result<(), CapError> {
        let obj = self.get(h)?.obj;
        self.free_slot(h.idx());
        object::release(obj);
        Ok(())
    }

    fn free_slot(&mut self, idx: usize) {
        let s = &mut self.slots[idx];
        s.used = false;
        s.gen = s.gen.wrapping_add(1);
        s.obj = ObjRef::NULL;
        s.rights = Rights::NONE;
        s.badge = 0;
        s.epoch = 0;
        self.count -= 1;
    }

    /// Copy of a capability with the same or fewer rights. Requires the DUP right.
    pub fn dup(&mut self, h: Handle, rights: Rights) -> Result<Handle, CapError> {
        let c = self.info(h)?;
        if !c.rights.contains(Rights::DUP) || !rights.subset_of(c.rights) {
            return Err(CapError::NoRights);
        }
        self.insert_inner(c.obj, rights, c.badge, Some(c.epoch))
    }

    /// Copy with a new badge. The source capability must have no badge (badge 0),
    /// the new badge must be non-zero; rights can only be reduced. Requires the DUP right.
    pub fn mint(&mut self, h: Handle, rights: Rights, badge: u64) -> Result<Handle, CapError> {
        let c = self.info(h)?;
        if !c.rights.contains(Rights::DUP) || !rights.subset_of(c.rights) {
            return Err(CapError::NoRights);
        }
        if c.badge != 0 || badge == 0 {
            return Err(CapError::BadArgs);
        }
        self.insert_inner(c.obj, rights, badge, Some(c.epoch))
    }

    /// Transfer a capability into another space. Requires the GRANT right;
    /// for copying (`mv == false`) also DUP. With `mv` the source slot is closed.
    /// The receiver's rights are a subset of the source rights. The badge is preserved.
    pub fn transfer(&mut self, h: Handle, dst: &mut CSpace, rights: Rights, mv: bool) -> Result<Handle, CapError> {
        let c = self.info(h)?;
        if !c.rights.contains(Rights::GRANT) || !rights.subset_of(c.rights) {
            return Err(CapError::NoRights);
        }
        if !mv && !c.rights.contains(Rights::DUP) {
            return Err(CapError::NoRights);
        }
        let nh = dst.insert_inner(c.obj, rights, c.badge, Some(c.epoch))?;
        if mv {
            // the receiver's reference has already been taken, so the object will not be freed
            let _ = self.close(h);
        }
        Ok(nh)
    }

    /// Revoke all OTHER capabilities for the object (including copies in other
    /// processes); this capability stays valid. Requires the REVOKE right.
    pub fn revoke(&mut self, h: Handle) -> Result<(), CapError> {
        let c = self.info(h)?;
        if !c.rights.contains(Rights::REVOKE) {
            return Err(CapError::NoRights);
        }
        let e = object::bump_epoch(c.obj)?;
        self.slots[h.idx()].epoch = e;
        Ok(())
    }

    /// Destroy the object for all holders and close this handle.
    /// Requires the MANAGE right.
    pub fn destroy(&mut self, h: Handle) -> Result<(), CapError> {
        let c = self.info(h)?;
        if !c.rights.contains(Rights::MANAGE) {
            return Err(CapError::NoRights);
        }
        object::destroy(c.obj)?;
        let _ = self.close(h);
        Ok(())
    }

    /// Close all capabilities (on process exit).
    pub fn clear(&mut self) {
        for i in 0..self.slots.len() {
            if self.slots[i].used {
                let obj = self.slots[i].obj;
                self.free_slot(i);
                object::release(obj);
            }
        }
    }
}

impl Drop for CSpace {
    fn drop(&mut self) {
        self.clear();
    }
}
