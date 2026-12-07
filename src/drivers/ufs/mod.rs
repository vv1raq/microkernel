//! Qualcomm UFS host controller (UFSHCI 2.x/3.x) — SM6375.
//!
//! Реализовано обнаружение, маппинг MMIO, PHY power-on, включение HCE,
//! чтение CAP/VER/HCS и регистрация устройства. UIC/UniPro, descriptors,
//! SCSI и блочный слой — следующий этап; без них UFS нельзя использовать как
//! rootfs. Код специально отделён от virtio-blk, чтобы интерфейс BlockDevice
//! добавить без изменения VFS/EXT2.
use crate::drivers::mmio::Mmio;
use crate::drivers::phy::qcom_ufs as ufs_phy;
use crate::drivers::qcom::{pinctrl, phy, regulator};
use core::ptr::read_volatile;

// HCI-регистры.
const CAP: usize = 0x00;
const VER: usize = 0x08;
const HCS: usize = 0x10;
const HCE: usize = 0x20;
const IS: usize = 0x24;
const IE: usize = 0x28;
const UTP_IS: usize = 0x30;
const UTP_IE: usize = 0x34;
const UTP_HCS: usize = 0x38;

#[derive(Clone, Copy)]
pub struct Ufs {
    pub mmio: Mmio,
    pub cap: u32,
    pub ver: u32,
    pub hcs: u32,
    pub enabled: bool,
}

static mut UFS: Option<Ufs> = None;

impl Ufs {
    pub fn probe() -> Option<Self> {
        // UFS может быть disabled в stock DTB; тогда честно возвращаем None.
        let d = crate::drivers::registry::find(crate::drivers::registry::DriverId::QcomUfs, 0)?;
        if d.base == 0 || d.size == 0 {
            return None;
        }
        let mmio = Mmio::map(d.base, d.size)?;

        // Реальные rails veux: pm6125_l7 (vdda-phy), l4 (vdda-pll),
        // l11 (vccq2), l24 (vcc). PMIC backend пока software, но имена
        // подтверждают наличие узлов в DTB.
        let rails = ["pm6125_l7", "pm6125_l4", "pm6125_l11", "pm6125_l24"];
        let nrails = regulator::enable_rails(&rails);
        // Reset GPIO 156 (active low): импульс low->high.
        pinctrl::gpio_out(156, false);
        for _ in 0..10_000 {
            core::hint::spin_loop();
        }
        pinctrl::gpio_out(156, true);
        let phy_ok = ufs_phy::calibrate(false, false) || phy::power_on(phy::PhyKind::Ufs);
        if nrails != 0 {
            crate::kprintln!("ufs: {} rails enabled (software), phy {}", nrails, phy_ok);
        }

        // Включить контроллер и дождаться готовности.
        mmio.w32(HCE, 1);
        let mut ready = false;
        for _ in 0..1_000_000 {
            if mmio.r32(HCS) & 1 != 0 {
                ready = true;
                break;
            }
            core::hint::spin_loop();
        }
        // Маскируем прерывания: обработчик появится вместе с UTP/SCSI.
        mmio.w32(IE, 0);
        mmio.w32(UTP_IE, 0);
        mmio.w32(IS, 0xffff_ffff);
        mmio.w32(UTP_IS, 0xffff_ffff);

        let cap = mmio.r32(CAP);
        let ver = mmio.r32(VER);
        Some(Ufs {
            mmio,
            cap,
            ver,
            hcs: mmio.r32(HCS),
            enabled: ready && phy_ok,
        })
    }

    pub fn present(&self) -> bool {
        true
    }

    pub fn version(&self) -> u32 {
        self.ver
    }

    pub fn capabilities(&self) -> u32 {
        self.cap
    }

    /// UFS-блок ещё не отдаёт секторы; интерфейс зарезервирован для
    /// будущего UTP/SCSI-слоя.
    pub fn capacity_sectors(&self) -> u64 {
        0
    }

    pub fn utp_status(&self) -> u32 {
        self.mmio.r32(UTP_HCS)
    }
}

/// Попытаться обнаружить и включить UFS (на QEMU узла нет).
pub fn init() -> bool {
    let Some(u) = Ufs::probe() else {
        return false;
    };
    crate::kprintln!(
        "ufs: {:#x} ver {:#x} cap {:#x} hcs {:#x} {}",
        u.mmio.base(),
        u.ver,
        u.cap,
        u.hcs,
        if u.enabled { "enabled" } else { "probe-only" }
    );
    unsafe { UFS = Some(u) };
    true
}

pub fn present() -> bool {
    unsafe { (*core::ptr::addr_of!(UFS)).is_some() }
}

pub fn version() -> u32 {
    unsafe { (*core::ptr::addr_of!(UFS)).map_or(0, |u| u.ver) }
}

pub fn capacity_sectors() -> u64 {
    unsafe { (*core::ptr::addr_of!(UFS)).map_or(0, |u| u.capacity_sectors()) }
}

/// Для диагностики: сырое чтение регистра контроллера.
pub fn read_reg(off: usize) -> u32 {
    unsafe {
        (*core::ptr::addr_of!(UFS))
            .map_or(0, |u| read_volatile((u.mmio.base() + off) as *const u32))
    }
}
