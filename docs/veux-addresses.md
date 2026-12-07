# veux Addresses (POCO X4 Pro 5G, SM6375)

Source: fastboot ROM `veux_global_images_OS1.0.12.0.TKCMIXM_13.0`
(Android 13, `V816.0.12.0.TKCMIXM`), files `images/boot.img`,
`images/vendor_boot.img`, `images/dtbo.img`. The DTB was extracted from
`vendor_boot.img` (offset 1503232) and parsed with `tools/fdtdump`
(455 `reg` entries).

## Platform

| Item | Address / value | Source |
|---|---|---|
| RAM base | `0x8000_0000` | reserved-memory, mainline `sm6375.dtsi` |
| RAM size | filled in by ABL at boot | `/memory` in the DTB: `reg = <0 0>` |
| Kernel entry address | `0x8008_0000` (adopted) | Linux arm64 Image, `text_offset = 0x80000` |
| GICD | `0x0f20_0000` + `0x1_0000` | `/soc/interrupt-controller@f200000` |
| GICR | `0x0f24_0000` + `0x10_0000` | same place (`reg[1]`, 8 CPU) |
| Generic timer IRQ | INTID 30 (PPI 14, NS physical) | `/soc/timer` (`arm,armv8-timer`) |
| Timer memory | `0x0f42_0000` + `0x1000` | `/soc/timer@f420000` (`arm,armv7-timer-mem`) |
| PSCI | `method = "smc"` | `/soc/psci` (`arm,psci-1.0`) |
| CPU MPIDR | `0x000`, `0x100`, …, `0x700` | `/cpus/cpu@*` |
| **Console UART** | `0x04c8_c000` + `0x4000` | `/soc/qcom,qup_uart@4c8c000` (`qcom,msm-geni-console`, ok) |
| Console confirmation | `earlycon=msm_geni_serial,0x04C8C000`, `console=ttyMSM0,115200n8` | cmdline of `vendor_boot.img` |
| UART1 | `0x04a8_4000` + `0x4000` | `/soc/qcom,qup_uart@4a84000` (`qcom,msm-geni-serial-hs`, ok) |
| QUP0 wrapper | `0x04ac_0000` + `0x2000` | `/soc/qcom,qupv3_0_geni_se@4ac0000` |
| QUP1 wrapper | `0x04cc_0000` + `0x2000` | `/soc/qcom,qupv3_1_geni_se@4cc0000` |
| USB controller | `0x04e0_0000` | cmdline: `androidboot.usbcontroller=4e00000.dwc3` |

## boot.img (header v3)

| Field | Value |
|---|---|
| magic | `ANDROID!` |
| header_version | 3 |
| header_size | 1580 |
| page_size | 4096 |
| kernel offset | `4096` = `align(1580, 4096)` |
| kernel_size | `45480448` |
| ramdisk_size | `22061278` |
| os_version | `0x1600018c` |
| cmdline | empty |

## vendor_boot.img (header v3)

| Field | Value |
|---|---|
| magic | `VNDRBOOT` |
| header_version | 3 |
| page_size | 4096 |
| header_size | 2112 |
| vendor_ramdisk_size | `1495296` |
| dtb_size | `651045` (the first DTB is `324539` bytes, the rest is padding) |
| dtb_addr | `0x1f00_0000` |
| DTB offset in file | `1503232` = `align(2112,4096) + align(1495296,4096)` |
| tags_addr | `0x100` |
| ramdisk_addr | `0x1000000` |

cmdline:

```
console=ttyMSM0,115200n8 earlycon=msm_geni_serial,0x04C8C000
androidboot.hardware=qcom androidboot.console=ttyMSM0 androidboot.memcg=1
lpm_levels.sleep_disabled=1 video=vfb:640x400,bpp=32,memsize=3072000
msm_rtb.filter=0x237 service_locator.enable=1
androidboot.usbcontroller=4e00000.dwc3 swiotlb=0 loop.max_part=7
cgroup.memory=nokmem,nosocket iptable_raw.raw_before_defrag=1
ip6table_raw.raw_before_defrag=1 firmware_class.path=/vendor/firmware
buildvariant=user
```

## Reserved-memory (18 regions)

Ranges excluded from the PMM as `no-map` (the rest are reserved but
remain mapped):

```
[0x80000000, 0x80600000)  no-map
[0x80700000, 0x80800000)  no-map
[0x80880000, 0x80894000)  no-map
[0x80900000, 0x80b00000)  no-map
[0x80b00000, 0x80c00000)  no-map
[0x80c00000, 0x82a00000)  no-map
[0x86500000, 0x86700000)  no-map
[0x86700000, 0x89300000)  no-map
[0x89300000, 0x8b100000)  no-map
[0x8b100000, 0x8b600000)  no-map
[0x8b600000, 0x8b610000)  no-map
[0x8b610000, 0x8b61a000)  no-map
[0x8b61a000, 0x8b61c000)  no-map
[0x8b800000, 0x9b800000)  no-map
[0xc0000000, 0xc5100000)  no-map
[0x85200000, 0x85e00000)
[0x85e00000, 0x85f00000)
[0xd0000000, 0xd0200000)
```

## Full MMIO table from the DTB

All nodes with a `reg` property (455 entries, including disabled ones).
`status` defaults to `okay`.

