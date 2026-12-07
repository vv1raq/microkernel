//! Все числовые ограничения ядра. Значения достаточны для QEMU-сценария
//! и самотестов; при необходимости их можно увеличить (память под таблицы
//! выделяется статически, поэтому растёт размер BSS).
#![allow(dead_code)]

pub const KERNEL_NAME: &str = "aarch64 microkernel";

// ---- Платформа ----
/// Адрес PL011 по умолчанию (QEMU virt) до разбора DTB.
pub const QEMU_UART_BASE: usize = 0x0900_0000;
/// Максимум CPU (QEMU virt -smp 8).
pub const MAX_CPUS: usize = 8;

// ---- Стеки ----
/// Стек загрузочного CPU (этап 1). Должен совпадать с boot.S (const-операнд).
pub const BOOT_STACK_SIZE: usize = 64 * 1024;
/// Стек потока ядра (этап 3).
pub const KERNEL_STACK_SIZE: usize = 32 * 1024;
/// Стек пользовательского потока (этап 4).
pub const USER_STACK_SIZE: usize = 64 * 1024;

// ---- FDT ----
/// Максимальный размер принимаемого DTB.
pub const FDT_MAX_SIZE: usize = 2 * 1024 * 1024;
/// Максимальная глубина вложенности узлов.
pub const FDT_MAX_DEPTH: usize = 16;
/// Максимум регионов памяти / зарезервированных диапазонов из DTB.
/// Qualcomm DTB (SM6375) описывает десятки reserved-memory узлов.
pub const FDT_MAX_REGIONS: usize = 96;
/// Максимум зарезервированных диапазонов в PMM (этап 2).
pub const PMM_MAX_RESERVED: usize = 96;

// ---- Диагностика ----
pub const BACKTRACE_MAX_DEPTH: usize = 24;
/// Вызвать `brk #0` после старта (проверка обработчика исключений).
pub const BOOT_SELFTEST_EXCEPTION: bool = false;
/// Запускать EL0-shell после самотестов.
pub const BOOT_SHELL: bool = true;
/// Framebuffer-консоль: если в DT есть splash_region/simple-framebuffer,
/// вывод дублируется на экран. Значения ниже — fallback для veux.
pub const FB_DEFAULT_WIDTH: u32 = 1080;
pub const FB_DEFAULT_HEIGHT: u32 = 2400;
pub const FB_DEFAULT_BPP: u32 = 32;
pub const BOOT_FB_CONSOLE: bool = true;
/// Включить PAN (Privileged Access Never), если CPU его поддерживает.
/// Ядро работает с пользовательской памятью через физические адреса, поэтому
/// PAN не мешает copy_to/from_user, но блокирует случайный доступ к EL0-VA.
pub const HARDEN_PAN: bool = true;
/// Guard-страница под каждым стеком потока ядра (1 страница на поток).
pub const HARDEN_STACK_GUARD: bool = true;

// ---- Планировщик (этап 3) ----
pub const SCHED_HZ: u32 = 100;
/// Квант = 5 тиков при 100 Гц = 50 мс.
pub const SCHED_QUANTUM_TICKS: u32 = 5;
pub const PRIORITY_LEVELS: usize = 8;
pub const DEFAULT_PRIORITY: u8 = 3;
/// Через сколько тиков ожидания в очереди поднять приоритет на 1
/// (защита от голодания на нижних приоритетах).
pub const SCHED_AGING_TICKS: u8 = 50;

// ---- Процессы и объекты (этап 4) ----
pub const MAX_PROCESSES: usize = 64;
pub const MAX_THREADS: usize = 128;
pub const MAX_CAPS_PER_PROC: usize = 64;
/// Квоты на процесс: один процесс не должен выесть всю RAM/таблицу потоков.
pub const MAX_PAGES_PER_PROC: usize = 4096; // 16 MiB
pub const MAX_THREADS_PER_PROC: usize = 16;
pub const MAX_MAPPINGS_PER_PROC: usize = 32;
pub const MAX_KERNEL_OBJECTS: usize = 512;
pub const MAX_ENDPOINTS: usize = 64;
pub const MAX_PORTS: usize = 64;
/// Максимум объектов-уведомлений (notification/event bitset).
pub const MAX_NOTIFICATIONS: usize = 64;
pub const PORT_QUEUE_DEPTH: usize = 16;
pub const MAX_SHM_REGIONS: usize = 32;
pub const IPC_MSG_WORDS: usize = 8;
/// Максимальный размер EL0-образа, который `process_create` копирует из
/// памяти родителя (страницы-«стейджинг» выделяются из PMM).
pub const MAX_PROCESS_IMAGE: usize = 64 * 1024;
/// Длина очереди ожидающих потоков у объекта (endpoint/port/futex).
pub const WAIT_QUEUE_LEN: usize = 8;

