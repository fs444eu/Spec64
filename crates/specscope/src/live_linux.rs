//! Linux side of live.rs: /proc/meminfo, /proc/diskstats, cpufreq, power_supply.

use std::collections::HashMap;
use std::fs;
use std::time::Instant;

use super::{Battery, Live, Mem, Swap};

fn read(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

/// (current MHz, max MHz): the fastest core now, and the rated maximum.
fn cpu_freq() -> (Option<f64>, Option<f64>) {
    let mut cur: Option<f64> = None;
    if let Ok(dir) = fs::read_dir("/sys/devices/system/cpu/cpufreq") {
        for p in dir.flatten() {
            if let Some(v) = fs::read_to_string(p.path().join("scaling_cur_freq")).ok().and_then(|s| s.trim().parse::<f64>().ok()) {
                cur = Some(cur.map_or(v, |c: f64| c.max(v)));
            }
        }
    }
    let max = read("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq").and_then(|s| s.parse::<f64>().ok());
    (cur.map(|k| k / 1000.0), max.map(|k| k / 1000.0))
}

fn memory() -> (Mem, Swap) {
    let m: HashMap<String, u64> = fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.to_string(), v.split_whitespace().next()?.parse::<u64>().ok()? * 1024))
        })
        .collect();
    let g = |k: &str| m.get(k).copied().unwrap_or(0);
    let (total, avail) = (g("MemTotal"), g("MemAvailable"));
    let used = total.saturating_sub(avail);
    let pct = |u: u64, t: u64| if t > 0 { (u as f64 / t as f64 * 1000.0).round() / 10.0 } else { 0.0 };
    let (st, sf) = (g("SwapTotal"), g("SwapFree"));
    let su = st.saturating_sub(sf);
    (Mem { available: avail, used, percent: pct(used, total) }, Swap { used: su, percent: pct(su, st) })
}

/// The system battery (not a gamepad's).
fn battery() -> Option<Battery> {
    let dir = fs::read_dir("/sys/class/power_supply").ok()?;
    let mut plugged = None;
    let mut bat = None;
    for e in dir.flatten() {
        let p = e.path();
        let kind = fs::read_to_string(p.join("type")).unwrap_or_default();
        match kind.trim() {
            "Mains" => plugged = Some(fs::read_to_string(p.join("online")).map(|s| s.trim() == "1").unwrap_or(false)),
            "Battery" if fs::read_to_string(p.join("scope")).map(|s| s.trim() != "Device").unwrap_or(true) => bat = Some(p),
            _ => {}
        }
    }
    let p = bat?;
    let num = |f: &str| fs::read_to_string(p.join(f)).ok().and_then(|s| s.trim().parse::<f64>().ok());
    let status = fs::read_to_string(p.join("status")).unwrap_or_default();
    let plugged = plugged.unwrap_or(status.trim() != "Discharging");
    // time left = energy now / power draw (or charge / current)
    let secsleft = if plugged {
        None
    } else {
        match (num("energy_now").or(num("charge_now")), num("power_now").or(num("current_now"))) {
            (Some(left), Some(rate)) if rate > 0.0 => Some((left / rate * 3600.0) as i64),
            _ => None,
        }
    };
    Some(Battery { percent: num("capacity")?, plugged, secsleft })
}

/// Bytes read and written so far by the whole disks.
fn disk_bytes() -> Option<(u64, u64)> {
    let text = fs::read_to_string("/proc/diskstats").ok()?;
    let mut r = 0u64;
    let mut w = 0u64;
    for l in text.lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 10 {
            continue;
        }
        let name = f[2];
        // whole disks only (partitions would count twice)
        if !std::path::Path::new(&format!("/sys/block/{name}/device")).exists() {
            continue;
        }
        r += f[5].parse::<u64>().unwrap_or(0) * 512;
        w += f[9].parse::<u64>().unwrap_or(0) * 512;
    }
    Some((r, w))
}

/// Keeps the counters between snapshots.
pub struct Sampler {
    sys: Option<sysinfo::System>,
    nets: Option<sysinfo::Networks>,
    disk: Option<(u64, u64)>,
    last: Option<Instant>,
}

impl Sampler {
    pub fn new() -> Sampler {
        let mut sys = sysinfo::System::new().ok();
        if let Some(sys) = sys.as_mut() {
            sys.refresh_cpu_usage();
        }
        let nets = sysinfo::Networks::new_with_refreshed_list().ok();
        Sampler { sys, nets, disk: disk_bytes(), last: None }
    }

    pub fn snapshot(&mut self) -> Live {
        let now = Instant::now();
        let (cpu_total, cpu_per) = match self.sys.as_mut() {
            Some(sys) => {
                sys.refresh_cpu_usage();
                (sys.global_cpu_usage() as f64, sys.cpus().iter().map(|c| c.usage() as f64).collect())
            }
            None => (0.0, Vec::new()),
        };
        let (freq, freq_max) = cpu_freq();
        let (mem, swap) = memory();
        let mut live = Live {
            cpu_total,
            cpu_per,
            freq,
            freq_max,
            mem,
            swap,
            battery: battery(),
            procs: crate::collect::process_count(),
            uptime: scope_common::win::uptime_secs(),
            ..Default::default()
        };
        if let Some(nets) = self.nets.as_mut() {
            nets.refresh(true);
        }
        let disk = disk_bytes();
        if let Some(last) = self.last {
            let dt = now.duration_since(last).as_secs_f64().max(1e-3);
            if let (Some((r0, w0)), Some((r1, w1))) = (self.disk, disk) {
                live.disk_read = Some(r1.saturating_sub(r0) as f64 / dt);
                live.disk_write = Some(w1.saturating_sub(w0) as f64 / dt);
            }
            if let Some(nets) = &self.nets {
                let (rx, tx) = nets.iter().fold((0u64, 0u64), |(r, t), (_, n)| (r + n.received(), t + n.transmitted()));
                live.net_recv = Some(rx as f64 / dt);
                live.net_sent = Some(tx as f64 / dt);
            }
        }
        self.disk = disk;
        self.last = Some(now);
        live
    }
}
