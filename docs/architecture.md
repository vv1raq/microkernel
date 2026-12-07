# Архитектура

Микрокернел для AArch64 (QEMU virt и Qualcomm SM6375/veux). Код — `no_std`,
без внешних крейтов; ядро работает на EL1, пользовательские программы — на
EL0, запуск возможен и на EL2 (virtualization=on).

## Загрузка

1. `arch/aarch64/boot.S`: Linux arm64 Image header, выбор EL1/EL2, маска
   исключений, очистка BSS, `kernel_main(dtb)`.
2. `fdt`: разбор DTB до консоли (адрес UART известен только из него),
   выбор PL011 или Qualcomm GENI.
3. `mm::init`: проверка карты RAM (>4 GiB, слияние регионов), PMM,
   identity-таблицы ядра, W^X, включение MMU.
4. `drivers::registry::discover`: FDT-узлы → встроенные драйверы
   (console, GIC, timer, watchdog, virtio-mmio, UFS).
5. Watchdog APPS, virtio-blk, EXT2, GICv3, таймер, SMP (`PSCI CPU_ON`),
   планировщик и самотесты; затем EL0 init/shell.

## Память

* 4 KiB granule, 48-бит VA. Ядро identity-mapped (VA == PA), пользователь —
  окно `[0x10_0000_0000, 0x80_0000_0000)` (64–512 GiB), поэтому RAM 6–8 GiB
  SM6375 помещается в identity-карту.
* PMM: bump + free-list, таблица refcount (`u8` на страницу). Выделение
  обнуляет страницу; double-free обнаруживается и не возвращает страницу в
  список. Refcount — база для COW/fork.
* Каждый процесс имеет L0/L1 и собственный `SpinLock` таблиц; глобальный
  `PT_LOCK` остаётся только для общих таблиц ядра (map_device/init).
* Анонимная память — demand paging: page fault создаёт страницу и повторяет
  инструкцию. `mmap`, `mprotect`, `brk/sbrk`, guard-страница под стеком.
* Квоты: 4096 страниц и 16 потоков на процесс, 64 capability.
* Hardening: PAN (SPAN), guard-страницы kernel-стеков (2 MiB блок при
  необходимости разбивается на 4 KiB таблицу), проверка всех user-указателей.

## Планировщик и SMP

Приоритетный round-robin (8 уровней), глобальная очередь под `SCHED_LOCK`,
квант 5 тиков при 100 Гц. Двухэтапное переключение: сначала сохраняется SP
предыдущего потока, затем публикуется его состояние. Per-CPU тики и aging:
поток, простой в Ready `SCHED_AGING_TICKS` тиков, получает +1 приоритет до
запуска. Вторичные ядра стартуют через PSCI, boot-CPU чистит D-кэш для кода
`secondary_entry` и стека, GICR привязывается по `GICR_TYPER.Affinity_Value`.

## Процессы, capability, IPC

* `Process` = CSpace + AddressSpace + fd-таблица + shm-отображения +
  обработчики сигналов. Потоки привязываются к процессу через `BIND`.
* Capability: объект + права + badge + epoch. `dup/mint/transfer/revoke`
  позволяют строить права по принципу наименьших привилегий; transfer
  адресуется `dst_pid`.
* Синхронный IPC: endpoint (send/recv/call/reply) с наследованием
  приоритета. Асинхронный: port (очередь фиксированной глубины) и
  notification (64-битный bitset).
* Futex ключуется физическим адресом, поэтому shm, отображённый по разным
  VA/в разные процессы, синхронизируется корректно.
* Сигналы: fault/BRK доставляются в EL0-обработчик; `TrapFrame` сохраняется
  на пользовательском стеке, `SYS_SIGRETURN` восстанавливает контекст.
  По умолчанию процесс завершается со статусом `128+signum`.

## Драйверы и хранилище

* Реестр FDT — единственный источник MMIO-адресов и IRQ; `device_create`
  проверяет окно по реестру.
* UART: PL011 и GENI, TX/RX, IRQ + polling, кольцевой буфер ввода.
* Watchdog: `qcom,msm-watchdog`; выключение, иначе периодический `WDT_RST`.
* Блоки: virtio-mmio (legacy/modern split virtqueue, polling) и probe UFS HCI.
* ФС EXT2 (rev 1): суперблок, group descriptor, block/inode bitmap, inode
  table, direct + single-indirect блоки, плоский корень. Монтирует существующий
  EXT2 (`e2fsprogs`-совместимый) или форматирует пустой носитель. Без диска
  работает как ramfs; с virtio-blk сохраняется между загрузками.
* VFS: fd-таблица на процесс, `open/read/write/close/stat/lseek/unlink/readdir`,
  спецфайлы `/dev/*`.

## Консоль

Вывод идёт одновременно в UART (если он есть) и в framebuffer. Framebuffer
console использует `simple-framebuffer` или Qualcomm `splash_region`
(continuous splash) с fallback-разрешением 1080×2400×32; на реальном
устройстве это позволяет видеть лог/panic/shell без UART. Ввод при этом
по-прежнему требует UART (или будущего USB/тач-драйвера).

## Пользовательская среда

EL0-образ (`user/init.S`) — позиционно-независимый код: тесты ядра и
интерактивный shell (`help`, `ls`, `cat`, `write`, `rm`, `echo`, `exit`).
Ввод консоли неблокирующий (`-EAGAIN` → `yield`), поэтому syscall не держит
блокировку таблицы процессов во время ожидания.
