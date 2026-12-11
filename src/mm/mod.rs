pub mod aspace;
pub mod mmu;
pub mod pmm;
pub mod range;
pub mod selftest;

use crate::config;
use crate::fdt::{Fdt, Region};
use range::{align_down, align_up, push, Range};

const ERR_RSV: &str = "too many reserved regions (DTB reserved-memory/DTB/initrd/kernel image)";

/// Page-safe range from an FDT `(base, size)` pair. `base + size` used to wrap
/// to a tiny/empty range that `push` dropped silently, so a reserved region
/// near the top of the address space vanished and the PMM could hand it out.
/// The end is saturated instead, and clamped so `align_up` cannot overflow.
fn fdt_range(base: u64, size: u64) -> Range {
    let top = align_down(usize::MAX, config::PAGE_SIZE);
    let start = (base as usize).min(top);
    let end = base.saturating_add(size).min(top as u64) as usize;
    Range::new(start, end)
}

/// `push` that reports a full table instead of silently dropping the range.
fn add(list: &mut [Range], n: &mut usize, r: Range, err: &'static str) -> Result<(), &'static str> {
    if push(list, n, r) {
        Ok(())
    } else {
        Err(err)
    }
}

/// Validate the physical RAM map before building the tables: non-zero total
/// size and everything below the kernel identity window. (Empty ranges never
/// get here — `push` drops them — and overlaps are merged by `range::merge`.)
fn validate_map(mem: &[Range]) -> Result<(), &'static str> {
    let mut total: u64 = 0;
    for r in mem {
        if r.start >= config::USER_VA_BASE || r.end > config::USER_VA_BASE {
            return Err("RAM outside kernel identity window (raise USER_VA_BASE)");
        }
        total = total.saturating_add((r.end - r.start) as u64);
    }
    if total == 0 {
        return Err("zero-sized RAM");
    }
    Ok(())
}

/// Full memory initialization: PMM -> kernel tables -> enabling the MMU.
pub fn init(fdt: Option<&Fdt>, dtb: usize) -> Result<(), &'static str> {
    let z = Range::default();
    let mut mem = [z; config::PMM_MAX_RANGES];
    let mut rsv = [z; config::PMM_MAX_RANGES];
    let mut nomap = [z; config::PMM_MAX_RANGES];
    let (mut nm, mut nr, mut nn) = (0, 0, 0);

    match fdt {
        Some(f) => {
            let mut regs = [Region::default(); config::FDT_MAX_REGIONS];
            let n = f.memory(&mut regs);
            for r in &regs[..n] {
                add(&mut mem, &mut nm, fdt_range(r.base, r.size), "too many RAM regions in the DTB")?;
            }
            let n = f.reserved(&mut regs);
            for r in &regs[..n] {
                let rg = fdt_range(r.base, r.size);
                add(&mut rsv, &mut nr, rg, ERR_RSV)?;
                if r.no_map {
                    add(&mut nomap, &mut nn, rg, "too many no-map regions in the DTB")?;
                }
            }
            // Coalesce first so the extra entries below still have room.
            nr = range::merge(&mut rsv[..nr], nr);
            add(&mut rsv, &mut nr, fdt_range(dtb as u64, f.total_size() as u64), ERR_RSV)?;
            if let Some((s, e)) = f.initrd() {
                add(&mut rsv, &mut nr, fdt_range(s, e.saturating_sub(s)), ERR_RSV)?;
            }
        }
        None => {
            add(
                &mut mem,
                &mut nm,
                Range::new(config::DEFAULT_RAM_BASE, config::DEFAULT_RAM_BASE + config::DEFAULT_RAM_SIZE),
                "too many RAM regions",
            )?;
        }
    }
    crate::diag_stage(dtb, 10, 0x00ff_ff00); // FDT memory/reserved parsed
    if nm == 0 {
        return Err("no RAM described");
    }
    // 6–8 GiB of RAM on SM6375: the DTB may describe several regions,
    // overlap with reserved-memory, and extend beyond 4 GiB. Check this before
    // the PMM/MMU, otherwise the error shows up as a panic on the page tables.
    validate_map(&mem[..nm])?;
    nm = range::merge(&mut mem[..nm], nm);
    crate::diag_stage(dtb, 11, 0x0000_ffff); // ranges validated
    // The kernel image must live inside a described RAM range; otherwise the
    // PMM could hand out its pages before it is ever mapped.
    let img = mmu::kernel_image();
    if !mem[..nm].iter().any(|r| img.start >= r.start && img.end <= r.end) {
        return Err("kernel image outside described RAM");
    }

    // The kernel image is pushed last, so a full table used to drop exactly the
    // reservation that matters most.
    nr = range::merge(&mut rsv[..nr], nr);
    add(&mut rsv, &mut nr, img, ERR_RSV)?;
    if !pmm::init(&mem[..nm], &rsv[..nr]) {
        return Err("PMM range table overflow (too many memory/reserved regions)");
    }
    crate::diag_stage(dtb, 12, 0x00ff_00ff); // PMM ready

    // mappable RAM = RAM minus no-map
    let mut ram = mem;
    let mut nram = nm;
    for r in &nomap[..nn] {
        // A lost remainder is safe for the PMM, but here it would leave RAM
        // unmapped, so treat an overflow as an error.
        if range::exclude(&mut ram, &mut nram, align_down(r.start, config::PAGE_SIZE), align_up(r.end, config::PAGE_SIZE)) {
            return Err("RAM range table overflow after no-map exclusion");
        }
    }
    // The bootloader places the kernel at LOAD_BASE even when the boot DTB
    // still marks that carveout as no-map (veux `hyp@80000000` covers the
    // whole image). The MMU must map its own text/data, otherwise enabling it
    // faults on the next instruction fetch. On QEMU the image is already part
    // of the normal RAM range, so only add it when a no-map exclusion removed
    // it. A no-map region may also cover only part of the image: the image is
    // then added whole and overlaps what is left of its RAM range, so the list
    // must be merged (sorting alone left overlapping ranges, and `mmu::init`
    // then failed with `Exists` when mapping the same page twice).
    let img = mmu::kernel_image();
    let covered = ram[..nram]
        .iter()
        .any(|r| img.start >= r.start && img.end <= r.end);
    if !covered {
        add(&mut ram, &mut nram, img, "no room to map the kernel image")?;
        nram = range::merge(&mut ram[..nram], nram);
    }

    // MMIO needed immediately: the console UART window (PL011 or GENI) from the DTB.
    let mut devs = [z; 1];
    let nd = if crate::console::uart::present() {
        let uart = crate::console::uart::base();
        devs[0] = Range::new(uart, uart + crate::console::uart::size());
        1
    } else {
        0
    };
    crate::diag_stage(dtb, 13, 0x00ff_8000); // before page tables
    mmu::init(&ram[..nram], &devs[..nd]).map_err(|_| "mmu::init failed")?;
    crate::diag_stage(dtb, 14, 0x0080_00ff); // page tables built
    mmu::enable_on_this_cpu(true);
    crate::diag_stage(dtb, 15, 0x0000_ff80); // MMU enabled
    Ok(())
}
