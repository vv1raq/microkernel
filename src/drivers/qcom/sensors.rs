//! IIO-like sensor registry (accelerometer, magnetometer, ALS, proximity).
//!
//! SM6375 boards usually describe sensors via I2C nodes. Here they are
//! registered by compatible so that GENI I2C plus a specific driver can
//! attach without modifying the kernel.
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy)]
pub struct Sensor {
    pub name: &'static str,
    pub compatible: &'static str,
    pub addr: u32,
}

const MAX: usize = 16;
static SENSORS: SpinLock<[Option<Sensor>; MAX]> = SpinLock::new([None; MAX]);

fn is_sensor(compat: &str) -> bool {
    let c = compat;
    c.contains("ak099")
        || c.contains("bmi160")
        || c.contains("bmi260")
        || c.contains("icm4")
        || c.contains("lsm6")
        || c.contains("stk")
        || c.contains("tcs")
        || c.contains("vl53")
        || c.contains("qcom,sensor")
        || c.contains("sensorhub")
}

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        let Some(compat) = node.prop_str("compatible") else {
            return true;
        };
        if !is_sensor(compat) {
            return true;
        }
        let addr = node.reg(0).map_or(0, |(a, _)| a as u32);
        found[n] = Some(Sensor { name: node.name, compatible: compat, addr });
        n += 1;
        true
    });
    if n != 0 {
        crate::kprintln!("sensors: {} IIO devices", n);
    }
    *SENSORS.lock() = found;
    n
}

pub fn count() -> usize {
    SENSORS.lock().iter().filter(|s| s.is_some()).count()
}

pub fn list(out: &mut [Sensor]) -> usize {
    let g = SENSORS.lock();
    let n = out.len().min(MAX);
    let mut k = 0;
    for s in g.iter().flatten().take(n) {
        out[k] = *s;
        k += 1;
    }
    k
}
