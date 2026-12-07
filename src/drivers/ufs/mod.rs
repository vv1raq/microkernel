//! Qualcomm UFS host controller (SM6375) — обнаружение и базовая инициализация.
//!
//! Полный стек UFS (UniPro/UIC, descriptors, SCSI) значительно больше
//! virtio-blk. Здесь реализована та часть, которую можно проверить по
//! регистрам: поиск `qcom,ufshc` в DTB, маппинг MMIO, чтение CAP/VER и
//! включение контроллера. Блочные операции появятся после проверки на
//! устройстве; интерфейс `BlockDevice` для UFS будет добавлен сюда же.
use crate::mm::mmu;
use core::ptr::{read_volatile, write_volatile};

// HCI-регистры (UFSHCI 2.x/3.x).
const CAP: usize = 0x00;
const VER: usize = 0x08;
const HCS: usize = 0x10;
const HCE: usize = 0x20;
const IS: usize = 0x24;
const IE: usize = 0x28;

pub struct Ufs {
    base: usize,
    cap: u32,
    ver: u32,
}

impl Ufs {
    #[inline]
    fn r(&self, off: usize) -> u32 {
        unsafe { read_volatile((self.base + off) as *const u32) }
    }
    #[inline]
    fn w(&self, off: usize, v: u32) {
        unsafe { write_volatile((self.base + off) as *mut u32, v) }
    }

    /// Найти UFS-контроллер в реестре и подготовить HCI.
    pub fn probe() -> Option<Self> {
        let d = crate::drivers::registry::find(crate::drivers::registry::DriverId::QcomUfs, 0)?;
        if d.base == 0 || d.size == 0 {
            return None;
        }
        mmu::map_device(d.base, d.size).ok()?;
        let u = Ufs { base: d.base, cap: 0, ver: 0 };
        let cap = u.r(CAP);
        let ver = u.r(VER);
        let mut u = Ufs { base: d.base, cap, ver };
        // Включить контроллер: HCE=1, дождаться, пока HCS не покажет ready.
        u.w(HCE, 1);
        for _ in 0..1_000_000 {
            if u.r(HCS) & 1 != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        // Очистить и замаскировать прерывания: UFS пока используется только
        // для детекта, обработчик появится вместе с драйвером хранения.
        u.w(IE, 0);
        u.w(IS, 0xffff_ffff);
        crate::kprintln!(
            "ufs: {:#x} ver {:#x} cap {:#x} hcs {:#x}",
            d.base,
            ver,
            cap,
            u.r(HCS)
        );
        Some(u)
    }

    pub fn version(&self) -> u32 {
        self.ver
    }
    pub fn capabilities(&self) -> u32 {
        self.cap
    }
}

/// Попытаться обнаружить UFS (на QEMU узла нет).
pub fn init() -> bool {
    Ufs::probe().is_some()
}
