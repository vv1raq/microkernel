TARGET   := aarch64-unknown-none-softfloat
ELF      := target/$(TARGET)/release/kernel
BIN      := kernel.bin
OBJCOPY  ?= $(shell find $$(rustc --print sysroot) -name llvm-objcopy 2>/dev/null | head -n1)
QEMU     ?= qemu-system-aarch64
QEMU_COMMON := -cpu cortex-a72 -smp 8 -m 512M -kernel $(BIN)

# --- Android boot image (SM6375/veux) ---
PYTHON       ?= python3
MKBOOTIMG    := tools/mkbootimg/mkbootimg.py
UNPACK_BOOT  := tools/mkbootimg/unpack_bootimg.py
# The arm64 Linux kernel Image is loaded at 0x80000000 with text_offset 0x80000.
SM6375_LOAD_BASE ?= 0x80080000
STOCK_BOOT   ?= stock-boot.img
BOOT_OUT     ?= boot-sm6375.img
BOOT_HEADER  ?= 3
BOOT_OS_VER  ?= 11.0.0
BOOT_PATCH   ?= 2024-12
STOCK_DIR    ?= stock-boot
RAMDISK      ?= $(STOCK_DIR)/ramdisk
BOOT_ARGS    ?=
FEATURES     ?=

# --- QEMU disk (virtio-mmio) ---
QEMU_DISK    ?= disk.img
QEMU_DISK_SZ ?= 16M

# --- EXT2 rootfs image ---
ROOTFS_DIR    ?= rootfs
ROOTFS_IMG    ?= rootfs.img
ROOTFS_PART   ?= rootfs-part.img
ROOTFS_MIB    ?= 256

ifdef LOAD_BASE
export LOAD_BASE
endif

.PHONY: build run run-el2 clean bootimg unpack-boot disk clean-disk rootfs clean-rootfs diagimg safeimg diagsafeimg verboseimg diagverboseimg fbtestimg fbfillimg fbprobeimg fbhaltimg fbalphaimg fbcompareimg fbspanimg

build:
	cargo build --release $(if $(FEATURES),--features $(FEATURES),)
	$(OBJCOPY) -O binary $(ELF) $(BIN)

run: build
	$(QEMU) -machine virt,gic-version=3 $(QEMU_COMMON) -nographic

# virtio-mmio disk: handy for testing the block layer and a simple FS.
run-disk: build disk
	$(QEMU) -machine virt,gic-version=3 $(QEMU_COMMON) \
		-drive if=none,file=$(QEMU_DISK),format=raw,id=hd0 \
		-device virtio-blk-device,drive=hd0 -nographic

run-el2: build
	$(QEMU) -machine virt,gic-version=3,virtualization=on $(QEMU_COMMON) -nographic

# Unpack the stock boot.img (the ramdisk is needed for repacking).
unpack-boot: $(STOCK_BOOT)
	$(PYTHON) $(UNPACK_BOOT) --boot_img $(STOCK_BOOT) --out $(STOCK_DIR)

# Pack kernel.bin into boot.img with a v3 header.
# The build is done by a separate make with LOAD_BASE so the QEMU image is not changed.
bootimg:
	$(MAKE) build LOAD_BASE=$(SM6375_LOAD_BASE)
	@if [ ! -f "$(RAMDISK)" ]; then \
		echo "bootimg: no ramdisk at $(RAMDISK)."; \
		echo "First run: make unpack-boot STOCK_BOOT=stock-boot.img"; \
		exit 1; \
	fi
	$(PYTHON) $(MKBOOTIMG) --header_version $(BOOT_HEADER) \
		--kernel $(BIN) --ramdisk $(RAMDISK) \
		$(if $(BOOT_ARGS),--cmdline "$(BOOT_ARGS)",) \
		--os_version $(BOOT_OS_VER) --os_patch_level $(BOOT_PATCH) \
		--out $(BOOT_OUT)
	@echo "bootimg: $(BOOT_OUT) ready (header v$(BOOT_HEADER), LOAD_BASE=$(SM6375_LOAD_BASE))"

# Diagnostic images for a device without UART.
diagimg:
	$(MAKE) bootimg FEATURES=diag-marker BOOT_OUT=boot-diag.img

safeimg:
	$(MAKE) bootimg FEATURES=safe-mode BOOT_OUT=boot-safe.img

diagsafeimg:
	$(MAKE) bootimg FEATURES=diag-marker,safe-mode BOOT_OUT=boot-diag-safe.img

verboseimg:
	$(MAKE) bootimg FEATURES=verbose-probes BOOT_OUT=boot-verbose.img

diagverboseimg:
	$(MAKE) bootimg FEATURES=diag-marker,verbose-probes BOOT_OUT=boot-diag-verbose.img

fbtestimg:
	$(MAKE) bootimg FEATURES=fb-test BOOT_OUT=boot-fbtest.img

fbfillimg:
	$(MAKE) bootimg FEATURES=fb-fill BOOT_OUT=boot-fbfill.img

# Print the live SDE SSPP registers (base/stride/format) on screen and halt.
fbprobeimg:
	$(MAKE) bootimg FEATURES=fb-probe BOOT_OUT=boot-fbprobe.img

# Stop right after fbcon init (no probes/selftests/shell).
fbhaltimg:
	$(MAKE) bootimg FEATURES=fb-halt BOOT_OUT=boot-fbhalt.img

# Four bands, one byte = 0xFF each: the solid black band is the alpha byte.
fbalphaimg:
	$(MAKE) bootimg FEATURES=fb-alpha BOOT_OUT=boot-fbalpha.img

# Same bands drawn before and after mm::init on the proven splash base.
fbcompareimg:
	$(MAKE) bootimg FEATURES=fb-compare BOOT_OUT=boot-fbcmp.img

# Full-screen post-MMU fill, depth bands and a PMM-overlap guard.
fbspanimg:
	$(MAKE) bootimg FEATURES=fb-span BOOT_OUT=boot-fbspan.img

# Build a GPT image with an EXT2 partition named rootfs.
rootfs:
	sh tools/mkrootfs.sh $(ROOTFS_DIR) $(ROOTFS_IMG) $(ROOTFS_PART) $(ROOTFS_MIB)

clean-rootfs:
	rm -f $(ROOTFS_IMG) $(ROOTFS_PART)

disk:
	@if [ ! -f "$(QEMU_DISK)" ]; then \
		$(PYTHON) -c "import sys; open(sys.argv[1],'wb').truncate(int(sys.argv[2]))" \
			$(QEMU_DISK) $$(( $(QEMU_DISK_SZ) )); \
	fi

clean-disk:
	rm -f $(QEMU_DISK)

clean:
	cargo clean
	rm -f $(BIN)
