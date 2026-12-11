//! Process address spaces: their own L0 plus a private copy of the kernel L1.
//! L1 slots [0, KERNEL_L1_SLOTS) are shared (kernel identity), the rest are the
//! user window [USER_VA_BASE, USER_VA_END). The kernel runs under the process's
//! TTBR0 and sees user addresses directly.
//! Anonymous memory is allocated on demand (demand paging).
use super::mmu::{self, *};
use super::pmm;
use crate::arch::aarch64::cache;
use crate::config::{self, PAGE_SIZE};
use crate::sync::SpinLock;
use core::arch::asm;
use core::ptr::{copy_nonoverlapping, read_volatile};

pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;
pub const PROT_NONE: u32 = 0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AspaceError {
    NoMemory,
    NoAsid,
    BadRange,
    BadProt,
    Overlap,
    TooManyMappings,
    NotMapped,
    Permission,
}

impl From<MapError> for AspaceError {
    fn from(e: MapError) -> Self {
        match e {
            MapError::NoMemory => AspaceError::NoMemory,
            MapError::Exists => AspaceError::Overlap,
            _ => AspaceError::BadRange,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    Anon,
    Phys,
}

#[derive(Clone, Copy)]
struct Vma {
    start: usize,
    end: usize,
    prot: u32,
    kind: Kind,
}

const EMPTY_VMA: Vma = Vma { start: 0, end: 0, prot: 0, kind: Kind::Anon };

/// Memory type of a physical mapping installed by [`AddressSpace::map_phys`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysMemAttr {
    /// Normal Write-Back: cacheable RAM (shared memory, pages the CPU owns).
    Normal,
    /// Normal Non-Cacheable: RAM that a non-coherent DMA master (MDSS) scans.
    /// Every store reaches the point of coherency, and unaligned/vector stores
    /// remain legal (unlike Device memory). Requirement: the kernel must not
    /// keep a cacheable (`ATTR_IDX_NORMAL`) alias of the same pages — see
    /// `demote_kernel_alias`.
    NormalNc,
    /// Device-nGnRnE: MMIO registers.
    Device,
}

/// `ASIDS` is a bitmap of allocated ASIDs, one bit per ASID.
const ASID_WORDS: usize = config::MAX_ASIDS / 64;
const _: () = assert!(config::MAX_ASIDS % 64 == 0);
// `enable_on_this_cpu` leaves TCR_EL1.AS = 0, so the hardware only compares
// 8 bits of TTBR0_EL1.ASID; ids above 255 would alias.
const _: () = assert!(config::MAX_ASIDS <= 256);

const fn init_asids() -> [u64; ASID_WORDS] {
    let mut m = [0u64; ASID_WORDS];
    m[0] = 1; // ASID 0 is taken by the kernel
    m
}

static ASIDS: SpinLock<[u64; ASID_WORDS]> = SpinLock::new(init_asids());

fn alloc_asid() -> Option<u16> {
    let mut m = ASIDS.lock();
    for a in 0..config::MAX_ASIDS {
        if m[a / 64] & (1 << (a % 64)) == 0 {
            m[a / 64] |= 1 << (a % 64);
            return Some(a as u16);
        }
    }
    None
}

fn free_asid(a: u16) {
    let a = a as usize;
    debug_assert!(a < config::MAX_ASIDS, "ASID from alloc_asid must be in range");
    ASIDS.lock()[a / 64] &= !(1 << (a % 64));
}

/// How many owned pages `unmap` collects before it flushes the TLB and frees
/// them (bounds the stack usage; one flush per batch).
const FREE_BATCH: usize = 64;

/// Invalidate every translation of `asid` on all CPUs and only then return
/// the pages to the PMM. The order matters: a page that is already back in the
/// free list can be handed to another process at once, so no CPU may still
/// reach it through a stale TLB entry. Returns the number of pages freed.
/// With an empty batch it is a plain ASID flush.
fn flush_then_free(asid: u16, batch: &[usize]) -> usize {
    mmu::tlb_flush_asid(asid);
    for &pa in batch {
        pmm::free_page(pa);
    }
    batch.len()
}

fn user_attr(prot: u32) -> u64 {
    let mut a = ATTR_IDX_NORMAL | SH_INNER | AF | NG | PXN;
    if prot & PROT_READ == 0 {
        // PROT_NONE: EL0 has no access. ARMv8 (without FEAT_EPAN) cannot
        // express write-only for EL0, so `check_prot` rejects that combination.
        a |= AP_RO_EL1;
    } else if prot & PROT_WRITE != 0 {
        a |= AP_RW_ALL;
    } else {
        a |= AP_RO_ALL;
    }
    if prot & PROT_EXEC == 0 {
        a |= UXN;
    }
    a
}

/// Descriptor attributes for a physical mapping. `Normal` keeps the regular
/// user attributes; NC and Device override the memory type. `AttrIndx[2:0]`
/// and `SH[1:0]` are cleared first, so the result never inherits the Normal-WB
/// index or the inner-shareable domain from `user_attr`.
fn phys_attr(prot: u32, mem: PhysMemAttr) -> u64 {
    let a = user_attr(prot);
    match mem {
        PhysMemAttr::Normal => a,
        PhysMemAttr::NormalNc => {
            (a & !(0b111 << 2) & !(3 << 8)) | ATTR_IDX_NORMAL_NC | SH_OUTER | UXN
        }
        PhysMemAttr::Device => (a & !(0b111 << 2) & !(3 << 8)) | ATTR_IDX_DEVICE | SH_OUTER | UXN,
    }
}

/// ARMv8 forbids the same physical page from being mapped with mismatched
/// cacheability. The kernel identity map (and therefore the shared L1 slots
/// copied into every address space) maps RAM `Normal WB`. Mapping it `Normal
/// NC` only for EL0 would leave dirty WB lines that MDSS never sees, which is
/// exactly the stripe/artifact failure. Before the NC descriptor becomes
/// reachable, demote the kernel alias of every RAM page in the range to
/// `Normal NC` as well, so no cacheable `ATTR_IDX_NORMAL` alias remains.
///
/// MMIO and no-map carveouts outside `pmm::in_ram` have no WB alias to fix
/// and are left untouched. Error handling: an inability to demote is reported
/// to the caller instead of silently installing an incoherent mapping.
fn demote_kernel_alias(pa: usize, len: usize) -> Result<(), AspaceError> {
    let end = pa.checked_add(len).ok_or(AspaceError::BadRange)?;
    if !pmm::in_ram(pa) {
        return Ok(());
    }
    if pmm::in_ram_range(pa, len) {
        mmu::remap_normal_nc(pa, len).map_err(AspaceError::from)?;
        debug_assert_kernel_nc(pa, end);
        return Ok(());
    }
    // The range crosses a RAM hole or region boundary (`remap_normal_nc`
    // rejects it): demote only the pages that really are RAM, one at a time.
    let mut a = pa;
    while a < end {
        if pmm::in_ram(a) {
            mmu::remap_normal_nc(a, PAGE_SIZE).map_err(AspaceError::from)?;
        }
        a += PAGE_SIZE;
    }
    debug_assert_kernel_nc(pa, end);
    Ok(())
}

/// Verify the post-condition of [`demote_kernel_alias`]: every page that is
/// mapped in the kernel identity map uses the NC attribute index. Debug-only
/// because the walk touches the shared kernel tables.
#[cfg(debug_assertions)]
fn debug_assert_kernel_nc(start: usize, end: usize) {
    let l0 = mmu::kernel_l0();
    let mut a = start;
    while a < end {
        // Only RAM pages are demoted; MMIO holes may legitimately be Device.
        if pmm::in_ram(a) {
            if let Some((_, d)) = mmu::translate(l0, a) {
                debug_assert_eq!(
                    d & (0b111 << 2),
                    ATTR_IDX_NORMAL_NC,
                    "kernel alias {:#x} is still cacheable (mismatched attributes)",
                    a
                );
                debug_assert_eq!(d & (3 << 8), SH_OUTER, "kernel alias {:#x} not outer-shareable", a);
            }
        }
        a += PAGE_SIZE;
    }
}

#[cfg(not(debug_assertions))]
fn debug_assert_kernel_nc(_start: usize, _end: usize) {}

/// `len` must be a non-zero multiple of `PAGE_SIZE`, and `va` page-aligned:
/// the whole address-space API is page-granular.
fn check_range(va: usize, len: usize) -> Result<usize, AspaceError> {
    if len == 0 || (va | len) & (PAGE_SIZE - 1) != 0 {
        return Err(AspaceError::BadRange);
    }
    let end = va.checked_add(len).ok_or(AspaceError::BadRange)?;
    if va < config::USER_VA_BASE || end > config::USER_VA_END {
        return Err(AspaceError::BadRange);
    }
    Ok(end)
}

fn check_prot(prot: u32) -> Result<(), AspaceError> {
    // PROT_NONE (0) is allowed: guard pages and protected regions.
    if prot & !7 != 0 || (prot & PROT_WRITE != 0 && prot & PROT_EXEC != 0) {
        return Err(AspaceError::BadProt); // W^X for user space too
    }
    // ARMv8 without FEAT_EPAN has no EL0 write-only permission: AP[2:1]=01 is
    // read/write. Mapping PROT_WRITE as read-only (the old behaviour) made the
    // range unusable, so reject the combination explicitly instead of silently
    // producing an inaccessible page.
    if prot & PROT_WRITE != 0 && prot & PROT_READ == 0 {
        return Err(AspaceError::BadProt);
    }
    // ARMv8 without FEAT_EPAN also has no execute-only permission for EL0
    // (AP[3:2]=00 is no access, and there is no XN-only encoding); an X-only
    // request cannot be satisfied and is rejected like W-only was.
    if prot & PROT_EXEC != 0 && prot & PROT_READ == 0 {
        return Err(AspaceError::BadProt);
    }
    Ok(())
}

/// One process address space.
///
/// Synchronization: every mutating operation takes `&mut self`, so the VMA
/// list, the page counter and the quota are serialized by Rust's aliasing
/// rules for a single owner. `AddressSpace` is `Send` but not `Sync`, i.e. a
/// single instance belongs to a single task/thread: page faults of one task
/// never race with itself across CPUs through this object. The per-AS
/// `lock` additionally serializes page-table walks and is what
/// `demand_map`/`unmap`/`mprotect`/`map_phys` hold while writing descriptors,
/// matching the global `PT_LOCK` discipline used for kernel tables.
pub struct AddressSpace {
    l0: usize,
    l1: usize,
    asid: u16,
    vmas: [Vma; config::MAX_MAPPINGS_PER_PROC],
    nvma: usize,
    /// How many anonymous pages are actually mapped (quota).
    pages: usize,
    page_limit: usize,
    /// Table lock for this address space. The global `PT_LOCK` is
    /// kept only for shared kernel tables (map_device/init), so
    /// page faults of different processes are no longer serialized.
    lock: SpinLock<()>,
}

impl AddressSpace {
    pub fn new() -> Result<Self, AspaceError> {
        let asid = alloc_asid().ok_or(AspaceError::NoAsid)?;
        // An ASID can be recycled. `destroy` flushes before freeing it, but a
        // stale entry from a fault on another CPU would be catastrophic, so
        // discard any translation tagged with this ASID before first use.
        mmu::tlb_flush_asid(asid);
        let l0 = match pmm::alloc_page() {
            Some(p) => p,
            None => {
                free_asid(asid);
                return Err(AspaceError::NoMemory);
            }
        };
        let l1 = match pmm::alloc_page() {
            Some(p) => p,
            None => {
                pmm::free_page(l0);
                free_asid(asid);
                return Err(AspaceError::NoMemory);
            }
        };
        // The copy of shared kernel entries must be stable: map_device may
        // modify kernel_l1 concurrently on another CPU.
        {
            let _g = PT_LOCK.lock();
            let k1 = mmu::kernel_l1() as *const u64;
            for i in 0..config::KERNEL_L1_SLOTS {
                unsafe { *(l1 as *mut u64).add(i) = read_volatile(k1.add(i)) };
            }
        }
        unsafe { *(l0 as *mut u64) = l1 as u64 | PTE_TABLE };
        // The private L0/L1 are allocated from Normal WB memory.  Publish
        // both descriptor writes before TTBR0/ASID is first activated.
        cache::clean_dcache_to_poc(l1, l1 + PAGE_SIZE);
        cache::clean_dcache_to_poc(l0, l0 + PAGE_SIZE);
        Ok(Self {
            l0,
            l1,
            asid,
            vmas: [Vma { start: 0, end: 0, prot: 0, kind: Kind::Anon }; config::MAX_MAPPINGS_PER_PROC],
            nvma: 0,
            pages: 0,
            page_limit: config::MAX_PAGES_PER_PROC,
            lock: SpinLock::new(()),
        })
    }

