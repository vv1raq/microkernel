# Драйверы SM6375: состояние

Таблица отражает, что уже есть в ядре после bring-up. «Probe» означает, что
контроллер найден в FDT, MMIO замаплен, прочитаны идентификаторы/версия и
зарегистрированы ресурсы; полноценный стек помечен отдельно.

## Платформенная инфраструктура

| Блок | Модуль | Состояние |
|---|---|---|
| Clock GCC/DISPCC/GPUCC | `qcom/clock.rs` | probe + generic branch gate |
| Reset | `qcom/reset.rs` | probe + assert/deassert |
| Regulators | `qcom/regulator.rs` | FDT-реестр, software enable |
| Pinctrl/GPIO | `qcom/pinctrl.rs` | probe + raw MMIO |
| IPCC mailbox | `qcom/mailbox.rs` | probe + raw send/recv |
| GPI DMA | `qcom/dma.rs` | probe |
| PHY (UFS/USB/DSI) | `qcom/phy.rs` | probe + power_on/off |
| NVMEM qfprom | `qcom/nvmem.rs` | probe + fuse read |
| SMMU/IOMMU | `qcom/iommu.rs` | probe IDR0/IDR1 |
| Remoteproc regions | `qcom/remoteproc.rs` | reserved-memory ADSP/CDSP/MPSS/WCN |
| SPMI/PMIC | `qcom/spmi.rs` | arbiter + PMIC nodes |
| GENI I2C/SPI | `qcom/geni_bus.rs` | probe |
| Touchscreen | `input/touch.rs` | Goodix GT9896: GENI I2C FIFO, reset/AVDD/DVDD GPIO, отчёты 0x824E, очередь `SYS_INPUT_READ` |

## Устройства

| Устройство | Модуль | Состояние |
|---|---|---|
| UART GENI | `drivers/uart/geni.rs` | TX/RX/IRQ |
| Watchdog APPS | `drivers/watchdog/qcom.rs` | disable + feed |
| UFS HCI/PHY/UTP/SCSI | `drivers/ufs` | QMP v4 Yupik PHY, UIC link startup, UTRL/UTRD, SCSI INQUIRY/READ CAPACITY/READ/WRITE, block backend для EXT2 |
| GPT/rootfs | `drivers/block` | выбор `root=PARTLABEL=rootfs`, безопасное монтирование EXT2 без форматирования чужого раздела |
| Display MDSS/DSI/panel | `qcom/display.rs` | probe + simplefb (если есть) |
| USB DWC3 | `qcom/usb.rs` | probe + PHY; нет gadget/host |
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
| Sensors | `qcom/sensors.rs` | FDT-реестр |

## Что ещё нужно для реального устройства

1. **Проверить UFS на железе**: PHY/UIC прошли по stock-последовательностям, но
   нужен реальный link startup; затем EXT2-rootfs уже монтируется как обычный
   block device. При необходимости — ICE/crypto.
2. **Проверить Goodix GT9896 на железе**: I2C FIFO, reset/питание и отчёты
   реализованы; firmware/config обычно уже загружены загрузчиком, иначе нужен
   Goodix firmware update. Для датчиков/PMIC — GPI DMA и реальные SPMI/RPMh
   транзакции.
3. **SPMI/RPMh транзакции** — реальные регуляторы и PON.
4. **MDSS clocks/regulators/SMMU + panel init** — дисплей.
5. **DWC3 gadget/host + xHCI/UDC** — USB.
6. **Remoteproc firmware loading + GLINK/SMD** — Wi-Fi, audio, modem.
7. **SMMU mapping и interconnect** — DMA и производительность.

Все блоки уже находят свои FDT-узлы и ресурсы, поэтому следующий шаг —
подключать к ним transport-код, не переписывая обнаружение.
