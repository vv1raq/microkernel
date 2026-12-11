//! Memory self-tests (run after the MMU is enabled).
use super::aspace::*;
use super::{mmu, pmm};
use crate::config::{self, PAGE_SIZE};
use crate::kprintln;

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

pub fn run() -> bool {
    let mut ok = true;
    kprintln!("mm selftest:");
    let (_, free0) = pmm::stats();

    // --- PMM ---
    let a = pmm::alloc_page().unwrap_or(0);
    check!(ok, a != 0 && a % PAGE_SIZE == 0, "alloc_page aligned");
    check!(
        ok,
        a != 0 && pmm::in_ram_range(a, PAGE_SIZE),
        "pmm: full page range is RAM"
    );
    check!(
        ok,
        !pmm::in_ram_range(usize::MAX - PAGE_SIZE / 2, PAGE_SIZE),
        "pmm: overflowing RAM range rejected"
    );
    unsafe { *(a as *mut u64) = 0xdead_beef };
    pmm::free_page(a);
    let b = pmm::alloc_page().unwrap_or(0);
    check!(ok, b != 0 && unsafe { *(b as *const u64) } == 0, "recycled page is zeroed");
    pmm::free_page(b);
    let c = pmm::alloc_contiguous(16, 16).unwrap_or(0);
    check!(ok, c != 0 && c % (16 * PAGE_SIZE) == 0, "alloc_contiguous(16) aligned");
    pmm::free_contiguous(c, 16);
    let (_, free1) = pmm::stats();
    check!(ok, free0 == free1, "pmm: no leak after alloc/free");

    // An unsatisfiable request must not consume or fragment the bump area
    // (it used to dump every range into the single-page free list).
    let (total, _) = pmm::stats();
    check!(
        ok,
        pmm::alloc_contiguous(total + 1, 1).is_none(),
        "pmm: oversized contiguous request fails"
    );
    let c2 = pmm::alloc_contiguous(16, 16).unwrap_or(0);
    check!(
        ok,
        c2 != 0,
        "pmm: contiguous alloc still works after a failed oversized request"
    );
    pmm::free_contiguous(c2, 16);

    // --- refcount + double-free ---
    let d = pmm::alloc_page().unwrap_or(0);
    check!(ok, pmm::refcount(d) == Some(1), "pmm: refcount=1 after alloc");
    let before = pmm::double_frees();
    check!(ok, pmm::free_page(d), "pmm: first free accepted");
    check!(ok, pmm::refcount(d) == Some(0), "pmm: refcount=0 after free");
    check!(
        ok,
        !pmm::free_page(d) && pmm::double_frees() == before + 1,
        "pmm: double-free detected and rejected"
    );
    let (_, free_df) = pmm::stats();
    check!(ok, free_df == free1, "pmm: double-free did not corrupt free list");

    // --- >4 GiB: addressing and merging ranges from the DTB ---
    check!(
        ok,
        config::USER_VA_BASE > 4 * 1024 * 1024 * 1024usize
            && mmu::ADDR_MASK as usize >= 8 * 1024 * 1024 * 1024usize,
        "identity window and PTE mask cover >4 GiB"
    );
    let mut big = [
        super::range::Range::new(0x8000_0000, 0x1_0000_0000),
        super::range::Range::new(0x1_0000_0000, 0x2_0000_0000),
        super::range::Range::new(0x2_0000_0000, 0x2_4000_0000),
    ];
    let bn = super::range::merge(&mut big, 3);
    check!(
        ok,
        bn == 1 && big[0].start == 0x8000_0000 && big[0].end == 0x2_4000_0000,
        "merge 6 GiB memory ranges"
    );

    // --- MMU: kernel permissions ---
    let l0 = mmu::kernel_l0();
    let img = mmu::kernel_image();
    let text = mmu::translate(l0, img.start + 0x1000).map(|x| x.1).unwrap_or(0);
    check!(ok, text != 0 && text & mmu::PXN == 0 && text & (3 << 6) == mmu::AP_RO_EL1, "kernel text is RX");
    let ram = mmu::translate(l0, img.end).map(|x| x.1).unwrap_or(0);
    check!(ok, ram != 0 && ram & mmu::PXN != 0 && ram & (3 << 6) == mmu::AP_RW_EL1, "kernel data is RW+XN");
    let uart = mmu::translate(l0, crate::console::uart::base()).map(|x| x.1).unwrap_or(0);
    check!(ok, uart != 0 && uart & (7 << 2) == mmu::ATTR_IDX_DEVICE, "UART mapped as device");

    // --- Address spaces ---
    let base = config::USER_VA_BASE;
    match AddressSpace::new() {
        Err(_) => check!(ok, false, "aspace create"),
        Ok(mut a) => {
            check!(ok, a.map_anon(base, 4 * PAGE_SIZE, PROT_READ | PROT_WRITE).is_ok(), "map_anon RW");
            check!(ok, a.map_anon(base, PAGE_SIZE, PROT_READ).is_err(), "overlap rejected");
            check!(ok, a.map_anon(base + 0x10_0000, PAGE_SIZE, PROT_WRITE | PROT_EXEC).is_err(), "W^X rejected for user");
            check!(ok, a.map_anon(base + 0x18_0000, PAGE_SIZE, PROT_WRITE).is_err(), "write-only PROT rejected (EL0 has no write-only)");
            check!(ok, a.map_anon(base + 0x20_0000, PAGE_SIZE, PROT_EXEC).is_err(), "exec-only PROT rejected (EL0 has no execute-only)");
            check!(ok, a.map_anon(0x1000, PAGE_SIZE, PROT_READ).is_err(), "kernel VA rejected");
            check!(ok, a.translate(base).is_none(), "page not present before touch");
            check!(ok, a.handle_fault(base + PAGE_SIZE, true, false).is_ok(), "demand fault creates page");
            check!(ok, a.translate(base + PAGE_SIZE).is_some(), "page present after fault");
            check!(ok, a.handle_fault(base + 8 * PAGE_SIZE, false, false).is_err(), "fault outside VMA rejected");
            check!(ok, a.handle_fault(base, false, true).is_err(), "exec fault on RW VMA rejected");
            // mprotect: a separate single-page VMA so that coverage is complete.
            let mp = base + 0x20_0000;
            check!(ok, a.map_anon(mp, PAGE_SIZE, PROT_READ | PROT_WRITE).is_ok(), "map_anon for mprotect");
            check!(ok, a.mprotect(mp, PAGE_SIZE, PROT_NONE).is_ok(), "mprotect to PROT_NONE");
            check!(ok, a.handle_fault(mp, false, false).is_err(), "PROT_NONE fault rejected");
            check!(ok, a.mprotect(mp, PAGE_SIZE, PROT_READ | PROT_WRITE).is_ok(), "mprotect back to RW");
            check!(ok, a.handle_fault(mp, true, false).is_ok(), "writable after mprotect");
            // A partial mprotect splits the VMA and leaves the neighbouring page untouched.
            check!(ok, a.mprotect(base, PAGE_SIZE, PROT_READ).is_ok(), "mprotect partial range splits VMA");
            check!(ok, a.vma_prot(base) == Some(PROT_READ), "partial mprotect updates first page");
            check!(ok, a.vma_prot(base + PAGE_SIZE) == Some(PROT_READ | PROT_WRITE), "neighbouring VMA unchanged");
            let data = [0xabu8; 6000];
            // `base` is read-only after the partial mprotect above.
            check!(ok, a.write_user(base + 100, &data).is_err(), "write_user rejects read-only VMA");
            check!(ok, a.write_user_force(base + 100, &data).is_ok(), "write_user_force bypasses PROT_READ");
            check!(ok, a.write_user(base + PAGE_SIZE, &data).is_ok(), "write_user across pages");
            // An RX mapping may be written only through the forcing path.
            let rx = base + 0x28_0000;
            check!(ok, a.map_anon(rx, PAGE_SIZE, PROT_READ | PROT_EXEC).is_ok(), "map_anon RX");
            check!(ok, a.write_user(rx, &[0u8; 4]).is_err(), "write_user rejects RX mapping");
            check!(ok, a.write_user_force(rx, &[0u8; 4]).is_ok(), "write_user_force writes RX mapping");
            let mut back = [0u8; 6000];
            check!(ok, a.read_user(base + 100, &mut back).is_ok() && back == data, "read_user matches");
            check!(ok, a.unmap(base + PAGE_SIZE, PAGE_SIZE).is_ok() && a.translate(base + PAGE_SIZE).is_none(), "unmap middle page");
            drop(a);
        }
    }
    // --- per-process page quota ---
    if let Ok(mut q) = AddressSpace::new() {
        q.set_page_quota(1);
        let qbase = config::USER_VA_BASE + 0x30_0000;
        let _ = q.map_anon(qbase, 2 * PAGE_SIZE, PROT_READ | PROT_WRITE);
        let first = q.handle_fault(qbase, true, false).is_ok();
        let second = q.handle_fault(qbase + PAGE_SIZE, true, false).is_ok();
        check!(
            ok,
            first && !second && q.pages_used() == 1,
            "per-process page quota enforced"
        );
        drop(q);
    }

    // --- VMA split accounting: a full table must reject, not overflow ---
    if let Ok(mut s) = AddressSpace::new() {
        let p = config::USER_VA_BASE + 0x50_0000;
        // Two multi-page VMAs, then fill the remaining slots with single pages,
        // leaving exactly one free slot.
        let _ = s.map_anon(p, 4 * PAGE_SIZE, PROT_READ);
        let _ = s.map_anon(p + 8 * PAGE_SIZE, 4 * PAGE_SIZE, PROT_READ);
        let mut n = 2usize;
        while n < config::MAX_MAPPINGS_PER_PROC - 1 {
            let va = p + 0x20_0000 + n * 2 * PAGE_SIZE;
            if s.map_anon(va, PAGE_SIZE, PROT_READ).is_err() {
                break;
            }
            n += 1;
        }
        check!(
            ok,
            n == config::MAX_MAPPINGS_PER_PROC - 1,
            "aspace: filled VMA slots except one"
        );
        // Splitting the first VMA consumes the last slot: allowed.
        check!(
            ok,
            s.unmap(p + PAGE_SIZE, 2 * PAGE_SIZE).is_ok(),
            "aspace: unmap split uses the last free slot"
        );
        // The table is now full; splitting another VMA must fail cleanly.
        check!(
            ok,
            s.unmap(p + 8 * PAGE_SIZE + PAGE_SIZE, 2 * PAGE_SIZE).is_err(),
            "aspace: split rejected when the VMA table is full"
        );
        drop(s);
    }

    let (_, free_end) = pmm::stats();
    check!(ok, free0 == free_end, "aspace destroy frees all pages (no leak)");

    let (total, free) = pmm::stats();
    kprintln!("  PMM: {} / {} pages free ({} MiB free)", free, total, free * PAGE_SIZE >> 20);
    ok
}
