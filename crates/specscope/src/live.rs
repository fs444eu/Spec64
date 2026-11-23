//! Live values (Sensor page, status bar, stability test): one snapshot per second,
//! rates against the previous one — what psutil gave the Python app.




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

#[cfg(windows)]
#[path = "live_win.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "live_linux.rs"]
mod imp;

pub use imp::Sampler;