    /// Set the physical page limit (for quotas/tests).
    pub fn set_page_quota(&mut self, limit: usize) {
        self.page_limit = limit;
    }

    pub fn pages_used(&self) -> usize {
        self.pages
    }

    pub fn asid(&self) -> u16 {
        self.asid
    }
    pub fn l0(&self) -> usize {
        self.l0
    }

    /// TTBR0 value for this address space (base + ASID).
    pub fn ttbr0(&self) -> u64 {
        self.l0 as u64 | ((self.asid as u64) << 48)
    }

    /// Switch TTBR0 to this address space.
    pub fn activate(&self) {
        unsafe { asm!("msr ttbr0_el1, {}", "isb", in(reg) self.ttbr0(), options(nostack)) };
    }

    /// Current TTBR0_EL1 value (read-only; used for invariants such as the
    /// exec-cache-sync one).
    fn active_ttbr0(&self) -> u64 {
        let t: u64;
        unsafe { asm!("mrs {}, ttbr0_el1", out(reg) t, options(nomem, nostack)) };
        t
    }

    pub(crate) fn overlaps(&self, s: usize, e: usize) -> bool {
        self.vmas[..self.nvma].iter().any(|v| s < v.end && e > v.start)
    }

    fn find(&self, va: usize) -> Option<Vma> {
        self.vmas[..self.nvma].iter().copied().find(|v| va >= v.start && va < v.end)
    }

