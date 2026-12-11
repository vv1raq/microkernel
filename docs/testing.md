# Testing

## Local build and QEMU

```bash
make build
make run        # EL1, QEMU virt, 8 CPU, 512 MiB
make run-el2    # EL2 (virtualization=on)
```

At startup the kernel prints the version, the memory map, the drivers, and runs
the built-in self-tests:

* `mm`: PMM/refcount/double-free, >4 GiB, MMU permissions, demand paging,
  mprotect, quotas;
* `sched`: timer, SMP, priorities, block/wake, per-CPU ticks;
* `cap`: objects, rights, transfer/mint/revoke, port, notification;
* `syscall`: shm, futex, VFS, processes/threads;
* `EL0`: real user programs, page fault, signals.

A successful run ends with the lines `... selftest PASSED`. Any
`selftest FAILED`, `KERNEL EXCEPTION`, or `panic` is an error.

## Disk and filesystem

```bash
make run-disk QEMU_DISK=disk.img QEMU_DISK_SZ=16M
```

The first run formats EXT2; a subsequent run mounts the existing filesystem.
Compatibility is verified on the host:
`e2fsck -fn disk.img` and `debugfs -R 'ls -l /' disk.img`.
You can mount an image created by `mke2fs -t ext2` (including a 1 KiB
block size).
`make run-disk` creates an empty image if necessary. Check via the shell:

```
write hello.txt hello world
cat hello.txt
ls
rm hello.txt
```

> When input is fed through a pipe, QEMU delivers the line as a whole; the
> PL011 FIFO may overflow. For a reproducible test, send characters with a
> delay of ~50–100 ms (interactive keyboard input works normally).

## Framebuffer console

Testing without a real screen — via a RAM buffer:

```bash
qemu-system-aarch64 -machine virt,gic-version=3 -cpu cortex-a72 -smp 8 \
  -m 512M -kernel kernel.bin -nographic \
  -append 'fbcon=320x200-32@0x50000000'
```

`fbcon: screen output enabled` should appear in the log. On veux the kernel
automatically uses `splash_region` from the DTB. If the image is offset,
set the stride in bootargs: `fbcon=1080x2400-32@0x85200000,4352`.

## EL0 framebuffer driver

`ulib/fb_demo.rs` is a self-contained `#![no_std]` EL0 driver and demo, built
by `build.rs` and launched from the EL0 self-test. Without a framebuffer it
takes the `-ENODEV` path and exits 0 (so a headless boot is not an error); with
one it draws into a cached shadow buffer and presents through `fb_map`.

The full path is validated on QEMU with a synthetic DTB that adds a
`simple-framebuffer` (320×200, deliberately padded stride) over a reserved RAM
carveout:

```bash
tools/fb_test/run_fb_qemu.sh all        # all eight formats
tools/fb_test/run_fb_qemu.sh r5g6b5     # one format
```

For each format it boots the kernel, dumps the carveout through the QEMU
monitor, and checks channel order (corner squares), geometry, the last visible
rows (stride handling), the zero padding between rows and the moving indicator.
Expected final line: `ALL FRAMEBUFFER FORMATS PASSED`. Requires
`qemu-system-aarch64`, `dtc`, `llvm-objcopy` and `python3`.

`tools/fb_test/run_headless.sh` boots the same kernel without a framebuffer and
verifies that the demo takes the `-ENODEV` path and the EL0 self-test passes.

## Rootfs image for the device

```bash
make rootfs            # rootfs/ -> rootfs.img (GPT) + rootfs-part.img (EXT2)
make rootfs ROOTFS_MIB=512 ROOTFS_DIR=rootfs
```

`rootfs.img` is a GPT disk with one partition named `rootfs`; `rootfs-part.img`
is the raw EXT2 partition. For a phone, write the partition image to a
dedicated `rootfs` partition with TWRP/`dd` after repartitioning, or adapt the
GPT layout to your storage. The kernel selects it with `root=PARTLABEL=rootfs`.

## Rootfs on GPT/EXT2

The kernel parses the GPT and selects the partition by bootarg:

```
root=PARTLABEL=rootfs
```

If there is no bootarg, it looks for `rootfs`, then `linux`, then `userdata`.
EXT2 is mounted from the selected partition; a foreign partition (f2fs/ext4) is
**not formatted** — if the EXT2 magic is absent, the mount simply does not
happen.

Check in QEMU:

```bash
# 16 MiB EXT2 in the GPT partition rootfs
mke2fs -q -t ext2 -b 4096 -F part.img
sgdisk -n 1:2048:34815 -c 1:rootfs disk.img
dd if=part.img of=disk.img bs=512 seek=2048 conv=notrunc
qemu-system-aarch64 ... -drive if=none,file=disk.img,format=raw,id=hd0 \
  -device virtio-blk-device,drive=hd0 -append 'root=PARTLABEL=rootfs'
```

The EXT2 self-test also creates `/d1/d2/file`, checks `readdir_path`, removes
the tree with `unlink`/`rmdir`, and (on a disk larger than 8 MiB) performs a
sparse write at 4.5 MiB to exercise double-indirect blocks.

Expected: `block: rootfs partition 1 'rootfs' ...`,
`ext2: mounted ...`, and the files from the partition are visible in the shell.

## SM6375 boot image

```bash
make unpack-boot STOCK_BOOT=stock-boot.img
make bootimg STOCK_BOOT=stock-boot.img
```

`make bootimg` rebuilds the kernel with `LOAD_BASE=0x80080000`, packs
`kernel.bin` and `stock-boot/ramdisk` into a boot image header v3, and verifies
it with the reverse `unpack_bootimg.py`. Variables: `BOOT_OUT`, `BOOT_ARGS`,
`BOOT_OS_VER`, `BOOT_PATCH`.

## CI

`.github/workflows/ci.yml` performs:

* `cargo clippy --release -- -D warnings`;
* `make build` and `make bootimg` with an empty ramdisk + header verification;
* booting in QEMU EL1 and EL2, checking for `EL0 selftest PASSED` and the
  absence of `selftest FAILED` and `KERNEL EXCEPTION`.

## Manual checks on hardware

1. UART: 115200 8N1, TX/RX/GND; the log should contain `UART RX ready`.
2. Watchdog: the device must not reboot after `entering scheduler`;
   expect `watchdog: APPS @ 0xf410000 disabled` (or `kept alive by kicks`).
3. SMP: `SMP: 7 secondary CPUs online` and `threads ran on more than one CPU`.
4. Memory: `MMU enabled, PMM: ...`, no `KERNEL EXCEPTION` on the MMU.
5. Interactively: `help`, `ls`, `write`, `cat`, `rm`, `exit`.

## Debugging

* No UART output: check `LOAD_BASE`, the UART `status` in the DTB, the pinout.
* Reboot: watchdog, wrong `LOAD_BASE`, lost reserved-memory.
* Panic on the MMU: RAM/reserved-memory map, `PMM_MAX_RANGES`/`FDT_MAX_REGIONS`
  limits.
* Hangs after `entering scheduler`: timer/GIC (DTB `arm,gic-v3`,
  `arm,armv8-timer`), `CNTFRQ_EL0`.
