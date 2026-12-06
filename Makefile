TARGET   := aarch64-unknown-none-softfloat
ELF      := target/$(TARGET)/release/kernel
BIN      := kernel.bin
OBJCOPY  ?= $(shell find $$(rustc --print sysroot) -name llvm-objcopy 2>/dev/null | head -n1)
QEMU     ?= qemu-system-aarch64
QEMU_COMMON := -cpu cortex-a72 -smp 8 -m 512M -kernel $(BIN)

ifdef LOAD_BASE
export LOAD_BASE
endif

.PHONY: build run run-el2 clean

build:
	cargo build --release
	$(OBJCOPY) -O binary $(ELF) $(BIN)

run: build
	$(QEMU) -machine virt,gic-version=3 $(QEMU_COMMON) -nographic

run-el2: build
	$(QEMU) -machine virt,gic-version=3,virtualization=on $(QEMU_COMMON) -nographic

clean:
	cargo clean
	rm -f $(BIN)

# Позже: initramfs, run-gui, run-dtb, bootimg, bootimg-qemu, clean-disk, тестовый диск.