    /// Check that a range can be added to the VMA list: no overlaps
    /// and a free slot is available. Called before mapping pages so that an
    /// error does not leave behind partial changes.
    fn check_can_add(&self, s: usize, e: usize) -> Result<(), AspaceError> {
        if self.overlaps(s, e) {
            return Err(AspaceError::Overlap);
        }
        if self.nvma >= config::MAX_MAPPINGS_PER_PROC {
            return Err(AspaceError::TooManyMappings);
        }
        Ok(())
    }

    /// Record a VMA without repeated checks. Only valid after
    /// a successful `check_can_add` for the same range.
    pub(crate) fn commit_vma(&mut self, s: usize, e: usize, prot: u32, kind: Kind) {
        debug_assert!(self.nvma < config::MAX_MAPPINGS_PER_PROC);
        self.vmas[self.nvma] = Vma { start: s, end: e, prot, kind };
        self.nvma += 1;
    }

    fn add_vma(&mut self, s: usize, e: usize, prot: u32, kind: Kind) -> Result<(), AspaceError> {
        self.check_can_add(s, e)?;
        self.commit_vma(s, e, prot, kind);
        Ok(())
    }

    /// Anonymous memory: pages appear on first access.
    pub fn map_anon(&mut self, va: usize, len: usize, prot: u32) -> Result<(), AspaceError> {
        check_prot(prot)?;
        let end = check_range(va, len)?;
        self.add_vma(va, end, prot, Kind::Anon)
    }

