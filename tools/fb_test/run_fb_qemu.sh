#!/bin/bash
# Boot the kernel on QEMU with a synthetic `simple-framebuffer`, run the EL0
# demo, dump the carveout through the HMP monitor and validate the pixels.
#
#   tools/fb_test/run_fb_qemu.sh [format|all]
#
# Requires qemu-system-aarch64, dtc, llvm-objcopy and python3.
set -u
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT" || exit 1

if [ "${1:-}" = "all" ]; then
    FORMATS="a8r8g8b8 x8r8g8b8 a8b8g8r8 x8b8g8r8 r5g6b5 x1r5g5b5 a1r5g5b5 r8g8b8"
else
    FORMATS="${1:-a8r8g8b8}"
fi

cargo build --release >/tmp/build.log 2>&1 || { cat /tmp/build.log; exit 1; }
llvm-objcopy -O binary target/aarch64-unknown-none-softfloat/release/kernel kernel.bin

# Base DTB from QEMU, kept pristine so every format starts from the same tree.
qemu-system-aarch64 -machine virt,gic-version=3,dumpdtb=/tmp/virt.dtb \
    -cpu cortex-a72 -m 512M -smp 8 >/dev/null 2>&1
dtc -I dtb -O dts -o /tmp/virt-base.dts /tmp/virt.dtb 2>/dev/null

overall=0
for fmt in $FORMATS; do
    cp /tmp/virt-base.dts /tmp/virt.dts
    python3 tools/fb_test/patch_dts.py "$fmt" || { overall=1; continue; }
    dtc -I dts -O dtb -o /tmp/virt-fb.dtb /tmp/virt.dts 2>/dev/null

    rm -f /tmp/qmon /tmp/fb.raw /tmp/serial-fb.log
    qemu-system-aarch64 -machine virt,gic-version=3 -cpu cortex-a72 -smp 8 -m 512M \
        -kernel kernel.bin -dtb /tmp/virt-fb.dtb -nographic \
        -monitor unix:/tmp/qmon,server,nowait >/tmp/serial-fb.log 2>&1 &
    QPID=$!

    started=0
    for _ in $(seq 1 300); do
        if grep -q "fb-demo: drawing" /tmp/serial-fb.log 2>/dev/null; then
            started=1
            break
        fi
        kill -0 "$QPID" 2>/dev/null || break
        sleep 0.1
    done

    if [ "$started" != 1 ]; then
        echo "FAIL: demo did not start for $fmt"
        grep -n -E "fb-demo|FAIL|panic|EXCEPTION|simple-framebuffer" /tmp/serial-fb.log | tail -n 20 || true
        kill "$QPID" 2>/dev/null || true
        wait "$QPID" 2>/dev/null || true
        overall=1
        continue
    fi

    # Dump while the animation is still running, before any later console text
    # can touch the framebuffer.
    sleep 0.2
    python3 tools/fb_test/mon_save.py || true
    kill "$QPID" 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true

    grep -n -E "fb-demo|EL0 selftest" /tmp/serial-fb.log | tail -n 4 || true
    python3 tools/fb_test/analyze_fb.py || overall=1
done

if [ "$overall" = 0 ]; then
    echo "ALL FRAMEBUFFER FORMATS PASSED"
fi
exit "$overall"
