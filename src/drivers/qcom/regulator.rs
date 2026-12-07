//! Реестр регуляторов (PMIC/RPMh) — пока software-модель.
//!
//! FDT описывает `regulator-name`, `regulator-min/max-microvolt`,
//! `regulator-always-on`, `regulator-boot-on`. Драйверы устройств вызывают
//! `enable(name)`, а конкретный PMIC/RPMh backend позже выполняет I2C/SPMI
//! транзакцию. Сейчас состояние хранится в ядре; это позволяет UFS/экрану
//! запрашивать питание и корректно логировать отсутствие регулятора.
use crate::fdt::Fdt;
use crate::sync::SpinLock;

pub const MAX_REGULATORS: usize = 64;
pub const NAME_MAX: usize = 32;

#[derive(Clone, Copy)]
pub struct Regulator {
    pub used: bool,
    pub name: [u8; NAME_MAX],
    pub min_uv: u32,
    pub max_uv: u32,
    pub always_on: bool,
    pub enabled: bool,
}

const EMPTY: Regulator = Regulator {
    used: false,
    name: [0; NAME_MAX],
    min_uv: 0,
    max_uv: 0,
    always_on: false,
    enabled: false,
};

static REGS: SpinLock<[Regulator; MAX_REGULATORS]> = SpinLock::new([EMPTY; MAX_REGULATORS]);
static COUNT: SpinLock<usize> = SpinLock::new(0);

fn copy_name(s: &str, out: &mut [u8; NAME_MAX]) {
    out.fill(0);
    for (i, b) in s.bytes().take(NAME_MAX - 1).enumerate() {
        out[i] = b;
    }
}

pub fn probe(fdt: &Fdt) -> usize {
    let mut regs = [EMPTY; MAX_REGULATORS];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX_REGULATORS {
            return false;
        }
        let Some(name) = node.prop_str("regulator-name") else {
            return true;
        };
        let min = node.prop_u32("regulator-min-microvolt").unwrap_or(0);
        let max = node.prop_u32("regulator-max-microvolt").unwrap_or(min);
        let mut nm = [0u8; NAME_MAX];
        copy_name(name, &mut nm);
        let always = node.prop("regulator-always-on").is_some() || node.prop("regulator-boot-on").is_some();
        regs[n] = Regulator {
            used: true,
            name: nm,
            min_uv: min,
            max_uv: max,
            always_on: always,
            enabled: always,
        };
        n += 1;
        true
    });
    if n != 0 {
        crate::kprintln!("regulator: {} rails from FDT", n);
    }
    *REGS.lock() = regs;
    *COUNT.lock() = n;
    n
}

fn name_str(r: &Regulator) -> &str {
    let n = r.name.iter().position(|&b| b == 0).unwrap_or(NAME_MAX);
    core::str::from_utf8(&r.name[..n]).unwrap_or("")
}

pub fn count() -> usize {
    *COUNT.lock()
}

fn index(name: &str) -> Option<usize> {
    let regs = REGS.lock();
    regs[..*COUNT.lock()]
        .iter()
        .position(|r| r.used && name_str(r) == name)
}

pub fn set_enabled(name: &str, on: bool) -> bool {
    let Some(i) = index(name) else {
        return false;
    };
    let mut regs = REGS.lock();
    regs[i].enabled = on;
    true
}

pub fn enable(name: &str) -> bool {
    set_enabled(name, true)
}

pub fn disable(name: &str) -> bool {
    set_enabled(name, false)
}

pub fn is_enabled(name: &str) -> Option<bool> {
    index(name).map(|i| REGS.lock()[i].enabled)
}

pub fn voltage(name: &str) -> Option<(u32, u32)> {
    index(name).map(|i| {
        let r = REGS.lock()[i];
        (r.min_uv, r.max_uv)
    })
}

/// Запросить питание для устройства: все перечисленные rails должны
/// существовать. Возвращает число реально включённых rails.
pub fn enable_rails(names: &[&str]) -> usize {
    let mut n = 0;
    for name in names {
        if enable(name) {
            n += 1;
        }
    }
    n
}