    /// Physical memory (shm, MMIO, framebuffer): mapped immediately and not
    /// freed on unmap.
    ///
    /// For [`PhysMemAttr::NormalNc`] the kernel's cacheable identity alias of
    /// the same RAM pages is demoted to NC before the EL0 descriptor is
    /// written; see `demote_kernel_alias`. The demotion is *not* rolled back
    /// when a later page fails to map: leaving the kernel alias NC is
    /// coherent and only costs performance.
    pub fn map_phys(
        &mut self,
        va: usize,
        pa: usize,
        len: usize,
        prot: u32,
        mem: PhysMemAttr,
    ) -> Result<(), AspaceError> {
        check_prot(prot)?;
        let end = check_range(va, len)?;
        if pa & (PAGE_SIZE - 1) != 0 {
            return Err(AspaceError::BadRange);
        }
        // Add the VMA only after a successful mapping: a rollback on error
        // then does not touch the VMA list and cannot require a split or
        // an extra slot. Overlaps and capacity are checked in advance — before
        // occupying physical pages and tables.
        self.check_can_add(va, end)?;
        if mem == PhysMemAttr::NormalNc {
            demote_kernel_alias(pa, len)?;
        }
        let attr = phys_attr(prot, mem);
        let _g = self.lock.lock();
        let mut done = 0;
        let mut res = Ok(());
        while done < len {
            if let Err(e) = mmu::map_page(self.l0, va + done, pa + done, attr) {
                res = Err(e.into());
                break;
            }
            done += PAGE_SIZE;
        }
        if res.is_err() {
            let mut o = 0;
            while o < done {
                mmu::unmap_page(self.l0, va + o);
                o += PAGE_SIZE;
            }
            mmu::tlb_flush_asid(self.asid);
            return res;
        }
        drop(_g);
        self.commit_vma(va, end, prot, Kind::Phys);
        Ok(())
    }

