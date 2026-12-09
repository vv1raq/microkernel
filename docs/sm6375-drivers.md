# SM6375 drivers: status

The table reflects what is already in the kernel after bring-up. "Probe" means
that the controller was found in the FDT, MMIO was mapped, the identifiers/version
were read and the resources were registered; a full stack is marked separately.

## Platform infrastructure

| Block | Module | Status |
|---|---|---|
| Clock GCC/DISPCC/GPUCC | `qcom/clock.rs` | probe + generic branch gate |
| Reset | `qcom/reset.rs` | probe + assert/deassert |
| Regulators | `qcom/regulator.rs` | FDT registry, software enable |
| Pinctrl/GPIO | `qcom/pinctrl.rs` | probe + raw MMIO |
| IPCC mailbox | `qcom/mailbox.rs` | probe + raw send/recv |
| GPI DMA | `qcom/dma.rs` | probe |
| PHY (UFS/USB/DSI) | `qcom/phy.rs` | probe + power_on/off |
| NVMEM qfprom | `qcom/nvmem.rs` | probe + fuse read |
| SMMU/IOMMU | `qcom/iommu.rs` | SMMUv2 core: ID0-ID2 feature decode, multiple SMMU instances, SMR/S2CR, all context banks, 32..48-bit 3/4-level LPAE stage-1 and stage-2 (4K/2M/1G mappings, block/table splitting), Normal/Device/read-only permissions, IOVA scan, TLB maintenance (ASID/IOVA/IPA/VMID), ATS1PR address translation, per-context and global fault IRQs with stall/resume, `qcom,actlr` SID-range hints, sACR cache-lock quirk, power control, domain API, DSI command buffer mapping; secure context banks are programmed only from secure EL3 |
| Remoteproc regions | `qcom/remoteproc.rs` | reserved-memory ADSP/CDSP/MPSS/WCN |
| SPMI/PMIC | `qcom/spmi.rs` | arbiter + PMIC nodes |
| GENI I2C/SPI | `qcom/geni_bus.rs` | probe |
| Touchscreen | `input/touch.rs` | Goodix GT9896: GENI I2C FIFO, reset/AVDD/DVDD GPIO, 0x824E reports, `SYS_INPUT_READ` queue |

## Devices

| Device | Module | Status |
|---|---|---|
| UART GENI | `drivers/uart/geni.rs` | TX/RX/IRQ |
| Watchdog APPS | `drivers/watchdog/qcom.rs` | disable + feed |
| UFS HCI/PHY/UTP/SCSI | `drivers/ufs` | QMP v4 Yupik PHY tables (provenance for SM6375 not verified), GCC branch clocks/GDSC/reset, spec-order bring-up (HCE reset, DME_LINKSTARTUP, UTRL/UTMRL, NOP OUT, Query fDeviceInit), SCSI INQUIRY/READ CAPACITY/READ/WRITE/SYNCHRONIZE CACHE with UNIT ATTENTION retry, cache maintenance around DMA, ICE capability probe, EXT2 block backend. **Read-only by default** (`config::BOOT_UFS_WRITE`); not yet run on hardware |
| GPT/rootfs | `drivers/block`, `tools/mkrootfs.sh` | `root=PARTLABEL=rootfs` selection, safe EXT2 mount without formatting a foreign partition, `make rootfs` image build |
| Display MDSS/DSI/panel | `qcom/display.rs`, `qcom/dsi.rs` | dispcc branches/GDSC/reset, panel AVDD, panel timing/info and on/off sequences, DSI v2.4 host + PHY v3.0 registration, MIPI packet builder, embedded command DMA over the SMMU-mapped buffer with FIFO fallback, DCS read; PHY/PLL re-init and SDE modeset remain |
| USB DWC3 | `qcom/usb.rs` | probe + PHY; no gadget/host |
| TSENS | `qcom/thermal.rs` | probe |
| EPSS cpufreq | `qcom/cpufreq.rs` | probe |
| MPM/PDC idle | `qcom/idle.rs` | probe |
| Wi-Fi ICNSS | `qcom/wifi.rs` | probe + WCN region |
| Audio LPASS | `qcom/audio.rs` | probe + ADSP region |
| Camera CCI/CSI/TFE | `qcom/camera.rs` | probe |
| GPU KGSL | `qcom/gpu.rs` | probe |
| Modem MSS/IPA | `qcom/modem.rs` | probe + MPSS region |
| SDHCI | `qcom/mmc.rs` | probe, CAP/VERSION |
| Crypto/RNG | `qcom/crypto.rs` | probe + raw RNG registers |
| Sensors | `qcom/sensors.rs` | FDT registry |

## What is still needed for real hardware

1. **Verify UFS on hardware** (the transport in `drivers/ufs/utp.rs` was
   rewritten to follow `ufshcd.c`; Qualcomm-specific steps from `ufs-qcom.c`
   are *not* implemented yet: `REG_UFS_SYS1CLK_1US`/timer config, QUniPro
   select, lane symbol clocks after PHY init, HS gear change; check the
   register offsets against the source before adding them). Writes stay off
   until a disposable `rootfs` partition exists (`config::BOOT_UFS_WRITE`).
   Also check the UFS PHY node `compatible` in the booted DTB: the table in
   `veux-addresses.md` shows it empty, and the driver only binds
   `qcom,ufs-phy-qmp-v4-yupik`, `qcom,ufs-phy-qmp-v4` and `qcom,ufs-phy`. Use
   `config::BOOT_UFS_PHY_CAL = false` to try the bootloader's PHY state.
   Original note: the PHY/UIC follow the stock sequences, but the
   real link startup/PHY PCS_READY must be checked; after that the EXT2 rootfs
   mounts as an ordinary block device. ICE is detected, but key programming/TZ
   integration is still required for encrypted partitions.
2. **Verify the Goodix GT9896 on hardware**: the I2C FIFO, reset/power and reports
   are implemented; the firmware/config is usually already loaded by the
   bootloader, otherwise a Goodix firmware update is needed. For sensors/PMIC —
   GPI DMA and real SPMI/RPMh transactions.
3. **SPMI/RPMh transactions** — real regulators and PON.
4. **MDSS clocks/regulators/SMMU + panel init** — display. Power/clock/
   GDSC/reset, panel AVDD, panel on/off-sequence parsing and a standalone
   SMMUv2/qsmmu-v500 core (stage-1/2, 32..48-bit, ATS, fault IRQs, multiple
   instances) with DSI command-buffer mapping are implemented. Secure SMMU
   contexts can only be programmed from secure EL3/TZ, not from non-secure
   EL1. DSI command transport is implemented: it builds MSM MIPI packets,
   uses the SMMU-mapped command buffer for embedded DMA (FIFO fallback), and
   can send the parsed on/off sequences or a DCS 0x0A read behind
   `config::BOOT_DSI_PANEL_SEQUENCE` / `BOOT_DSI_READ_POWER`. The PHY v3.0
   and 10nm PLL are still left as the bootloader programmed them; full
   PLL/timing re-init, SDE pipe and backlight DCS remain.
5. **DWC3 gadget/host + xHCI/UDC** — USB.
6. **Remoteproc firmware loading + GLINK/SMD** — Wi-Fi, audio, modem.
7. **Interconnect path votes** — DMA and performance; SMMU mapping, ATS and
   fault handling themselves are implemented (the LPAE walker has a software
   selftest that runs on QEMU).

All blocks already find their FDT nodes and resources, so the next step is to
hook transport code up to them without rewriting the discovery.