// ---- Системные вызовы и futex (этап 5) ----
/// Число слотов futex-таблицы (ключ — физический адрес слова).
pub const FUTEX_SLOTS: usize = 64;

// ---- Драйверы (этап 5) ----
pub const MAX_DRIVERS: usize = 16;
/// QEMU virt описывает 32 virtio-mmio узла плюс UART/GIC/timer и т.д.
pub const MAX_DEVICES: usize = 64;

// ---- Файловая система (этап 5) ----
pub const FS_MAX_NAME_LEN: usize = 255;
pub const FS_MAX_PATH_LEN: usize = 1024;
/// Максимум открытых файловых дескрипторов на процесс.
pub const MAX_FDS_PER_PROC: usize = 32;

// ---- Память (этап 2) ----
pub const PAGE_SIZE: usize = 4096;
pub const BLOCK_2M: usize = 2 * 1024 * 1024;
/// Максимум непрерывных диапазонов свободной памяти в PMM.
pub const PMM_MAX_RANGES: usize = 96;
/// Резерв, если DTB недоступен (QEMU virt, 512 MiB).
pub const DEFAULT_RAM_BASE: usize = 0x4000_0000;
pub const DEFAULT_RAM_SIZE: usize = 512 * 1024 * 1024;
/// Окно пользователя: [USER_VA_BASE, USER_VA_END). Должно лежать в первом
/// 512-GiB слоте L0 и начинаться на границе 1 GiB. Вся физическая память и MMIO
/// ядра (identity) обязаны быть ниже USER_VA_BASE. 64 GiB выбраны с запасом под
/// реальные устройства: на SM6375 RAM начинается с 0x8000_0000 и занимает
/// 6–8 GiB, т.е. выходит за 4 GiB.
pub const USER_VA_BASE: usize = 0x10_0000_0000;
pub const USER_VA_END: usize = 0x80_0000_0000;
/// Начало области автоматических отображений shared memory (на границе 1 GiB).
pub const USER_MMAP_BASE: usize = USER_VA_BASE + 0x4000_0000;
/// Начало кучи (brk/sbrk). Отдельный регион ниже mmap-окна, на 256 MiB.
pub const USER_HEAP_BASE: usize = USER_VA_BASE + 0x1000_0000;
/// Максимальный размер кучи: brk не может выйти выше `USER_HEAP_BASE + MAX`.
/// 64 MiB гарантированно не пересекаются с mmap-окном (1 GiB).
pub const USER_HEAP_MAX: usize = 64 * 1024 * 1024;
/// Куда загрузчик копирует первый EL0-образ (4 GiB + 64 KiB).
pub const USER_CODE_BASE: usize = USER_VA_BASE + 0x1_0000;
/// Верх пользовательского стека первого процесса (8 GiB).
pub const USER_STACK_TOP: usize = USER_VA_BASE + 0x1_0000_0000;
/// Число слотов L1 ядра (по 1 GiB), общих для всех адресных пространств.
pub const KERNEL_L1_SLOTS: usize = USER_VA_BASE >> 30;
/// ASID 8 бит; ASID 0 зарезервирован за ядром.
pub const MAX_ASIDS: usize = 256;

// ---- Прерывания, SMP, планировщик (этап 3) ----
/// SGI для перепланирования на других ядрах.
pub const IPI_RESCHED: u32 = 0;
/// INTID физического таймера EL1 (PPI 14 + 16), если DTB не сообщил иное.
pub const TIMER_IRQ_DEFAULT: u32 = 30;
/// Размер таблицы обработчиков прерываний (INTID 0..1019).
pub const IRQ_TABLE_SIZE: usize = 1024;
/// Приоритет GIC по умолчанию (меньше число — выше приоритет).
pub const GIC_DEFAULT_PRIORITY: u8 = 0xa0;
/// Сколько ждать запуска вторичного ядра после PSCI CPU_ON.
pub const SECONDARY_BOOT_TIMEOUT_MS: u64 = 1000;