    fn remove_vmas(&mut self, s: usize, e: usize) {
        let mut i = 0;
        while i < self.nvma {
            let v = self.vmas[i];
            if e <= v.start || s >= v.end {
                i += 1;
                continue;
            }
            match (v.start < s, v.end > e) {
                (false, false) => {
                    self.vmas[i] = self.vmas[self.nvma - 1];
                    self.nvma -= 1;
                }
                (true, false) => {
                    self.vmas[i].end = s;
                    i += 1;
                }
                (false, true) => {
                    self.vmas[i].start = e;
                    i += 1;
                }
                (true, true) => {
                    self.vmas[i].end = s;
                    debug_assert!(self.nvma < self.vmas.len());
                    self.vmas[self.nvma] = Vma { start: e, ..v };
                    self.nvma += 1;
                    i += 1;
                }
            }
        }
    }

    pub fn unmap(&mut self, va: usize, len: usize) -> Result<(), AspaceError> {
        let end = check_range(va, len)?;
        // A VMA is split only when it contains the whole unmap range
        // (`v.start < va && v.end > end`). Disjoint VMAs can never both
        // contain the same non-empty range, so this is at most one — count it
        // explicitly anyway so a broken invariant cannot overflow the array.
        let splits = self.vmas[..self.nvma]
            .iter()
            .filter(|v| v.start < va && v.end > end)
            .count();
        if self.nvma + splits > config::MAX_MAPPINGS_PER_PROC {
            return Err(AspaceError::TooManyMappings);
        }
        {
            let _g = self.lock.lock();
            // Owned pages are freed only after the TLB flush (see
            // `flush_then_free`), in batches so the stack stays small.
            let mut batch = [0usize; FREE_BATCH];
            let mut nb = 0;
            let mut a = va;
            while a < end {
                if let Some(d) = mmu::unmap_page(self.l0, a) {
                    if d & SW_OWNED != 0 {
                        batch[nb] = (d & ADDR_MASK) as usize;
                        nb += 1;
                        if nb == FREE_BATCH {
                            let n = flush_then_free(self.asid, &batch[..nb]);
                            self.pages = self.pages.saturating_sub(n);
                            nb = 0;
                        }
                    }
                }
                a += PAGE_SIZE;
            }
            // Final flush also covers unmapped non-owned (phys/device) pages.
            let n = flush_then_free(self.asid, &batch[..nb]);
            self.pages = self.pages.saturating_sub(n);
        }
        self.remove_vmas(va, end);
        Ok(())
    }

