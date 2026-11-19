//! Live values (Sensor page, status bar, stability test): one snapshot per second,
//! rates against the previous one — what psutil gave the Python app.

use std::time::Instant;

use windows_sys::Win32::System::Performance::*;

/// PDH_FMT_NOCAP100 (pdh.h): rates above 100 % are not clipped.
const PDH_FMT_NOCAP100_FLAG: u32 = 0x0000_8000;

#[derive(Clone, Debug, Default)]
pub struct Mem {
    pub available: u64,
    pub used: u64,
    pub percent: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Swap {
    pub used: u64,
    pub percent: f64,
}

#[derive(Clone, Debug)]
pub struct Battery {
    pub percent: f64,
    pub plugged: bool,
    /// Seconds left, or None (unknown / on AC).
    pub secsleft: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Live {
    pub cpu_total: f64,
    pub cpu_per: Vec<f64>,
    pub freq: Option<f64>,
    pub freq_max: Option<f64>,
    pub mem: Mem,
    pub swap: Swap,
    pub battery: Option<Battery>,
    pub disk_read: Option<f64>,
    pub disk_write: Option<f64>,
    pub net_recv: Option<f64>,
    pub net_sent: Option<f64>,
    pub procs: usize,
    pub uptime: f64,
}

/// PDH counters (English names, so a localised Windows works too).
struct Pdh {
    query: PDH_HQUERY,
    swap: PDH_HCOUNTER,
    read: PDH_HCOUNTER,
    write: PDH_HCOUNTER,
}

impl Pdh {
    fn open() -> Option<Pdh> {
        let mut query: PDH_HQUERY = std::ptr::null_mut();
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: &str| {
            let w = scope_common::win::wide(path);
            let mut c: PDH_HCOUNTER = std::ptr::null_mut();
            let r = unsafe { PdhAddEnglishCounterW(query, w.as_ptr(), 0, &mut c) };
            if r == 0 { c } else { std::ptr::null_mut() }
        };
        let pdh = Pdh {
            swap: add(r"\Paging File(_Total)\% Usage"),
            read: add(r"\PhysicalDisk(_Total)\Disk Read Bytes/sec"),
            write: add(r"\PhysicalDisk(_Total)\Disk Write Bytes/sec"),
            query,
        };
        unsafe { PdhCollectQueryData(query) };
        Some(pdh)
    }

    fn value(&self, c: PDH_HCOUNTER) -> Option<f64> {
        if c.is_null() {
            return None;
        }
        let mut v: PDH_FMT_COUNTERVALUE = unsafe { std::mem::zeroed() };
        let r = unsafe { PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE | PDH_FMT_NOCAP100_FLAG, std::ptr::null_mut(), &mut v) };
        if r == 0 { Some(unsafe { v.Anonymous.doubleValue }) } else { None }
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorPowerInformation {
    number: u32,
    max_mhz: u32,
    current_mhz: u32,
    mhz_limit: u32,
    max_idle_state: u32,
    current_idle_state: u32,
}

/// (current MHz, max MHz) of the first processor (psutil.cpu_freq).
fn cpu_freq(n: usize) -> (Option<f64>, Option<f64>) {
    use windows_sys::Win32::System::Power::CallNtPowerInformation;
    let n = n.max(1);
    let mut info = vec![ProcessorPowerInformation::default(); n];
    let size = (n * std::mem::size_of::<ProcessorPowerInformation>()) as u32;
    // 11 = ProcessorInformation
    let r = unsafe { CallNtPowerInformation(11, std::ptr::null(), 0, info.as_mut_ptr() as _, size) };
    if r != 0 {
        return (None, None);
    }
    (Some(info[0].current_mhz as f64), Some(info[0].max_mhz as f64))
}

fn memory() -> (Mem, u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    unsafe { GlobalMemoryStatusEx(&mut m) };
    let used = m.ullTotalPhys.saturating_sub(m.ullAvailPhys);
    let percent = if m.ullTotalPhys > 0 { (used as f64 / m.ullTotalPhys as f64 * 1000.0).round() / 10.0 } else { 0.0 };
    (Mem { available: m.ullAvailPhys, used, percent }, m.ullTotalPageFile, m.ullTotalPhys)
}

fn battery() -> Option<Battery> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { GetSystemPowerStatus(&mut st) } == 0 || st.BatteryFlag == 128 || st.BatteryFlag == 255 {
        return None;
    }
    let plugged = st.ACLineStatus == 1;
    Some(Battery {
        percent: st.BatteryLifePercent as f64,
        plugged,
        secsleft: if st.BatteryLifeTime == u32::MAX { None } else { Some(st.BatteryLifeTime as i64) },
    })
}

/// Keeps the counters between snapshots.
pub struct Sampler {
    /// None when sysinfo can't read this machine (then CPU and network stay empty).
    sys: Option<sysinfo::System>,
    nets: Option<sysinfo::Networks>,
    pdh: Option<Pdh>,
    last: Option<Instant>,
}

impl Sampler {
    pub fn new() -> Sampler {
        let mut sys = sysinfo::System::new().ok();
        if let Some(sys) = sys.as_mut() {
            sys.refresh_cpu_usage();
        }
        let nets = sysinfo::Networks::new_with_refreshed_list().ok();
        Sampler { sys, nets, pdh: Pdh::open(), last: None }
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
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        let (freq, freq_max) = cpu_freq(if cpu_per.is_empty() { threads } else { cpu_per.len() });
        let (mem, total_page, total_phys) = memory();
        let mut swap = Swap::default();
        if let Some(pdh) = &self.pdh {
            unsafe { PdhCollectQueryData(pdh.query) };
        }
        let swap_total = total_page.saturating_sub(total_phys);
        if swap_total > 0 {
            let pct = self.pdh.as_ref().and_then(|p| p.value(p.swap)).unwrap_or(0.0);
            swap = Swap { used: (0.01 * pct * swap_total as f64) as u64, percent: (pct * 10.0).round() / 10.0 };
        }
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
        if let Some(last) = self.last {
            let dt = now.duration_since(last).as_secs_f64().max(1e-3);
            if let Some(p) = &self.pdh {
                live.disk_read = p.value(p.read);
                live.disk_write = p.value(p.write);
            }
            if let Some(nets) = &self.nets {
                let (rx, tx) = nets.iter().fold((0u64, 0u64), |(r, t), (_, n)| (r + n.received(), t + n.transmitted()));
                live.net_recv = Some(rx as f64 / dt);
                live.net_sent = Some(tx as f64 / dt);
            }
        }
        self.last = Some(now);
        live
    }
}
