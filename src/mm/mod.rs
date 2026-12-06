pub mod aspace;
pub mod mmu;
pub mod pmm;
pub mod range;
pub mod selftest;

use crate::config;
use crate::fdt::{Fdt, Region};
use range::{align_down, align_up, push, Range};

/// Полная инициализация памяти: PMM -> таблицы ядра -> включение MMU.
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
                push(&mut mem, &mut nm, Range::new(r.base as usize, (r.base + r.size) as usize));
            }
            let n = f.reserved(&mut regs);
            for r in &regs[..n] {
                let rg = Range::new(r.base as usize, (r.base + r.size) as usize);
                push(&mut rsv, &mut nr, rg);
                if r.no_map {
                    push(&mut nomap, &mut nn, rg);
                }
            }
            push(&mut rsv, &mut nr, Range::new(dtb, dtb + f.total_size()));
            if let Some((s, e)) = f.initrd() {
                push(&mut rsv, &mut nr, Range::new(s as usize, e as usize));
            }
        }
        None => {
            push(&mut mem, &mut nm, Range::new(config::DEFAULT_RAM_BASE, config::DEFAULT_RAM_BASE + config::DEFAULT_RAM_SIZE));
        }
    }
    if nm == 0 {
        return Err("no RAM described");
    }
    push(&mut rsv, &mut nr, mmu::kernel_image());
    pmm::init(&mem[..nm], &rsv[..nr]);

    // отображаемая RAM = RAM минус no-map
    let mut ram = mem;
    let mut nram = nm;
    for r in &nomap[..nn] {
        range::exclude(&mut ram, &mut nram, align_down(r.start, config::PAGE_SIZE), align_up(r.end, config::PAGE_SIZE));
    }
    range::sort(&mut ram[..nram]);

    // MMIO, нужное сразу: окно консольного UART (PL011 или GENI) из DTB.
    let mut devs = [z; 1];
    let nd = if crate::console::uart::present() {
        let uart = crate::console::uart::base();
        devs[0] = Range::new(uart, uart + crate::console::uart::size());
        1
    } else {
        0
    };
    mmu::init(&ram[..nram], &devs[..nd]).map_err(|_| "mmu::init failed")?;
    mmu::enable_on_this_cpu(true);
    Ok(())
}
