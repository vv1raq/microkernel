# Тестирование

## Локальная сборка и QEMU

```bash
make build
make run        # EL1, QEMU virt, 8 CPU, 512 MiB
make run-el2    # EL2 (virtualization=on)
```

При старте ядро печатает версию, карту памяти, драйверы и запускает
встроенные самотесты:

* `mm`: PMM/refcount/double-free, >4 GiB, MMU-права, demand paging,
  mprotect, квоты;
* `sched`: таймер, SMP, приоритеты, block/wake, per-CPU тики;
* `cap`: объекты, права, transfer/mint/revoke, port, notification;
* `syscall`: shm, futex, VFS, процессы/потоки;
* `EL0`: реальные пользовательские программы, page fault, сигналы.

Успешный прогон заканчивается строками `... selftest PASSED`. Любой
`selftest FAILED`, `KERNEL EXCEPTION` или `panic` — ошибка.

## Диск и ФС

```bash
make run-disk QEMU_DISK=disk.img QEMU_DISK_SZ=16M
```

Первый запуск форматирует EXT2; повторный монтирует существующую ФС.
Совместимость проверяется на хосте:
`e2fsck -fn disk.img` и `debugfs -R 'ls -l /' disk.img`.
Можно смонтировать образ, созданный `mke2fs -t ext2` (в том числе 1 KiB
block size).
`make run-disk` создаёт пустой образ при необходимости. Проверка через shell:

```
write hello.txt hello world
cat hello.txt
ls
rm hello.txt
```

> При подаче ввода через pipe QEMU отдаёт строку целиком; PL011 FIFO может
> переполниться. Для воспроизводимого теста отправляйте символы с задержкой
> ~50–100 мс (интерактивный ввод с клавиатуры работает штатно).

## Framebuffer console

Проверка без реального экрана — через RAM-буфер:

```bash
qemu-system-aarch64 -machine virt,gic-version=3 -cpu cortex-a72 -smp 8 \
  -m 512M -kernel kernel.bin -nographic \
  -append 'fbcon=320x200-32@0x50000000'
```

В логе должно появиться `fbcon: screen output enabled`. На veux ядро
автоматически использует `splash_region` из DTB. Если изображение смещено,
задайте stride в bootargs: `fbcon=1080x2400-32@0x85200000,4352`.

## Rootfs на GPT/EXT2

Ядро разбирает GPT и выбирает раздел по bootarg:

```
root=PARTLABEL=rootfs
```

Если bootarg нет, ищется `rootfs`, затем `linux`, затем `userdata`.
EXT2 монтируется с выбранного раздела; чужой раздел (f2fs/ext4) **не
форматируется** — при отсутствии EXT2-магии монтирование просто не
происходит.

Проверка в QEMU:

```bash
# 16 MiB EXT2 в GPT-разделе rootfs
mke2fs -q -t ext2 -b 4096 -F part.img
sgdisk -n 1:2048:34815 -c 1:rootfs disk.img
dd if=part.img of=disk.img bs=512 seek=2048 conv=notrunc
qemu-system-aarch64 ... -drive if=none,file=disk.img,format=raw,id=hd0 \
  -device virtio-blk-device,drive=hd0 -append 'root=PARTLABEL=rootfs'
```

Ожидаемо: `block: rootfs partition 1 'rootfs' ...`,
`ext2: mounted ...`, файлы из раздела видны в shell.

## Загрузочный образ SM6375

```bash
make unpack-boot STOCK_BOOT=stock-boot.img
make bootimg STOCK_BOOT=stock-boot.img
```

`make bootimg` пересобирает ядро с `LOAD_BASE=0x80080000`, упаковывает
`kernel.bin` и `stock-boot/ramdisk` в boot image header v3 и проверяется
обратным `unpack_bootimg.py`. Переменные: `BOOT_OUT`, `BOOT_ARGS`,
`BOOT_OS_VER`, `BOOT_PATCH`.

## CI

`.github/workflows/ci.yml` выполняет:

* `cargo clippy --release -- -D warnings`;
* `make build` и `make bootimg` с пустым ramdisk + проверку заголовка;
* загрузку в QEMU EL1 и EL2, проверку `EL0 selftest PASSED`, отсутствия
  `selftest FAILED` и `KERNEL EXCEPTION`.

## Ручные проверки на железе

1. UART: 115200 8N1, TX/RX/GND; в логе должно быть `UART RX ready`.
2. Watchdog: устройство не должно ребутаться после `entering scheduler`;
   ожидаемо `watchdog: APPS @ 0xf410000 disabled` (или `kept alive by kicks`).
3. SMP: `SMP: 7 secondary CPUs online` и `threads ran on more than one CPU`.
4. Память: `MMU enabled, PMM: ...`, отсутствие `KERNEL EXCEPTION` на MMU.
5. Интерактивно: `help`, `ls`, `write`, `cat`, `rm`, `exit`.

## Отладка

* Нет вывода UART: проверить `LOAD_BASE`, `status` UART в DTB, распиновку.
* Ребут: watchdog, неверный `LOAD_BASE`, потеря reserved-memory.
* Паника на MMU: карта RAM/reserved-memory, лимиты `PMM_MAX_RANGES`/`FDT_MAX_REGIONS`.
* Висит после `entering scheduler`: таймер/GIC (DTB `arm,gic-v3`,
  `arm,armv8-timer`), `CNTFRQ_EL0`.