    fn demand_map(&mut self, va: usize, v: Vma) -> Result<usize, AspaceError> {
        let page = va & !(PAGE_SIZE - 1);
        let _g = self.lock.lock();
        if let Some((pa, d)) = mmu::translate(self.l0, page) {
            // SMP: another CPU may have installed this page between the fault
            // delivery and the lock acquisition. On a valid anonymous VMA that is
            // a *spurious* fault and must be retried, not punished. A descriptor
            // written by `map_phys` (which does not set SW_OWNED) on an anonymous
            // VMA is a genuine inconsistency and stays a permission error.
            if d & SW_OWNED != 0 {
                return Ok(pa);
            }
            return Err(AspaceError::Permission);
        }
        // The quota check is under the same lock as the increment, so two
        // faults can never both pass it and exceed the limit.
        if self.pages >= self.page_limit {
            return Err(AspaceError::NoMemory);
        }
        let pa = pmm::alloc_page().ok_or(AspaceError::NoMemory)?; // already zeroed
        if let Err(e) = mmu::map_page(self.l0, page, pa, user_attr(v.prot) | SW_OWNED) {
            pmm::free_page(pa);
            return Err(e.into());
        }
        self.pages += 1;
        Ok(pa)
    }

    /// Handle a user page fault: return Ok if the page was created and
    /// the instruction can be retried; Err — kill the process.
    pub fn handle_fault(&mut self, far: usize, write: bool, exec: bool) -> Result<(), AspaceError> {
        let v = self.find(far).ok_or(AspaceError::NotMapped)?;
        if v.kind != Kind::Anon {
            return Err(AspaceError::Permission);
        }
        if (write && v.prot & PROT_WRITE == 0) || (exec && v.prot & PROT_EXEC == 0) || (!write && !exec && v.prot & PROT_READ == 0) {
            return Err(AspaceError::Permission);
        }
        self.demand_map(far, v)?;
        // After installing the PTE, any cached "negative" translation
        // for this VA must be discarded on all CPUs.
        mmu::tlb_flush_va(far & !(PAGE_SIZE - 1), self.asid);
        Ok(())
    }

    /// Ensure the page is present (for loading data by the kernel).
    pub fn ensure_page(&mut self, va: usize) -> Result<usize, AspaceError> {
        let v = self.find(va).ok_or(AspaceError::NotMapped)?;
        if let Some((pa, _)) = mmu::translate(self.l0, va) {
            return Ok(pa);
        }
        if v.kind != Kind::Anon {
            return Err(AspaceError::NotMapped);
        }
        self.demand_map(va, v)?;
        mmu::tlb_flush_va(va & !(PAGE_SIZE - 1), self.asid);
        mmu::translate(self.l0, va).map(|x| x.0).ok_or(AspaceError::NotMapped)
    }

    /// Check that [va, va+len) is covered by VMAs that all carry `prot`.
    ///
    /// `len` may be zero (an empty write is a no-op); alignment is not
    /// required — the caller decides whether byte ranges are allowed.
    pub fn check_user_access(&self, va: usize, len: usize, prot: u32) -> Result<(), AspaceError> {
        let end = va.checked_add(len).ok_or(AspaceError::BadRange)?;
        let mut a = va;
        while a < end {
            let v = self.find(a).ok_or(AspaceError::NotMapped)?;
            if v.prot & prot != prot {
                return Err(AspaceError::Permission);
            }
            a = v.end.min(end);
        }
        Ok(())
    }

    /// Write data into user memory, enforcing the VMA's write permission.
    pub fn write_user(&mut self, va: usize, data: &[u8]) -> Result<(), AspaceError> {
        self.check_user_access(va, data.len(), PROT_WRITE)?;
        self.write_user_force(va, data)
    }

