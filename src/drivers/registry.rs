//! Device and driver registry.
//!
//! At boot the kernel walks the FDT and matches nodes against built-in
//! drivers. The registry is used by:
//! * `device_create`/`device_map` — an EL0 driver obtains a capability for MMIO
//!   and an INTID only for an existing device;
//! * the user-space driver server — finds a device by node name and starts the
//!   handler (the server itself is loaded as an ordinary EL0 process).
//!
//! The `MAX_DRIVERS`/`MAX_DEVICES` limits from `config.rs` are now actually
//! enforced: extra nodes are not registered (instead of silently breaking boot).
use crate::config;
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum DriverId {
    None = 0,
    Pl011 = 1,
    Geni = 2,
    GicV3 = 3,
    ArmTimer = 4,
    QcomWatchdog = 5,
    VirtioMmio = 6,
    QcomUfs = 7,
}

impl DriverId {
    pub fn name(self) -> &'static str {
        match self {
            DriverId::None => "none",
            DriverId::Pl011 => "pl011",
            DriverId::Geni => "geni",
            DriverId::GicV3 => "gicv3",
            DriverId::ArmTimer => "armv8-timer",
            DriverId::QcomWatchdog => "qcom-wdt",
            DriverId::VirtioMmio => "virtio-mmio",
            DriverId::QcomUfs => "qcom-ufs",
        }
    }

    /// Whether the driver can serve a node with the given compatible.
    fn matches(self, compat: &str) -> bool {
        match self {
            DriverId::Pl011 => compat == "arm,pl011",
            DriverId::Geni => matches!(
                compat,
                "qcom,msm-geni-console"
                    | "qcom,geni-debug-uart"
                    | "qcom,geni-uart"
                    | "qcom,msm-geni-serial-hs"
            ),
            DriverId::GicV3 => compat == "arm,gic-v3",
            DriverId::ArmTimer => compat == "arm,armv8-timer",
            DriverId::QcomWatchdog => matches!(
                compat,
                "qcom,sm6375-wdt"
                    | "qcom,kpss-wdt-sm6375"
                    | "qcom,kpss-wdt"
                    | "qcom,scss-wdt"
                    | "qcom,msm-watchdog"
            ),
            DriverId::VirtioMmio => compat == "virtio,mmio",
            DriverId::QcomUfs => compat == "qcom,ufshc" || compat == "qcom,ufs",
            DriverId::None => false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct DeviceEntry {
    pub used: bool,
    pub driver: DriverId,
    pub node: &'static str,
    pub compat: &'static str,
    pub base: usize,
    pub size: usize,
    pub irq: u32,
}

const EMPTY: DeviceEntry = DeviceEntry {
    used: false,
    driver: DriverId::None,
    node: "",
    compat: "",
    base: 0,
    size: 0,
    irq: 0,
};

pub struct Registry {
    pub devices: [DeviceEntry; config::MAX_DEVICES],
    pub drivers: [DriverId; config::MAX_DRIVERS],
    pub driver_count: usize,
    pub device_count: usize,
}

static REGISTRY: SpinLock<Registry> = SpinLock::new(Registry {
    devices: [EMPTY; config::MAX_DEVICES],
    drivers: [DriverId::None; config::MAX_DRIVERS],
    driver_count: 0,
    device_count: 0,
});

fn add_driver(r: &mut Registry, d: DriverId) {
    if r.drivers[..r.driver_count].contains(&d) || r.driver_count == config::MAX_DRIVERS {
        return;
    }
    r.drivers[r.driver_count] = d;
    r.driver_count += 1;
}

/// Match FDT nodes against drivers. Returns the number of registered devices.
/// Call after `mm::init` (the registry only describes, it does not map).
pub fn discover(fdt: Option<&Fdt>) -> usize {
    let Some(fdt) = fdt else {
        return 0;
    };
    let mut r = REGISTRY.lock();
    r.device_count = 0;
    r.driver_count = 0;
    let mut overflow = 0usize;
    fdt.walk(|node| {
        let enabled = match node.prop_str("status") {
            Some(s) => s == "okay" || s == "ok",
            None => true,
        };
        if !enabled {
            return true;
        }
        let Some(compat) = node.prop_str("compatible") else {
            return true;
        };
        // compatible is a '\0'-separated list; take the first matching string.
        let mut driver = DriverId::None;
        let mut matched = "";
        for c in compat.split('\0') {
            for d in [
                DriverId::Pl011,
                DriverId::Geni,
                DriverId::GicV3,
                DriverId::ArmTimer,
                DriverId::QcomWatchdog,
                DriverId::VirtioMmio,
                DriverId::QcomUfs,
            ] {
                if d.matches(c) {
                    driver = d;
                    matched = c;
                    break;
                }
            }
            if driver != DriverId::None {
                break;
            }
        }
        if driver == DriverId::None {
            return true;
        }
        let Some((base, size)) = node.reg(0) else {
            return true;
        };
        if r.device_count == config::MAX_DEVICES {
            overflow += 1;
            return true;
        }
        let irq = node
            .prop("interrupts")
            .and_then(Fdt::interrupts_first)
            .unwrap_or(0);
        let idx = r.device_count;
        r.devices[idx] = DeviceEntry {
            used: true,
            driver,
            node: node.name,
            compat: matched,
            base: base as usize,
            size: size as usize,
            irq,
        };
        r.device_count = idx + 1;
        add_driver(&mut r, driver);
        true
    });
    if overflow != 0 {
        crate::kprintln!("drivers: {} devices not registered (MAX_DEVICES={})", overflow, config::MAX_DEVICES);
    }
    r.device_count
}

/// Find a registered device by driver and index (0 is the first one).
pub fn find(driver: DriverId, index: usize) -> Option<DeviceEntry> {
    REGISTRY.lock()
        .devices
        .iter()
        .filter(|d| d.used && d.driver == driver)
        .nth(index)
        .copied()
}

/// Verify that the MMIO window belongs to a known device. This is needed by
/// `device_create` so a process cannot grant itself a capability for kernel
/// memory or an arbitrary MMIO address.
pub fn contains_range(base: usize, size: usize) -> bool {
    let r = REGISTRY.lock();
    r.devices[..r.device_count]
        .iter()
        .any(|d| d.used && base >= d.base && base.saturating_add(size) <= d.base.saturating_add(d.size))
}

pub fn counts() -> (usize, usize) {
    let r = REGISTRY.lock();
    (r.driver_count, r.device_count)
}

/// Enumerate devices (for diagnostics/the shell). `out` receives at most
/// `out.len()` entries; returns their count.
pub fn list(out: &mut [DeviceEntry]) -> usize {
    let r = REGISTRY.lock();
    let n = out.len().min(r.device_count);
    out[..n].copy_from_slice(&r.devices[..n]);
    n
}
