//! All numeric limits of the kernel. The values are sufficient for the QEMU
//! scenario and selftests; they can be increased if needed (memory for tables
//! is allocated statically, so the BSS size grows).
#![allow(dead_code)]

pub const KERNEL_NAME: &str = "aarch64 microkernel";

// ---- Platform ----
/// Default PL011 address (QEMU virt) before the DTB is parsed.
pub const QEMU_UART_BASE: usize = 0x0900_0000;
/// Maximum number of CPUs (QEMU virt -smp 8).
pub const MAX_CPUS: usize = 8;

// ---- Stacks ----
/// Boot CPU stack (stage 1). Must match boot.S (const operand).
pub const BOOT_STACK_SIZE: usize = 64 * 1024;
/// Kernel thread stack (stage 3).
pub const KERNEL_STACK_SIZE: usize = 32 * 1024;
/// User thread stack (stage 4).
pub const USER_STACK_SIZE: usize = 64 * 1024;

// ---- FDT ----
/// Maximum size of an accepted DTB.
pub const FDT_MAX_SIZE: usize = 2 * 1024 * 1024;
/// Maximum node nesting depth.
pub const FDT_MAX_DEPTH: usize = 16;
/// Maximum number of memory regions / reserved ranges from the DTB.
/// The Qualcomm DTB (SM6375) describes dozens of reserved-memory nodes.
pub const FDT_MAX_REGIONS: usize = 96;
/// Maximum number of reserved ranges in the PMM (stage 2).
pub const PMM_MAX_RESERVED: usize = 96;

// ---- Diagnostics ----
pub const BACKTRACE_MAX_DEPTH: usize = 24;
/// Execute `brk #0` after startup (tests the exception handler).
pub const BOOT_SELFTEST_EXCEPTION: bool = false;
/// Launch the EL0 shell after the selftests.
pub const BOOT_SHELL: bool = true;
/// Framebuffer console: if the DT has splash_region/simple-framebuffer,
/// output is mirrored to the screen. The values below are fallbacks for veux.
pub const FB_DEFAULT_WIDTH: u32 = 1080;
pub const FB_DEFAULT_HEIGHT: u32 = 2400;
pub const FB_DEFAULT_BPP: u32 = 32;
pub const BOOT_FB_CONSOLE: bool = true;
/// GENI UART TX on veux: the debug UART is usually not connected, and polling
/// a dead FIFO can stall the boot. RX stays available. Set to `true` when a
/// 1.8 V UART is attached. QEMU uses PL011 and is unaffected.
pub const BOOT_GENI_TX: bool = false;
/// UFS writes. Off by default: on a real phone the UFS LUN holds the user's
/// Android partitions, and the block/EXT2 self-tests write to the selected
/// device. Reads (INQUIRY, GPT, EXT2 read-only use) work either way. Enable
/// only with a dedicated, disposable `rootfs` partition.
pub const BOOT_UFS_WRITE: bool = false;
/// Re-run the UFS PHY calibration tables before link startup. Set to `false`
/// to reuse the PHY state the bootloader left behind (useful when the
/// tables do not match the SoC).
pub const BOOT_UFS_PHY_CAL: bool = true;
/// DSI diagnostics/sequencing over the bootloader-initialized link.
/// `BOOT_DSI_READ_POWER` sends one DCS 0x0A read; `BOOT_DSI_PANEL_SEQUENCE`
/// re-sends the full parsed panel on-sequence (experimental: it can disturb a
/// live bootloader splash, so both default to off).
pub const BOOT_DSI_READ_POWER: bool = false;
pub const BOOT_DSI_PANEL_SEQUENCE: bool = false;
/// Diagnostic builds (see `make diagimg` / `make safeimg`).
pub const BOOT_DIAG_MARKER: bool = cfg!(feature = "diag-marker");
pub const BOOT_SAFE_MODE: bool = cfg!(feature = "safe-mode");
pub const BOOT_VERBOSE_PROBES: bool = cfg!(feature = "verbose-probes");
pub const BOOT_FB_TEST: bool = cfg!(feature = "fb-test");
pub const BOOT_FB_FILL: bool = cfg!(feature = "fb-fill");
/// Print the live SDE SSPP registers on screen (at the proven splash buffer)
/// and halt. Produces a photo from which the real base/stride/format can be
/// read even when the pixels are too corrupted to show fbcon text.
pub const BOOT_FB_PROBE: bool = cfg!(feature = "fb-probe");
/// Stop immediately after fbcon initialization (before device probes,
/// selftests, SMP activity and the shell). Isolates the console from the rest
/// of the boot: if the text is clean here but not in a full boot, something
/// after fbcon is corrupting the framebuffer.
pub const BOOT_FB_HALT: bool = cfg!(feature = "fb-halt");
/// Paint four bands, each with exactly one byte set to 0xFF, to find which byte
/// the SDE treats as alpha. The band that becomes solid black is the alpha byte.
pub const BOOT_FB_ALPHA: bool = cfg!(feature = "fb-alpha");
/// Draw the same bands before and after `mm::init` on the proven splash base to
/// separate "mm::init clobbers the buffer" from "post-MMU stores do not land".
pub const BOOT_FB_COMPARE: bool = cfg!(feature = "fb-compare");
/// Full-screen post-MMU fill plus bands at increasing depth and an allocator
/// guard, to test the write path, the visible buffer span and PMM overlap.
pub const BOOT_FB_SPAN: bool = cfg!(feature = "fb-span");
/// veux continuous-splash fallback, used by the diagnostic marker and by
/// fbcon when the boot DTB does not describe `splash_region`.
pub const DIAG_FB_BASE: usize = 0x8520_0000;
pub const DIAG_FB_WIDTH: usize = 1080;
pub const DIAG_FB_BPP: usize = 32;
pub const FB_FALLBACK_BASE: usize = DIAG_FB_BASE;
pub const FB_FALLBACK_SIZE: usize = 12 * 1024 * 1024;
/// Enable PAN (Privileged Access Never) if the CPU supports it.
/// The kernel accesses user memory via physical addresses, so
/// PAN does not get in the way of copy_to/from_user, but it blocks stray access to EL0-VA.
pub const HARDEN_PAN: bool = true;
/// Guard page under each kernel thread stack (1 page per thread).
pub const HARDEN_STACK_GUARD: bool = true;