    /// Write data into user memory, bypassing `PROT_*`.
    ///
    /// This is the loader/upcall path: ELF segments are written before they
    /// become executable, signal frames are pushed into a read-only mapping,
    /// and similar kernel-owned state must reach a region the user cannot
    /// write. Only anonymous pages are demand-allocated; pages that already
    /// exist (for example shared physical pages) are written in place. Regular
    /// syscall paths must use `write_user` (or the checked wrapper in
    /// `syscall::proc`) instead.
    pub fn write_user_force(&mut self, va: usize, data: &[u8]) -> Result<(), AspaceError> {
        let mut off = 0;
        while off < data.len() {
            let a = va + off;
            let pa = self.ensure_page(a)?;
            let n = (PAGE_SIZE - (a & (PAGE_SIZE - 1))).min(data.len() - off);
            unsafe { copy_nonoverlapping(data.as_ptr().add(off), pa as *mut u8, n) };
            off += n;
        }
        Ok(())
    }

    pub fn read_user(&mut self, va: usize, out: &mut [u8]) -> Result<(), AspaceError> {
        let mut off = 0;
        while off < out.len() {
            let a = va + off;
            let pa = self.ensure_page(a)?;
            let n = (PAGE_SIZE - (a & (PAGE_SIZE - 1))).min(out.len() - off);
            unsafe { copy_nonoverlapping(pa as *const u8, out.as_mut_ptr().add(off), n) };
            off += n;
        }
        Ok(())
    }

    /// Reconcile the I/D caches after loading code.
    ///
    /// D-cache is cleaned to the point of unification per mapped page (by PA,
    /// which is valid because RAM is identity-mapped), then the I-cache is
    /// invalidated per line inside the loaded range with `ic ivau` followed by
    /// `dsb ish`.
    ///
    /// Contract: the maintenance ops take *virtual* addresses interpreted in
    /// the currently active TTBR0, so `sync_exec` may only be used when the
    /// owning address space has been activated (`self.activate()` / a thread
    /// bound to this process). The assertion below catches a missing activation
    /// in debug builds; release builds must respect the contract at the call
    /// sites (loader, fork, exec).
    pub fn sync_exec(&mut self, va: usize, len: usize) {
        debug_assert_eq!(
            self.active_ttbr0() & mmu::ADDR_MASK,
            self.l0 as u64,
            "sync_exec requires this AS to be the active TTBR0_EL1"
        );
        let end = va + len;
        let mut a = va & !(PAGE_SIZE - 1);
        while a < end {
            if let Some((pa, _)) = mmu::translate(self.l0, a) {
                cache::clean_dcache_to_pou(pa, pa + PAGE_SIZE);
            }
            a += PAGE_SIZE;
        }
        cache::invalidate_icache_range(va, end);
    }

    pub fn translate(&self, va: usize) -> Option<(usize, u64)> {
        mmu::translate(self.l0, va)
    }

