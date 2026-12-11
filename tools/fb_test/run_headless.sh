#!/bin/bash
# Headless boot check: no DTB framebuffer, so the EL0 demo must take -ENODEV.
set -u
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT" || exit 1
cargo build --release >/tmp/build.log 2>&1 || { cat /tmp/build.log; exit 1; }
llvm-objcopy -O binary target/aarch64-unknown-none-softfloat/release/kernel kernel.bin
timeout 90 qemu-system-aarch64 -machine virt,gic-version=3 -cpu cortex-a72 -smp 8 \
    -m 512M -kernel kernel.bin -nographic >/tmp/serial-headless.log 2>&1 || true

fail=0
grep -q "fb-demo: no simple-framebuffer registered (ENODEV)" /tmp/serial-headless.log || {
    echo "FAIL: demo did not report ENODEV"; fail=1; }
grep -q "EL0 framebuffer demo exited with code 0" /tmp/serial-headless.log || {
    echo "FAIL: demo did not exit 0"; fail=1; }
grep -q "EL0 selftest PASSED" /tmp/serial-headless.log || {
    echo "FAIL: EL0 selftest did not pass"; fail=1; }
grep -q -E "selftest FAILED|KERNEL EXCEPTION|panic" /tmp/serial-headless.log && {
    echo "FAIL: kernel reported an error"; fail=1; }

if [ "$fail" = 0 ]; then echo "HEADLESS ENODEV PASS"; fi
exit "$fail"