// ---- Scheduler (stage 3) ----
pub const SCHED_HZ: u32 = 100;
/// Quantum = 5 ticks at 100 Hz = 50 ms.
pub const SCHED_QUANTUM_TICKS: u32 = 5;
pub const PRIORITY_LEVELS: usize = 8;
pub const DEFAULT_PRIORITY: u8 = 3;
/// After how many wait ticks in the queue to raise the priority by 1
/// (starvation protection at low priorities).
pub const SCHED_AGING_TICKS: u8 = 50;

// ---- Processes and objects (stage 4) ----
pub const MAX_PROCESSES: usize = 64;
pub const MAX_THREADS: usize = 128;
pub const MAX_CAPS_PER_PROC: usize = 64;
/// Per-process quotas: a single process must not eat all of RAM/the thread table.
pub const MAX_PAGES_PER_PROC: usize = 4096; // 16 MiB
pub const MAX_THREADS_PER_PROC: usize = 16;
pub const MAX_MAPPINGS_PER_PROC: usize = 32;
pub const MAX_KERNEL_OBJECTS: usize = 512;
pub const MAX_ENDPOINTS: usize = 64;
pub const MAX_PORTS: usize = 64;
/// Maximum number of notification objects (notification/event bitset).
pub const MAX_NOTIFICATIONS: usize = 64;
pub const PORT_QUEUE_DEPTH: usize = 16;
pub const MAX_SHM_REGIONS: usize = 32;
pub const IPC_MSG_WORDS: usize = 8;
/// Maximum size of an EL0 image that `process_create` copies from the
/// parent's memory (staging pages are allocated from the PMM).
pub const MAX_PROCESS_IMAGE: usize = 64 * 1024;
/// Length of the queue of waiting threads at an object (endpoint/port/futex).
pub const WAIT_QUEUE_LEN: usize = 8;