    /// Change memory protection over the range [va, va+len).
    /// The range must be covered by anonymous VMAs; if necessary, VMAs are
    /// split so that only the boundaries inside the range change protection.
    pub fn mprotect(&mut self, va: usize, len: usize, prot: u32) -> Result<(), AspaceError> {
        check_prot(prot)?;
        let end = check_range(va, len)?;

        // Collect the overlapping VMAs and check that the range is covered without holes.
        let mut hits = [EMPTY_VMA; config::MAX_MAPPINGS_PER_PROC];
        let mut nhit = 0usize;
        for i in 0..self.nvma {
            let v = self.vmas[i];
            if v.start < end && v.end > va {
                if v.kind != Kind::Anon {
                    return Err(AspaceError::Permission);
                }
                if nhit >= hits.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                hits[nhit] = v;
                nhit += 1;
            }
        }
        if nhit == 0 {
            return Err(AspaceError::NotMapped);
        }
        // Insertion sort by start.
        for i in 1..nhit {
            let key = hits[i];
            let mut j = i;
            while j > 0 && hits[j - 1].start > key.start {
                hits[j] = hits[j - 1];
                j -= 1;
            }
            hits[j] = key;
        }
        let mut cursor = va;
        for h in &hits[..nhit] {
            if h.start > cursor {
                return Err(AspaceError::NotMapped); // hole in coverage
            }
            if h.end > cursor {
                cursor = h.end;
            }
        }
        if cursor < end {
            return Err(AspaceError::NotMapped);
        }

        // Rebuild the list: parts outside the range keep their previous protection,
        // the intersection gets the new one.
        //
        // `MAX + 2` is sufficient: a VMA yields three pieces only when it
        // contains the whole range, and disjoint VMAs allow at most one such
        // VMA (then there are no other hits). Otherwise every hit adds one
        // piece and at most two hits can straddle a boundary (the first can
        // start before `va`, the last can end after `end`).
        let mut out = [EMPTY_VMA; config::MAX_MAPPINGS_PER_PROC + 2];
        let mut n = 0usize;
        for i in 0..self.nvma {
            let v = self.vmas[i];
            if v.end <= va || v.start >= end {
                if n >= out.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                out[n] = v;
                n += 1;
                continue;
            }
            if v.start < va {
                if n >= out.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                out[n] = Vma { end: va, ..v };
                n += 1;
            }
            let s = v.start.max(va);
            let e = v.end.min(end);
            if n >= out.len() {
                return Err(AspaceError::TooManyMappings);
            }
            out[n] = Vma { start: s, end: e, prot, kind: v.kind };
            n += 1;
            if v.end > end {
                if n >= out.len() {
                    return Err(AspaceError::TooManyMappings);
                }
                out[n] = Vma { start: end, ..v };
                n += 1;
            }
        }
        if n > self.vmas.len() {
            return Err(AspaceError::TooManyMappings);
        }

        {
            let _g = self.lock.lock();
            let mut a = va;
            while a < end {
                // Change attributes of already mapped pages while preserving
                // data. Pages that are not faulted in yet return `None` and
                // keep their protection through the VMA: `demand_map` reads it
                // from the updated VMA when the page is finally created.
                mmu::set_attr(self.l0, a, user_attr(prot) | SW_OWNED);
                a += PAGE_SIZE;
            }
            mmu::tlb_flush_asid(self.asid);
        }

        self.vmas[..n].copy_from_slice(&out[..n]);
        self.nvma = n;
        Ok(())
    }

    /// Permissions of the VMA containing `va` (for access checks from the syscall layer).
    pub fn vma_prot(&self, va: usize) -> Option<u32> {
        self.find(va).map(|v| v.prot)
    }

    fn destroy(&mut self) {
        if self.l0 == 0 {
            return;
        }
        // Never free tables that are live in this CPU's TTBR0.
        if self.active_ttbr0() & mmu::ADDR_MASK == self.l0 as u64 {
            mmu::activate_ttbr0(mmu::kernel_ttbr0());
        }
        // Drop every cached translation (and walk-cache entry) of this ASID
        // *before* any page or table goes back to the PMM; once freed, they
        // can be reallocated to another process immediately.
        mmu::tlb_flush_asid(self.asid);
        {
            let _g = self.lock.lock();
            let l1 = self.l1 as *const u64;
            for i in config::KERNEL_L1_SLOTS..512 {
                let e1 = unsafe { read_volatile(l1.add(i)) };
                if e1 & 3 != 3 {
                    continue;
                }
                let l2 = (e1 & ADDR_MASK) as *const u64;
                for j in 0..512 {
                    let e2 = unsafe { read_volatile(l2.add(j)) };
                    if e2 & 3 != 3 {
                        continue;
                    }
                    let l3 = (e2 & ADDR_MASK) as *const u64;
                    for k in 0..512 {
                        let e3 = unsafe { read_volatile(l3.add(k)) };
                        if e3 & 3 == 3 && e3 & SW_OWNED != 0 {
                            pmm::free_page((e3 & ADDR_MASK) as usize);
                            self.pages = self.pages.saturating_sub(1);
                        }
                    }
                    pmm::free_page(l3 as usize);
                }
                pmm::free_page(l2 as usize);
            }
        }
        pmm::free_page(self.l1);
        pmm::free_page(self.l0);
        // Defensive: nothing may have re-filled the TLB for this ASID; make
        // sure it is clean before the ASID is reused.
        mmu::tlb_flush_asid(self.asid);
        free_asid(self.asid);
        self.l0 = 0;
        self.l1 = 0;
        self.nvma = 0;
        self.pages = 0;
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        self.destroy();
    }
}