| Node | compatible | status | base | size |
|---|---|---|---|---|
| `/memory` | `` | okay | `0x0` | `0x0` |
| `/reserved-memory/hyp@80000000` | `` | okay | `0x80000000` | `0x600000` |
| `/reserved-memory/xbl_aop_mem@80700000` | `` | okay | `0x80700000` | `0x100000` |
| `/reserved-memory/reserved_xbl_uefi@80880000` | `` | okay | `0x80880000` | `0x14000` |
| `/reserved-memory/smem@80900000` | `` | okay | `0x80900000` | `0x200000` |
| `/reserved-memory/fw_mem@80b00000` | `` | okay | `0x80b00000` | `0x100000` |
| `/reserved-memory/cdsp_secure_heap_mem@80c00000` | `` | okay | `0x80c00000` | `0x1e00000` |
| `/reserved-memory/wlan@86500000` | `` | okay | `0x86500000` | `0x200000` |
| `/reserved-memory/adsp@86700000` | `` | okay | `0x86700000` | `0x2c00000` |
| `/reserved-memory/cdsp@89300000` | `` | okay | `0x89300000` | `0x1e00000` |
| `/reserved-memory/video@8b100000` | `` | okay | `0x8b100000` | `0x500000` |
| `/reserved-memory/ipa_fw@8b600000` | `` | okay | `0x8b600000` | `0x10000` |
| `/reserved-memory/ipa_gsi@8b610000` | `` | okay | `0x8b610000` | `0xa000` |
| `/reserved-memory/gpu_micro_code@8b61a000` | `` | okay | `0x8b61a000` | `0x2000` |
| `/reserved-memory/mpss_wlan@8b800000` | `` | okay | `0x8b800000` | `0x10000000` |
| `/reserved-memory/removed_region@c0000000` | `` | okay | `0xc0000000` | `0x5100000` |
| `/reserved-memory/splash_region@0x85200000` | `` | okay | `0x85200000` | `0xc00000` |
| `/reserved-memory/dfps_data_region@85e00000` | `` | okay | `0x85e00000` | `0x100000` |
| `/reserved-memory/ramoops@0xd0000000` | `ramoops` | okay | `0xd0000000` | `0x200000` |
| `/cpus/cpu@0` | `qcom,kryo` | okay | `0x0` | `0x0` |
| `/cpus/cpu@100` | `qcom,kryo` | okay | `0x100` | `0x0` |
| `/cpus/cpu@200` | `qcom,kryo` | okay | `0x200` | `0x0` |
| `/cpus/cpu@300` | `qcom,kryo` | okay | `0x300` | `0x0` |
| `/cpus/cpu@400` | `qcom,kryo` | okay | `0x400` | `0x0` |
| `/cpus/cpu@500` | `qcom,kryo` | okay | `0x500` | `0x0` |
| `/cpus/cpu@600` | `qcom,kryo` | okay | `0x600` | `0x0` |
| `/cpus/cpu@700` | `qcom,kryo` | okay | `0x700` | `0x0` |
| `/soc/slim@a5c0000` | `qcom,slim-ngd` | ok | `0xa5c0000` | `0x2c000` |
| `/soc/slim@a5c0000` | `qcom,slim-ngd` | ok | `0xa584000` | `0x20000` |
| `/soc/slim@a5c0000` | `qcom,slim-ngd` | ok | `0xa66e000` | `0x2000` |
| `/soc/interrupt-controller@f200000` | `arm,gic-v3` | okay | `0xf200000` | `0x10000` |
| `/soc/interrupt-controller@f200000` | `arm,gic-v3` | okay | `0xf240000` | `0x100000` |
| `/soc/qcom,spmi@1c40000` | `qcom,spmi-pmic-arb` | okay | `0x1c40000` | `0x1100` |
| `/soc/qcom,spmi@1c40000` | `qcom,spmi-pmic-arb` | okay | `0x1e00000` | `0x2000000` |
| `/soc/qcom,spmi@1c40000` | `qcom,spmi-pmic-arb` | okay | `0x3e00000` | `0x100000` |
| `/soc/qcom,spmi@1c40000` | `qcom,spmi-pmic-arb` | okay | `0x3f00000` | `0xa0000` |
| `/soc/qcom,spmi@1c40000` | `qcom,spmi-pmic-arb` | okay | `0x1c0a000` | `0x26000` |
| `/soc/timer@f420000` | `arm,armv7-timer-mem` | okay | `0xf420000` | `0x1000` |
| `/soc/timer@f420000/frame@f421000` | `` | okay | `0xf421000` | `0x1000` |
| `/soc/timer@f420000/frame@f421000` | `` | okay | `0xf422000` | `0x1000` |
| `/soc/timer@f420000/frame@f423000` | `` | disabled | `0xf243000` | `0x1000` |
| `/soc/timer@f420000/frame@f425000` | `` | disabled | `0xf425000` | `0x1000` |
| `/soc/timer@f420000/frame@f427000` | `` | disabled | `0xf427000` | `0x1000` |
| `/soc/timer@f420000/frame@f429000` | `` | disabled | `0xf429000` | `0x1000` |
| `/soc/timer@f420000/frame@f42b000` | `` | disabled | `0xf42b000` | `0x1000` |
| `/soc/timer@f420000/frame@f42d000` | `` | disabled | `0xf42d000` | `0x1000` |
| `/soc/qcom,msm-imem@c125000` | `qcom,msm-imem` | okay | `0xc125000` | `0x1000` |
| `/soc/qcom,msm-imem@c125000/mem_dump_table@10` | `qcom,msm-imem-mem_dump_table` | okay | `0x10` | `0x8` |
| `/soc/qcom,msm-imem@c125000/restart_reason@65c` | `qcom,msm-imem-restart_reason` | okay | `0x65c` | `0x4` |
| `/soc/qcom,msm-imem@c125000/dload_type@1c` | `qcom,msm-imem-dload-type` | okay | `0x1c` | `0x4` |
| `/soc/qcom,msm-imem@c125000/boot_stats@6b0` | `qcom,msm-imem-boot_stats` | okay | `0x6b0` | `0x20` |
| `/soc/qcom,msm-imem@c125000/kaslr_offset@6d0` | `qcom,msm-imem-kaslr_offset` | okay | `0x6d0` | `0xc` |
| `/soc/qcom,msm-imem@c125000/pil@94c` | `qcom,msm-imem-pil` | okay | `0x94c` | `0xc8` |
| `/soc/qcom,msm-imem@c125000/pil@6dc` | `qcom,msm-imem-pil-disable-timeout` | okay | `0x6dc` | `0x4` |
| `/soc/qcom,msm-imem@c125000/diag_dload@c8` | `qcom,msm-imem-diag-dload` | okay | `0xc8` | `0xc8` |
| `/soc/restart@440b000` | `qcom,pshold` | okay | `0x440b000` | `0x4` |
| `/soc/restart@440b000` | `qcom,pshold` | okay | `0x3d3000` | `0x4` |
| `/soc/qcom,mpm2-sleep-counter@0x4403000` | `qcom,mpm2-sleep-counter` | okay | `0x4403000` | `0x1000` |
| `/soc/qcom,wdt@f410000` | `qcom,msm-watchdog` | okay | `0xf410000` | `0x1000` |
| `/soc/wake-gic` | `qcom,mpm-gic-blair` | okay | `0x45f01b8` | `0x1000` |
| `/soc/wake-gic` | `qcom,mpm-gic-blair` | okay | `0xf40000c` | `0x4` |
| `/soc/qcom,ipcc@208000` | `qcom,ipcc` | okay | `0x208000` | `0x1000` |
| `/soc/interconnect@1880000` | `qcom,holi-system_noc` | okay | `0x1880000` | `0x5f080` |
| `/soc/interconnect@1900000` | `qcom,holi-config_noc` | okay | `0x1900000` | `0x6200` |
| `/soc/interconnect@4480000` | `qcom,holi-bimc` | okay | `0x4480000` | `0x80000` |
| `/soc/l3_cpu@fd90000` | `qcom,holi-cpucp-l3-cpu` | okay | `0xfd90000` | `0x3000` |
| `/soc/snfuse@1b46134` | `qcom,sn-fuse` | okay | `0x1b46134` | `0x4` |
| `/soc/secbootfuse@1b405d8` | `qcom,sec-boot-fuse` | okay | `0x1b405d8` | `0x4` |
| `/soc/cpufeatureid@01b40180` | `qcom,cpu-feature-id` | okay | `0x1b40180` | `0x4` |
| `/soc/jtagmm@9040000` | `qcom,jtagv8-mm` | okay | `0x9040000` | `0x1000` |
| `/soc/jtagmm@9140000` | `qcom,jtagv8-mm` | okay | `0x9140000` | `0x1000` |
| `/soc/jtagmm@9240000` | `qcom,jtagv8-mm` | okay | `0x9240000` | `0x1000` |
| `/soc/jtagmm@9340000` | `qcom,jtagv8-mm` | okay | `0x9340000` | `0x1000` |
| `/soc/jtagmm@9440000` | `qcom,jtagv8-mm` | okay | `0x9440000` | `0x1000` |
| `/soc/jtagmm@9540000` | `qcom,jtagv8-mm` | okay | `0x9540000` | `0x1000` |
| `/soc/jtagmm@9640000` | `qcom,jtagv8-mm` | okay | `0x9640000` | `0x1000` |
| `/soc/jtagmm@9740000` | `qcom,jtagv8-mm` | okay | `0x9740000` | `0x1000` |
| `/soc/clock-controller@1400000` | `qcom,blair-gcc` | okay | `0x1400000` | `0x1f0000` |
| `/soc/clock-controller@5f00000` | `qcom,blair-dispcc` | okay | `0x5f00000` | `0x20000` |
| `/soc/clock-controller@5990000` | `qcom,blair-gpucc` | okay | `0x5990000` | `0x9000` |
| `/soc/syscon@faa0018` | `syscon` | okay | `0xfaa0018` | `0x4` |
| `/soc/syscon@0447d200` | `syscon` | okay | `0x447d200` | `0x100` |
| `/soc/qcom,cpufreq-hw` | `qcom,cpufreq-hw-epss` | okay | `0xfd91000` | `0x1000` |
| `/soc/qcom,cpufreq-hw` | `qcom,cpufreq-hw-epss` | okay | `0xfd92000` | `0x1000` |
| `/soc/qcom,cpufreq-hw-debug@0fd91000` | `qcom,cpufreq-hw-epss-debug` | okay | `0xfd91000` | `0x800` |
| `/soc/qcom,cpu-cpu-ddr-bwmon@4520300` | `qcom,bimc-bwmon4` | okay | `0x4520300` | `0x300` |
| `/soc/qcom,cpu-cpu-ddr-bwmon@4520300` | `qcom,bimc-bwmon4` | okay | `0x4520200` | `0x200` |
| `/soc/qcom,cpu0-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu1-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu2-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu3-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu4-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu5-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu6-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/qcom,cpu7-cpu-l3-lat` | `qcom,devfreq-icc-l3` | okay | `0xfd90100` | `0xa0` |
| `/soc/syscon@340000` | `syscon` | okay | `0x340000` | `0x20000` |
| `/soc/dcc_v2@16db000` | `qcom,dcc-v2` | okay | `0x16db000` | `0x1000` |
| `/soc/dcc_v2@16db000` | `qcom,dcc-v2` | okay | `0x1662000` | `0x2000` |
| `/soc/memory@045f0000` | `qcom,rpm-msg-ram` | okay | `0x45f0000` | `0x7000` |
| `/soc/qcom,venus@5ab0000` | `qcom,pil-tz-generic` | okay | `0x5ab0000` | `0x20000` |
| `/soc/qcom,rmtfs_sharedmem@0` | `qcom,sharedmem-uio` | okay | `0x0` | `0x300000` |
| `/soc/ufsphy_mem@4807000` | `` | disabled | `0x4807000` | `0xddc` |
| `/soc/ufshc@4804000` | `qcom,ufshc` | disabled | `0x4804000` | `0x3000` |
| `/soc/ufshc@4804000` | `qcom,ufshc` | disabled | `0x4808000` | `0x8000` |
| `/soc/ufshc@4804000` | `qcom,ufshc` | disabled | `0x4810000` | `0x9000` |
| `/soc/sdhci@4744000` | `qcom,sdhci-msm-v5` | disabled | `0x4744000` | `0x1000` |
| `/soc/sdhci@4744000` | `qcom,sdhci-msm-v5` | disabled | `0x4745000` | `0x1000` |
| `/soc/sdhci@4744000` | `qcom,sdhci-msm-v5` | disabled | `0x4748000` | `0x8000` |
| `/soc/sdhci@4744000` | `qcom,sdhci-msm-v5` | disabled | `0x4750000` | `0x9000` |
| `/soc/sdhci@4784000` | `qcom,sdhci-msm-v5` | disabled | `0x4784000` | `0x1000` |
| `/soc/qcom,lpass@a400000` | `qcom,pil-tz-generic` | okay | `0xa400000` | `0x100` |
| `/soc/qcom,turing@b000000` | `qcom,pil-tz-generic` | okay | `0xb000000` | `0x100000` |
| `/soc/qcom,mss@06000000` | `qcom,pil-tz-generic` | okay | `0x6000000` | `0x100` |
| `/soc/qcedev@1b20000` | `qcom,qcedev` | okay | `0x1b20000` | `0x20000` |
| `/soc/qcedev@1b20000` | `qcom,qcedev` | okay | `0x1b04000` | `0x24000` |
| `/soc/qcrypto@1b20000` | `qcom,qcrypto` | okay | `0x1b20000` | `0x20000` |
| `/soc/qcrypto@1b20000` | `qcom,qcrypto` | okay | `0x1b04000` | `0x24000` |
| `/soc/qrng@4453000` | `qcom,msm-rng` | okay | `0x4453000` | `0x1000` |
| `/soc/hwkm@4440000` | `qcom,hwkm` | okay | `0x4440000` | `0x9000` |
| `/soc/hwkm@4440000` | `qcom,hwkm` | okay | `0x4810000` | `0x9000` |
| `/soc/tz-log@c125720` | `qcom,tz-log` | okay | `0xc125720` | `0x3000` |
| `/soc/qcom,msm-eud@1628000` | `qcom,msm-eud` | ok | `0x1628000` | `0x2000` |
| `/soc/qcom,msm-eud@1628000` | `qcom,msm-eud` | ok | `0x162a000` | `0x1000` |
| `/soc/qcom,msm-eud@1628000` | `qcom,msm-eud` | ok | `0x3e5018` | `0x4` |
| `/soc/qcom,ipa@0x5800000` | `qcom,ipa` | okay | `0x5800000` | `0x84000` |
| `/soc/qcom,ipa@0x5800000` | `qcom,ipa` | okay | `0x5804000` | `0x23000` |
| `/soc/qfprom@1b40000` | `qcom,qfprom` | okay | `0x1b40000` | `0x7000` |
| `/soc/qfprom@1b40000/gpu_speed_bin@6015` | `` | okay | `0x6015` | `0x1` |
| `/soc/qfprom@1b40000/adsp_variant@1E6` | `` | okay | `0x1e6` | `0x2` |
| `/soc/qfprom@1b40000/feat_conf8@6024` | `` | okay | `0x6024` | `0x4` |
| `/soc/qfprom@1b40000/gpu_gaming_bin@6026` | `` | okay | `0x6026` | `0x1` |
| `/soc/qfprom@1b40000/feat_conf9@6028` | `` | okay | `0x6028` | `0x4` |
| `/soc/cx_ipeak@3ed000` | `qcom,cx-ipeak-v2` | ok | `0x3ed000` | `0xe010` |
| `/soc/qcom,kgsl-3d0@5900000` | `qcom,kgsl-3d0` | ok | `0x5900000` | `0x40000` |
| `/soc/qcom,kgsl-3d0@5900000` | `qcom,kgsl-3d0` | ok | `0x5961000` | `0x800` |
| `/soc/qcom,kgsl-3d0@5900000` | `qcom,kgsl-3d0` | ok | `0x596a000` | `0x30000` |
| `/soc/qcom,kgsl-3d0@5900000` | `qcom,kgsl-3d0` | ok | `0x599e000` | `0x1000` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-mempools/qcom,gpu-mempool@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-mempools/qcom,gpu-mempool@1` | `` | okay | `0x1` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-mempools/qcom,gpu-mempool@2` | `` | okay | `0x2` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-mempools/qcom,gpu-mempool@3` | `` | okay | `0x3` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@1` | `` | okay | `0x1` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@2` | `` | okay | `0x2` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@3` | `` | okay | `0x3` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@4` | `` | okay | `0x4` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@5` | `` | okay | `0x5` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-0/qcom,gpu-pwrlevel@6` | `` | okay | `0x6` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@1` | `` | okay | `0x1` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@2` | `` | okay | `0x2` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@3` | `` | okay | `0x3` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@4` | `` | okay | `0x4` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@5` | `` | okay | `0x5` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-1/qcom,gpu-pwrlevel@6` | `` | okay | `0x6` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-2/qcom,gpu-pwrlevel@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-2/qcom,gpu-pwrlevel@1` | `` | okay | `0x1` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-2/qcom,gpu-pwrlevel@2` | `` | okay | `0x2` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-2/qcom,gpu-pwrlevel@3` | `` | okay | `0x3` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-2/qcom,gpu-pwrlevel@4` | `` | okay | `0x4` | `0x0` |
| `/soc/qcom,kgsl-3d0@5900000/qcom,gpu-pwrlevel-bins/qcom,gpu-pwrlevels-2/qcom,gpu-pwrlevel@5` | `` | okay | `0x5` | `0x0` |
| `/soc/qcom,kgsl-iommu@5940000` | `qcom,kgsl-smmu-v2` | okay | `0x5940000` | `0x10000` |
| `/soc/pinctrl@400000` | `qcom,blair-pinctrl` | okay | `0x400000` | `0x800000` |
| `/soc/refgen-regulator@162F000` | `qcom,refgen-kona-regulator` | okay | `0x162f000` | `0x84` |
| `/soc/qcom,gdsc@1458004` | `qcom,gdsc` | ok | `0x1458004` | `0x4` |
| `/soc/qcom,gdsc@1445004` | `qcom,gdsc` | ok | `0x1445004` | `0x4` |
| `/soc/qcom,gdsc@141a004` | `qcom,gdsc` | ok | `0x141a004` | `0x4` |
| `/soc/qcom,gdsc@1458098` | `qcom,gdsc` | ok | `0x1458098` | `0x4` |
| `/soc/qcom,gdsc@145807c` | `qcom,gdsc` | ok | `0x145807c` | `0x4` |
| `/soc/qcom,gdsc@147d074` | `qcom,gdsc` | ok | `0x147d074` | `0x4` |
| `/soc/qcom,gdsc@147d078` | `qcom,gdsc` | ok | `0x147d078` | `0x4` |
| `/soc/qcom,gdsc@147d060` | `qcom,gdsc` | ok | `0x147d060` | `0x4` |
| `/soc/qcom,gdsc@147d07c` | `qcom,gdsc` | ok | `0x147d07c` | `0x4` |
| `/soc/qcom,gdsc@5f01004` | `qcom,gdsc` | ok | `0x5f01004` | `0x4` |
| `/soc/syscon@5991508` | `syscon` | okay | `0x5991508` | `0x4` |
| `/soc/syscon@5991540` | `syscon` | okay | `0x5991540` | `0x4` |
| `/soc/syscon@5991008` | `syscon` | okay | `0x5991008` | `0x4` |
| `/soc/syscon@5991160` | `syscon` | okay | `0x5991160` | `0x4` |
| `/soc/syscon@5998004` | `syscon` | okay | `0x5998004` | `0x4` |
| `/soc/qcom,gdsc@599106c` | `qcom,gdsc` | ok | `0x599106c` | `0x4` |
| `/soc/qcom,gdsc@599100c` | `qcom,gdsc` | ok | `0x599100c` | `0x4` |
| `/soc/qcom,ion/qcom,ion-heap@25` | `` | okay | `0x2000000` | `0x0` |
| `/soc/qcom,ion/qcom,ion-heap@9` | `` | okay | `0x400` | `0x0` |
| `/soc/qcom,ion/qcom,ion-heap@14` | `` | okay | `0x8000` | `0x0` |
| `/soc/qcom,ion/qcom,ion-heap@10` | `` | okay | `0x800` | `0x0` |
| `/soc/qcom,ion/qcom,ion-heap@26` | `` | okay | `0x40` | `0x0` |
| `/soc/qcom,ion/qcom,ion-heap@27` | `` | okay | `0x80` | `0x0` |
| `/soc/qcom,ion/qcom,ion-heap@19` | `` | okay | `0x2` | `0x0` |
| `/soc/arm,smmu-kgsl@5940000` | `qcom,smmu-v2` | okay | `0x5940000` | `0x10000` |
| `/soc/apps-smmu@0c600000` | `qcom,qsmmu-v500` | okay | `0xc600000` | `0x100000` |
| `/soc/apps-smmu@0c600000` | `qcom,qsmmu-v500` | okay | `0xc702000` | `0x20` |
| `/soc/apps-smmu@0c600000/anoc_1_tbu@0c705000` | `qcom,qsmmuv500-tbu` | okay | `0xc705000` | `0x1000` |
| `/soc/apps-smmu@0c600000/anoc_1_tbu@0c705000` | `qcom,qsmmuv500-tbu` | okay | `0xc702200` | `0x8` |
| `/soc/apps-smmu@0c600000/anoc_2_tbu@0c709000` | `qcom,qsmmuv500-tbu` | okay | `0xc709000` | `0x1000` |
| `/soc/apps-smmu@0c600000/anoc_2_tbu@0c709000` | `qcom,qsmmuv500-tbu` | okay | `0xc702208` | `0x8` |
| `/soc/apps-smmu@0c600000/mm_rt_tbu@0c70d000` | `qcom,qsmmuv500-tbu` | okay | `0xc70d000` | `0x1000` |
| `/soc/apps-smmu@0c600000/mm_rt_tbu@0c70d000` | `qcom,qsmmuv500-tbu` | okay | `0xc702210` | `0x8` |
| `/soc/apps-smmu@0c600000/mm_nrt_tbu@0c711000` | `qcom,qsmmuv500-tbu` | okay | `0xc711000` | `0x1000` |
| `/soc/apps-smmu@0c600000/mm_nrt_tbu@0c711000` | `qcom,qsmmuv500-tbu` | okay | `0xc702218` | `0x8` |
| `/soc/apps-smmu@0c600000/compute_dsp_0_tbu@0c715000` | `qcom,qsmmuv500-tbu` | okay | `0xc715000` | `0x1000` |
| `/soc/apps-smmu@0c600000/compute_dsp_0_tbu@0c715000` | `qcom,qsmmuv500-tbu` | okay | `0xc702220` | `0x8` |
| `/soc/csr@8001000` | `qcom,coresight-csr` | okay | `0x8001000` | `0x1000` |
| `/soc/csr@8a03000` | `qcom,coresight-csr` | okay | `0x8a03000` | `0x1000` |
| `/soc/tgu@9840000` | `arm,primecell` | okay | `0x9840000` | `0x1000` |
| `/soc/stm@8002000` | `arm,primecell` | okay | `0x8002000` | `0x1000` |
| `/soc/stm@8002000` | `arm,primecell` | okay | `0xe280000` | `0x180000` |
| `/soc/etm@9040000` | `arm,primecell` | okay | `0x9040000` | `0x1000` |
| `/soc/etm@9140000` | `arm,primecell` | okay | `0x9140000` | `0x1000` |
| `/soc/etm@9240000` | `arm,primecell` | okay | `0x9240000` | `0x1000` |
| `/soc/etm@9340000` | `arm,primecell` | okay | `0x9340000` | `0x1000` |
| `/soc/etm@9440000` | `arm,primecell` | okay | `0x9440000` | `0x1000` |
| `/soc/etm@9540000` | `arm,primecell` | okay | `0x9540000` | `0x1000` |
| `/soc/etm@9640000` | `arm,primecell` | okay | `0x9640000` | `0x1000` |
| `/soc/etm@9740000` | `arm,primecell` | okay | `0x9740000` | `0x1000` |
| `/soc/tpdm@8a01000` | `arm,primecell` | okay | `0x8a01000` | `0x1000` |
| `/soc/tpdm@98a0000` | `arm,primecell` | okay | `0x98a0000` | `0x1000` |
| `/soc/tpdm@98b0000` | `arm,primecell` | okay | `0x98b0000` | `0x1000` |
| `/soc/tpdm@9860000` | `arm,primecell` | okay | `0x9860000` | `0x1000` |
| `/soc/tpdm@9861000` | `arm,primecell` | okay | `0x9861000` | `0x1000` |
| `/soc/tpdm@8800000` | `arm,primecell` | okay | `0x8800000` | `0x1000` |
| `/soc/tpdm@8801000` | `arm,primecell` | disabled | `0x8801000` | `0x1000` |
| `/soc/tpdm@8b60000` | `arm,primecell` | okay | `0x8b60000` | `0x1000` |
| `/soc/tpdm@8b61000` | `arm,primecell` | okay | `0x8b61000` | `0x1000` |
| `/soc/tpdm@8b30000` | `arm,primecell` | okay | `0x8b30000` | `0x1000` |
| `/soc/tpdm@8940000` | `arm,primecell` | disabled | `0x8940000` | `0x1000` |
| `/soc/tpdm@8860000` | `arm,primecell` | okay | `0x8860000` | `0x1000` |
| `/soc/tpdm@8a58000` | `arm,primecell` | disabled | `0x8a58000` | `0x1000` |
| `/soc/tpdm@8a59000` | `arm,primecell` | disabled | `0x8a59000` | `0x1000` |
| `/soc/tpdm@8840000` | `arm,primecell` | disabled | `0x8840000` | `0x1000` |
| `/soc/tpdm@8870000` | `arm,primecell` | okay | `0x8870000` | `0x1000` |
| `/soc/tpdm@884c000` | `arm,primecell` | okay | `0x884c000` | `0x1000` |
| `/soc/tpdm@89d0000` | `arm,primecell` | okay | `0x89d0000` | `0x1000` |
| `/soc/tpdm@89c0000` | `arm,primecell` | okay | `0x89c0000` | `0x1000` |
| `/soc/tpdm@800f000` | `arm,primecell` | okay | `0x800f000` | `0x1000` |
| `/soc/tpdm@8a68000` | `arm,primecell` | disabled | `0x8a68000` | `0x1000` |
| `/soc/tpdm@8990000` | `arm,primecell` | disabled | `0x8990000` | `0x1000` |
| `/soc/tpdm@8850000` | `arm,primecell` | okay | `0x8850000` | `0x1000` |
| `/soc/funnel@9800000` | `arm,primecell` | okay | `0x9800000` | `0x1000` |
| `/soc/funnel@9800000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@3` | `` | okay | `0x3` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@4` | `` | okay | `0x4` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@5` | `` | okay | `0x5` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@6` | `` | okay | `0x6` | `0x0` |
| `/soc/funnel@9800000/in-ports/port@7` | `` | okay | `0x7` | `0x0` |
| `/soc/tpda@9863000` | `arm,primecell` | okay | `0x9863000` | `0x1000` |
| `/soc/tpda@9863000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/tpda@9863000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/tpda@9863000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/tpda@9863000/in-ports/port@3` | `` | okay | `0x3` | `0x0` |
| `/soc/funnel@9810000` | `arm,primecell` | okay | `0x9810000` | `0x1000` |
| `/soc/funnel@9810000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@9810000/in-ports/port@3` | `` | okay | `0x3` | `0x0` |
| `/soc/funnel@899e000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/tpda@8a04000` | `arm,primecell` | okay | `0x8a04000` | `0x1000` |
| `/soc/tpda@8a04000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8944000` | `arm,primecell` | disabled | `0x8944000` | `0x1000` |
| `/soc/funnel@8944000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8863000` | `arm,primecell` | okay | `0x8863000` | `0x1000` |
| `/soc/funnel@8863000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8863000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/funnel@8863000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/funnel@8a24000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8a24000/in-ports/port@5` | `` | okay | `0x5` | `0x0` |
| `/soc/tpda@8803000` | `arm,primecell` | okay | `0x8803000` | `0x1000` |
| `/soc/tpda@8803000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/tpda@8803000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/funnel@880c000` | `arm,primecell` | okay | `0x880c000` | `0x1000` |
| `/soc/funnel@880c000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@880d000` | `arm,primecell` | okay | `0x880d000` | `0x1000` |
| `/soc/funnel@880d000` | `arm,primecell` | okay | `0x880c000` | `0x1000` |
| `/soc/funnel@880d000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/funnel@880d000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/funnel@8804000` | `arm,primecell` | okay | `0x8804000` | `0x1000` |
| `/soc/funnel@8804000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8804000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/funnel@8804000/in-ports/port@3` | `` | okay | `0x3` | `0x0` |
| `/soc/funnel@8a5f000` | `arm,primecell` | okay | `0x8a5f000` | `0x1000` |
| `/soc/funnel@8a5f000/in-ports/port@` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8a5f000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/tpda@8b67000` | `arm,primecell` | okay | `0x8b67000` | `0x1000` |
| `/soc/tpda@8b67000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@11` | `` | okay | `0xb` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@12` | `` | okay | `0xc` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@14` | `` | okay | `0xe` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@15` | `` | okay | `0xf` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@27` | `` | okay | `0x1b` | `0x0` |
| `/soc/tpda@8b67000/in-ports/port@28` | `` | okay | `0x1c` | `0x0` |
| `/soc/funnel@8b68000` | `arm,primecell` | okay | `0x8b68000` | `0x1000` |
| `/soc/funnel@8b68000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8b68000/in-ports/port@5` | `` | okay | `0x5` | `0x0` |
| `/soc/tpda@8004000` | `arm,primecell` | okay | `0x8004000` | `0x1000` |
| `/soc/tpda@8004000/in-ports/port@23` | `` | okay | `0x17` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@24` | `` | okay | `0x18` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@25` | `` | okay | `0x19` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@26` | `` | okay | `0x1a` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@27` | `` | okay | `0x1b` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@28` | `` | okay | `0x1c` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@29` | `` | okay | `0x1d` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@30` | `` | okay | `0x1e` | `0x0` |
| `/soc/tpda@8004000/in-ports/port@31` | `` | okay | `0x1f` | `0x0` |
| `/soc/funnel@8005000` | `arm,primecell` | okay | `0x8005000` | `0x1000` |
| `/soc/funnel@8005000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8041000` | `arm,primecell` | okay | `0x8041000` | `0x1000` |
| `/soc/funnel@8041000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/funnel@8041000/in-ports/port@4` | `` | okay | `0x4` | `0x0` |
| `/soc/funnel@8041000/in-ports/port@6` | `` | okay | `0x6` | `0x0` |
| `/soc/funnel@8041000/in-ports/port@7` | `` | okay | `0x7` | `0x0` |
| `/soc/funnel@8042000` | `arm,primecell` | okay | `0x8042000` | `0x1000` |
| `/soc/funnel@8042000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8042000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/funnel@8042000/in-ports/port@2` | `` | okay | `0x2` | `0x0` |
| `/soc/funnel@8042000/in-ports/port@4` | `` | okay | `0x4` | `0x0` |
| `/soc/funnel@8042000/in-ports/port@5` | `` | okay | `0x5` | `0x0` |
| `/soc/funnel@8045000` | `arm,primecell` | okay | `0x8045000` | `0x1000` |
| `/soc/funnel@8045000/in-ports/port@0` | `` | okay | `0x0` | `0x0` |
| `/soc/funnel@8045000/in-ports/port@1` | `` | okay | `0x1` | `0x0` |
| `/soc/tmc@8047000` | `arm,primecell` | okay | `0x8047000` | `0x1000` |
| `/soc/replicator@8046000` | `arm,coresight-dynamic-replicator` | okay | `0x8046000` | `0x1000` |
| `/soc/tmc@8048000` | `arm,primecell` | okay | `0x8048000` | `0x1000` |
| `/soc/tmc@8048000` | `arm,primecell` | okay | `0x8064000` | `0x15000` |
| `/soc/cti@8b31000` | `arm,primecell` | okay | `0x8b31000` | `0x1000` |
| `/soc/cti@8b32000` | `arm,primecell` | okay | `0x8b32000` | `0x1000` |
| `/soc/cti@8b33000` | `arm,primecell` | okay | `0x8b33000` | `0x1000` |
| `/soc/cti@8b34000` | `arm,primecell` | okay | `0x8b34000` | `0x1000` |
| `/soc/cti@8010000` | `arm,primecell` | okay | `0x8010000` | `0x1000` |
| `/soc/cti@8011000` | `arm,primecell` | okay | `0x8011000` | `0x1000` |
| `/soc/cti@8012000` | `arm,primecell` | okay | `0x8012000` | `0x1000` |
| `/soc/cti@8013000` | `arm,primecell` | okay | `0x8013000` | `0x1000` |
| `/soc/cti@8014000` | `arm,primecell` | okay | `0x8014000` | `0x1000` |
| `/soc/cti@8015000` | `arm,primecell` | okay | `0x8015000` | `0x1000` |
| `/soc/cti@8016000` | `arm,primecell` | okay | `0x8016000` | `0x1000` |
| `/soc/cti@8017000` | `arm,primecell` | okay | `0x8017000` | `0x1000` |
| `/soc/cti@8018000` | `arm,primecell` | okay | `0x8018000` | `0x1000` |
| `/soc/cti@8019000` | `arm,primecell` | okay | `0x8019000` | `0x1000` |
| `/soc/cti@801a000` | `arm,primecell` | okay | `0x801a000` | `0x1000` |
| `/soc/cti@801b000` | `arm,primecell` | okay | `0x801b000` | `0x1000` |
| `/soc/cti@801c000` | `arm,primecell` | okay | `0x801c000` | `0x1000` |
| `/soc/cti@801d000` | `arm,primecell` | okay | `0x801d000` | `0x1000` |
| `/soc/cti@801e000` | `arm,primecell` | okay | `0x801e000` | `0x1000` |
| `/soc/cti@801f000` | `arm,primecell` | okay | `0x801f000` | `0x1000` |
| `/soc/cti@8b40000` | `arm,primecell` | okay | `0x8b40000` | `0x1000` |
| `/soc/cti@98e0000` | `arm,primecell` | okay | `0x98e0000` | `0x1000` |
| `/soc/cti@98f0000` | `arm,primecell` | okay | `0x98f0000` | `0x1000` |
| `/soc/cti@9900000` | `arm,primecell` | okay | `0x9900000` | `0x1000` |
| `/soc/cti@89a4000` | `arm,primecell` | disabled | `0x89a4000` | `0x1000` |
| `/soc/cti@89a5000` | `arm,primecell` | disabled | `0x89a5000` | `0x1000` |
| `/soc/cti@89a6000` | `arm,primecell` | disabled | `0x89a6000` | `0x1000` |
| `/soc/cti@8a21000` | `arm,primecell` | disabled | `0x8a21000` | `0x1000` |
| `/soc/cti@8a2b000` | `arm,primecell` | disabled | `0x8a2b000` | `0x1000` |
| `/soc/cti@886b000` | `arm,primecell` | okay | `0x886b000` | `0x1000` |
| `/soc/cti@880b000` | `arm,primecell` | disabled | `0x880b000` | `0x1000` |
| `/soc/cti@8813000` | `arm,primecell` | disabled | `0x8813000` | `0x1000` |
| `/soc/cti@8941000` | `arm,primecell` | disabled | `0x8941000` | `0x1000` |
| `/soc/cti@8942000` | `arm,primecell` | disabled | `0x8942000` | `0x1000` |
| `/soc/cti@8a02000` | `arm,primecell` | okay | `0x8a02000` | `0x1000` |
| `/soc/qcom,lpm-levels` | `qcom,lpm-levels` | okay | `0xfd91060` | `0x20` |
| `/soc/qcom,lpm-levels` | `qcom,lpm-levels` | okay | `0xfd92060` | `0x20` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cluster-level@0` | `arm,idle-state` | okay | `0x0` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cluster-level@1` | `arm,idle-state` | okay | `0x1` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@0/qcom,pm-cpu-level@0` | `arm,idle-state` | okay | `0x0` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@0/qcom,pm-cpu-level@1` | `arm,idle-state` | okay | `0x1` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@0/qcom,pm-cpu-level@2` | `arm,idle-state` | okay | `0x2` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@1` | `` | okay | `0x1` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@1/qcom,pm-cpu-level@0` | `arm,idle-state` | okay | `0x0` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@1/qcom,pm-cpu-level@1` | `arm,idle-state` | okay | `0x1` | `0x0` |
| `/soc/qcom,lpm-levels/qcom,pm-cluster@0/qcom,pm-cpu@1/qcom,pm-cpu-level@2` | `arm,idle-state` | okay | `0x2` | `0x0` |
| `/soc/soc-sleep-stats@4690000` | `qcom,rpm-sleep-stats` | okay | `0x4690000` | `0x400` |
| `/soc/qcom,rpm-master-stats@45f0150` | `qcom,rpm-master-stats` | okay | `0x45f0150` | `0x5000` |
| `/soc/qcom,vidc@5a00000` | `qcom,msm-vidc` | ok | `0x5a00000` | `0x200000` |
| `/soc/qcom,csiphy0` | `qcom,csiphy-v1.2.1` | ok | `0x5c52000` | `0x2000` |
| `/soc/qcom,csiphy1` | `qcom,csiphy-v1.2.1` | ok | `0x5c54000` | `0x2000` |
| `/soc/qcom,csiphy2` | `qcom,csiphy-v1.2.1` | ok | `0x5c56000` | `0x2000` |
| `/soc/qcom,csiphy3` | `qcom,csiphy-v1.2.1` | ok | `0x5c58000` | `0x2000` |
| `/soc/qcom,cci0` | `qcom,cci` | ok | `0x5c1b000` | `0x1000` |
| `/soc/qcom,cam-cpas@5c11000` | `qcom,cam-cpas` | ok | `0x5c11000` | `0x1000` |
| `/soc/qcom,cam-cpas@5c11000` | `qcom,cam-cpas` | ok | `0x5c13000` | `0x5800` |
| `/soc/qcom,cpas-cdm0@5c23000` | `qcom,cam-cpas-cdm2_1` | ok | `0x5c23000` | `0x400` |
| `/soc/qcom,ope-cdm0@5c42000` | `qcom,cam-ope-cdm2_1` | ok | `0x5c42000` | `0x400` |
| `/soc/qcom,tfe_csid0@5c6e000` | `qcom,csid530` | ok | `0x5c6e000` | `0x1000` |
| `/soc/qcom,tfe_csid0@5c6e000` | `qcom,csid530` | ok | `0x5c11000` | `0x1000` |
| `/soc/qcom,tfe_csid0@5c6e000` | `qcom,csid530` | ok | `0x5c13000` | `0x5800` |
| `/soc/qcom,tfe0@5c6e000` | `qcom,tfe530` | ok | `0x5c6e000` | `0x5000` |
| `/soc/qcom,tfe_csid1@5c75000` | `qcom,csid530` | ok | `0x5c75000` | `0x1000` |
| `/soc/qcom,tfe_csid1@5c75000` | `qcom,csid530` | ok | `0x5c11000` | `0x1000` |
| `/soc/qcom,tfe_csid1@5c75000` | `qcom,csid530` | ok | `0x5c13000` | `0x5800` |
| `/soc/qcom,tfe1@5c75000` | `qcom,tfe530` | ok | `0x5c75000` | `0x5000` |
| `/soc/qcom,tfe_csid2@5c7c000` | `qcom,csid530` | ok | `0x5c7c000` | `0x1000` |
| `/soc/qcom,tfe_csid2@5c7c000` | `qcom,csid530` | ok | `0x5c11000` | `0x1000` |
| `/soc/qcom,tfe_csid2@5c7c000` | `qcom,csid530` | ok | `0x5c13000` | `0x5800` |
| `/soc/qcom,tfe2@5c7c000` | `qcom,tfe530` | ok | `0x5c7c000` | `0x5000` |
| `/soc/qcom,ppi0@5cb3000` | `qcom,ppi100` | ok | `0x5cb3000` | `0x200` |
| `/soc/qcom,ppi1@5cb3200` | `qcom,ppi100` | ok | `0x5cb3200` | `0x200` |
| `/soc/qcom,ppi2@5cb3400` | `qcom,ppi100` | ok | `0x5cb3400` | `0x200` |
| `/soc/qcom,ppi3@5cb3600` | `qcom,ppi100` | ok | `0x5cb3600` | `0x200` |
| `/soc/qcom,tpg0@5c66000` | `qcom,tpg101` | ok | `0x5c66000` | `0x400` |
| `/soc/qcom,tpg0@5c66000` | `qcom,tpg101` | ok | `0x5c11000` | `0x1000` |
| `/soc/qcom,tpg0@5c68000` | `qcom,tpg101` | ok | `0x5c68000` | `0x400` |
| `/soc/qcom,tpg0@5c68000` | `qcom,tpg101` | ok | `0x5c11000` | `0x1000` |
| `/soc/qcom,ope@0x5c42000` | `qcom,ope` | ok | `0x5c42000` | `0x400` |
| `/soc/qcom,ope@0x5c42000` | `qcom,ope` | ok | `0x5c42400` | `0x200` |
| `/soc/qcom,ope@0x5c42000` | `qcom,ope` | ok | `0x5c42600` | `0x200` |
| `/soc/qcom,ope@0x5c42000` | `qcom,ope` | ok | `0x5c42800` | `0x4400` |
| `/soc/qcom,ope@0x5c42000` | `qcom,ope` | ok | `0x5c46c00` | `0x190` |
| `/soc/qcom,ope@0x5c42000` | `qcom,ope` | ok | `0x5c46d90` | `0xa00` |
| `/soc/tsens@4410000` | `qcom,tsens26xx` | okay | `0x4410000` | `0x20` |
| `/soc/tsens@4410000` | `qcom,tsens26xx` | okay | `0x4411000` | `0x140` |
| `/soc/tsens@4412000` | `qcom,tsens26xx` | okay | `0x4412000` | `0x20` |
| `/soc/tsens@4412000` | `qcom,tsens26xx` | okay | `0x4413000` | `0x140` |
| `/soc/cxip-cdev@3ed000` | `qcom,cxip-lm-cooling-device` | disabled | `0x3ed000` | `0xe008` |
| `/soc/qcom,qupv3_0_geni_se@4ac0000` | `qcom,qupv3-geni-se` | ok | `0x4ac0000` | `0x2000` |
| `/soc/qcom,gpi-dma@4a00000` | `qcom,gpi-dma` | ok | `0x4a00000` | `0x60000` |
| `/soc/qcom,qup_uart@4c8c000` | `qcom,msm-geni-console` | ok | `0x4c8c000` | `0x4000` |
| `/soc/i2c@4a80000` | `qcom,i2c-geni` | disabled | `0x4a80000` | `0x4000` |
| `/soc/spi@4a80000` | `qcom,spi-geni` | disabled | `0x4a80000` | `0x4000` |
| `/soc/qcom,qup_uart@4a84000` | `qcom,msm-geni-serial-hs` | ok | `0x4a84000` | `0x4000` |
| `/soc/i2c@4a88000` | `qcom,i2c-geni` | disabled | `0x4a88000` | `0x4000` |
| `/soc/spi@4a88000` | `qcom,spi-geni` | disabled | `0x4a88000` | `0x4000` |
| `/soc/qcom,qupv3_1_geni_se@4cc0000` | `qcom,qupv3-geni-se` | ok | `0x4cc0000` | `0x2000` |
| `/soc/qcom,gpi-dma@4c00000` | `qcom,gpi-dma` | ok | `0x4c00000` | `0x60000` |
| `/soc/i2c@4c80000` | `qcom,i2c-geni` | disabled | `0x4c80000` | `0x4000` |
| `/soc/spi@4c80000` | `qcom,spi-geni` | disabled | `0x4c80000` | `0x4000` |
| `/soc/i2c@4c84000` | `qcom,i2c-geni` | disabled | `0x4c84000` | `0x4000` |
| `/soc/spi@4C84000` | `qcom,spi-geni` | ok | `0x4c84000` | `0x4000` |
| `/soc/i2c@4c88000` | `qcom,i2c-geni` | disabled | `0x4c88000` | `0x4000` |
| `/soc/i2c@4c90000` | `qcom,i2c-geni` | disabled | `0x4c90000` | `0x4000` |
| `/soc/qcom,mdss_mdp@5e00000` | `qcom,sde-kms` | okay | `0x5e00000` | `0x8f030` |
| `/soc/qcom,mdss_mdp@5e00000` | `qcom,sde-kms` | okay | `0x5eb0000` | `0x2008` |
| `/soc/qcom,mdss_mdp@5e00000` | `qcom,sde-kms` | okay | `0x5e8f000` | `0x30` |
| `/soc/qcom,mdss_mdp@5e00000/qcom,platform-supply-entries/qcom,platform-supply-entry@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,mdss_dsi_ctrl0@5e94000` | `qcom,dsi-ctrl-hw-v2.4` | okay | `0x5e94000` | `0x400` |
| `/soc/qcom,mdss_dsi_ctrl0@5e94000` | `qcom,dsi-ctrl-hw-v2.4` | okay | `0x5f08000` | `0x4` |
| `/soc/qcom,mdss_dsi_ctrl0@5e94000` | `qcom,dsi-ctrl-hw-v2.4` | okay | `0x5e6b800` | `0x300` |
| `/soc/qcom,mdss_dsi_ctrl0@5e94000/qcom,ctrl-supply-entries/qcom,ctrl-supply-entry@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,mdss_dsi_ctrl0@5e94000/qcom,core-supply-entries/qcom,core-supply-entry@0` | `` | okay | `0x0` | `0x0` |
| `/soc/qcom,mdss_dsi_phy0@5e94900` | `qcom,dsi-phy-v4.1` | okay | `0x5e94400` | `0x800` |
| `/soc/qcom,mdss_dsi_phy0@5e94900` | `qcom,dsi-phy-v4.1` | okay | `0x5e94900` | `0x264` |
| `/soc/qcom,mdss_dsi_phy0@5e94900` | `qcom,dsi-phy-v4.1` | okay | `0x5f01004` | `0x8` |
| `/soc/qcom,mdss_dsi_phy0@5e94900` | `qcom,dsi-phy-v4.1` | okay | `0x5e94200` | `0x100` |
| `/soc/qcom,mdss_dsi_phy0@5e94900/qcom,phy-supply-entries/qcom,phy-supply-entry@0` | `` | okay | `0x0` | `0x0` |
| `/soc/disp_rdump_region@85200000` | `` | okay | `0x85200000` | `0xc00000` |
| `/soc/qcom,mdss_rotator` | `qcom,sde_rotator` | okay | `0x5e00000` | `0xac000` |
| `/soc/qcom,mdss_rotator` | `qcom,sde_rotator` | okay | `0x5eb0000` | `0x2008` |
| `/soc/qcom,msm-audio-apr/qcom,q6core-audio/lpi_pinctrl@a7c0000` | `qcom,lpi-pinctrl` | okay | `0xa7c0000` | `0x0` |
| `/soc/ssusb@4e00000` | `qcom,dwc-usb3-msm` | okay | `0x4e00000` | `0x100000` |
| `/soc/ssusb@4e00000/dwc3@4e00000` | `snps,dwc3` | okay | `0x4e00000` | `0xcd00` |
| `/soc/hsphy@162b000` | `qcom,usb-hsphy-snps-femto` | okay | `0x162b000` | `0x114` |
| `/soc/hsphy@162b000` | `qcom,usb-hsphy-snps-femto` | okay | `0x162a000` | `0x1000` |
| `/soc/ssphy@1630000` | `qcom,usb-ssphy-qmp-dp-combo` | okay | `0x1630000` | `0x3000` |
| `/soc/qcom,icnss@C800000` | `qcom,icnss` | okay | `0xc800000` | `0x800000` |
| `/soc/qcom,icnss@C800000` | `qcom,icnss` | okay | `0xb0000000` | `0x10000` |

## Notes

- `/memory` in the DTB has `reg = <0 0 0 0>`: the RAM size is appended by ABL at
  boot. The `0x8000_0000` base is evident from reserved-memory and the mainline DTS.
- The kernel entry address is not stored in boot header v3; the Linux arm64
  Image header is used instead: `0x8000_0000 + text_offset(0x80000) = 0x8008_0000`.
  `0x8000_8000` is a mistake caused by the old `kernel_offset` 0x8000; it does not
  apply to this image.
- `dtbo.img` overlays additional data on top of the base DTB; there are no UART
  nodes in it. The table reflects the base DTB from `vendor_boot.img`.
- `status = disabled` on a node does not mean the address is physically
  inaccessible: it is merely the state of the driver in the stock kernel.