// ---- System calls and futex (stage 5) ----
/// Number of slots in the futex table (key is the physical address of the word).
pub const FUTEX_SLOTS: usize = 64;

// ---- Drivers (stage 5) ----
pub const MAX_DRIVERS: usize = 16;
/// QEMU virt describes 32 virtio-mmio nodes plus UART/GIC/timer etc.
pub const MAX_DEVICES: usize = 64;

// ---- File system (stage 5) ----
pub const FS_MAX_NAME_LEN: usize = 255;
pub const FS_MAX_PATH_LEN: usize = 1024;
/// Maximum number of open file descriptors per process.
pub const MAX_FDS_PER_PROC: usize = 32;

// ---- Memory (stage 2) ----
pub const PAGE_SIZE: usize = 4096;
pub const BLOCK_2M: usize = 2 * 1024 * 1024;
/// Maximum number of contiguous free-memory ranges in the PMM.
pub const PMM_MAX_RANGES: usize = 96;
/// Fallback if the DTB is unavailable (QEMU virt, 512 MiB).
pub const DEFAULT_RAM_BASE: usize = 0x4000_0000;
pub const DEFAULT_RAM_SIZE: usize = 512 * 1024 * 1024;
/// User window: [USER_VA_BASE, USER_VA_END). Must lie in the first
/// 512-GiB L0 slot and start at a 1 GiB boundary. All physical memory and kernel
/// MMIO (identity) must be below USER_VA_BASE. 64 GiB was chosen with headroom for
/// real devices: on SM6375 RAM starts at 0x8000_0000 and occupies
/// 6–8 GiB, i.e. it goes beyond 4 GiB.
pub const USER_VA_BASE: usize = 0x10_0000_0000;
pub const USER_VA_END: usize = 0x80_0000_0000;
/// Start of the automatic shared-memory mapping area (at a 1 GiB boundary).
pub const USER_MMAP_BASE: usize = USER_VA_BASE + 0x4000_0000;
/// Heap start (brk/sbrk). A separate region below the mmap window, at 256 MiB.
pub const USER_HEAP_BASE: usize = USER_VA_BASE + 0x1000_0000;
/// Maximum heap size: brk cannot go above `USER_HEAP_BASE + MAX`.
/// 64 MiB is guaranteed not to overlap the mmap window (1 GiB).
pub const USER_HEAP_MAX: usize = 64 * 1024 * 1024;
/// Where the loader copies the first EL0 image (4 GiB + 64 KiB).
pub const USER_CODE_BASE: usize = USER_VA_BASE + 0x1_0000;
/// Top of the first process's user stack (8 GiB).
pub const USER_STACK_TOP: usize = USER_VA_BASE + 0x1_0000_0000;
/// Number of kernel L1 slots (1 GiB each), shared by all address spaces.
pub const KERNEL_L1_SLOTS: usize = USER_VA_BASE >> 30;
/// ASID is 8 bits; ASID 0 is reserved for the kernel.
pub const MAX_ASIDS: usize = 256;

// ---- Interrupts, SMP, scheduler (stage 3) ----
/// SGI for rescheduling on other CPUs.
pub const IPI_RESCHED: u32 = 0;
/// INTID of the EL1 physical timer (PPI 14 + 16) unless the DTB says otherwise.
pub const TIMER_IRQ_DEFAULT: u32 = 30;
/// Size of the interrupt handler table (INTID 0..1019).
pub const IRQ_TABLE_SIZE: usize = 1024;
/// Default GIC priority (lower number — higher priority).
pub const GIC_DEFAULT_PRIORITY: u8 = 0xa0;
/// How long to wait for a secondary CPU to start after PSCI CPU_ON.
pub const SECONDARY_BOOT_TIMEOUT_MS: u64 = 1000;
