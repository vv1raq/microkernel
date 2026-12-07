//! Remoteproc regions ADSP/CDSP/MPSS/WCN/IPA.
//!
//! The firmware loader and SMSM/GLINK are not implemented yet; the driver finds the
//! reserved-memory regions so that IPC/audio/modem can use them.
use crate::fdt::Fdt;
use crate::sync::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Remote {
    Adsp,
    Cdsp,
    Mpss,
    Wcn,
    Ipa,
    Gpu,
    Unknown,
}

#[derive(Clone, Copy)]
pub struct Region {
    pub remote: Remote,
    pub base: usize,
    pub size: usize,
    pub name: &'static str,
}

const MAX: usize = 16;
static REGIONS: SpinLock<[Option<Region>; MAX]> = SpinLock::new([None; MAX]);

fn classify(name: &str) -> Option<Remote> {
    if name.starts_with("adsp") {
        Some(Remote::Adsp)
    } else if name.starts_with("cdsp") {
        Some(Remote::Cdsp)
    } else if name.starts_with("mpss") {
        Some(Remote::Mpss)
    } else if name.starts_with("wlan") || name.starts_with("wcn") {
        Some(Remote::Wcn)
    } else if name.starts_with("ipa") {
        Some(Remote::Ipa)
    } else if name.starts_with("gpu_micro") {
        Some(Remote::Gpu)
    } else {
        None
    }
}

pub fn probe(fdt: &Fdt) -> usize {
    let mut found = [None; MAX];
    let mut n = 0usize;
    fdt.walk(|node| {
        if n >= MAX {
            return false;
        }
        if node.parent != "reserved-memory" {
            return true;
        }
        let Some(remote) = classify(node.name) else {
            return true;
        };
        let Some((base, size)) = node.reg(0) else {
            return true;
        };
        found[n] = Some(Region {
            remote,
            base: base as usize,
            size: size as usize,
            name: node.name,
        });
        n += 1;
        true
    });
    if n != 0 {
        crate::kprintln!("remoteproc: {} firmware regions", n);
    }
    *REGIONS.lock() = found;
    n
}

pub fn count() -> usize {
    REGIONS.lock().iter().filter(|r| r.is_some()).count()
}

pub fn find(remote: Remote) -> Option<Region> {
    REGIONS.lock().iter().flatten().copied().find(|r| r.remote == remote)
}
