//! Pages of SpecScope: the category tree and one builder per page (pages.py).
//!
//! A builder takes the collected data and returns a page spec: Field | Value sections,
//! a sortable table, or a benchmark page. Values that are None or "" are not shown.
//! Every visible string goes through tr!() so it follows the UI language.

use std::collections::{BTreeMap, HashMap};

use chrono::Local;
use serde_json::{Map, Value};

use scope_common::services::Service;
use scope_common::tr;

use crate::collect::{self, Conn, Proc};
use crate::fmt::*;
use crate::live::Live;
use crate::val::{as_f64, as_i64, first, py_str, rows, truthy, Get};

// ---------------------------------------------------------------------------
//  Page specs
// ---------------------------------------------------------------------------
#[derive(Clone, Debug)]
pub enum FVal {
    Text(String),
    /// text + 0..1 fill
    Bar(String, f64),
}

impl FVal {
    pub fn text(&self) -> &str {
        match self {
            FVal::Text(t) | FVal::Bar(t, _) => t,
        }
    }
}

pub type Item = (String, Option<FVal>);

#[derive(Clone, Debug)]
pub struct Section {
    pub title: String,
    pub icon: &'static str,
    pub items: Vec<Item>,
}

impl Section {
    /// Rows with something to show.
    pub fn visible(&self) -> Vec<(&str, &FVal)> {
        self.items
            .iter()
            .filter_map(|(k, v)| v.as_ref().filter(|v| !v.text().is_empty()).map(|v| (k.as_str(), v)))
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, PartialOrd)]
pub enum Key {
    Num(f64),
    Str(String),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub cells: Vec<String>,
    pub keys: Vec<Key>,
    /// Services page: index into the service list.
    pub service: Option<usize>,
}

#[derive(Clone, Debug)]
pub enum Spec {
    Fields(Vec<Section>),
    /// `right`: per column, numbers that line up on the right.
    Table { columns: Vec<(String, u32)>, right: Vec<bool>, rows: Vec<Row>, services: bool },
    Bench { bench: String, sections: Vec<Section> },
}

/// A table cell: what it shows, how it sorts and whether it is a number (right-aligned).
pub struct Cell(String, Key, bool);

pub fn cs(s: impl Into<Option<String>>) -> Cell {
    let s = s.into().unwrap_or_default();
    Cell(s.clone(), Key::Str(s.to_lowercase()), false)
}

/// A cell from a JSON value: numbers sort as numbers.
pub fn cv(v: &Value) -> Cell {
    match v {
        Value::Number(_) | Value::Bool(_) => Cell(py_str(v).unwrap_or_default(), Key::Num(as_f64(v).unwrap_or(0.0)), v.is_number()),
        Value::Null => Cell(String::new(), Key::Str(String::new()), false),
        other => cs(py_str(other)),
    }
}

/// A number or size: shown text, numeric sort key.
pub fn cn(shown: impl Into<Option<String>>, key: f64) -> Cell {
    Cell(shown.into().unwrap_or_default(), Key::Num(key), true)
}

/// A date: shown text, sorts by `key` (unix time).
pub fn cdate(shown: impl Into<Option<String>>, key: f64) -> Cell {
    Cell(shown.into().unwrap_or_default(), Key::Num(key), false)
}

fn table(columns: &[(&str, u32)], items: Vec<(Vec<Cell>, Option<usize>)>, services: bool) -> Spec {
    // A fixed-width column of numbers only lines up on the right (the last, stretching
    // column stays left: on a wide window its values would drift away from the rest).
    let mut right: Vec<bool> = columns.iter().map(|(_, w)| *w > 0 && !items.is_empty()).collect();
    let rows = items
        .into_iter()
        .map(|(cells, svc)| {
            for (r, c) in right.iter_mut().zip(&cells) {
                *r &= c.2 || c.0.is_empty();
            }
            let (cells, keys): (Vec<String>, Vec<Key>) = cells.into_iter().map(|c| (c.0, c.1)).unzip();
            Row { cells, keys, service: svc }
        })
        .collect();
    Spec::Table { columns: columns.iter().map(|(t, w)| (tr!(t), *w)).collect(), right, rows, services }
}

fn t(v: impl Into<Option<String>>) -> Option<FVal> {
    v.into().map(FVal::Text)
}

fn it(label: impl Into<String>, v: impl Into<Option<String>>) -> Item {
    (label.into(), t(v))
}

fn sec(title: impl Into<String>, icon: &'static str, items: Vec<Item>) -> Section {
    Section { title: title.into(), icon, items }
}

pub fn pct_bar(v: Option<f64>) -> Option<FVal> {
    v.map(|v| FVal::Bar(format!("{:.0} %", v), (v / 100.0).clamp(0.0, 1.0)))
}

// ---------------------------------------------------------------------------
//  The data the builders read
// ---------------------------------------------------------------------------
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BenchEntry {
    pub date: String,
    pub value: f64,
}

pub struct D<'a> {
    pub m: &'a Map<String, Value>,
    pub admin: bool,
    pub live: Option<&'a Live>,
    /// None = not read yet, Some([]) = nothing reported.
    pub zones: Option<&'a [(String, f64)]>,
    pub diskhealth: Option<&'a Map<String, Value>>,
    pub processes: &'a [Proc],
    pub connections: &'a [Conn],
    pub services: &'a [Service],
    pub bench: &'a BTreeMap<String, Vec<BenchEntry>>,
    pub bench_running: Option<&'a str>,
}

impl D<'_> {
    fn first(&self, key: &str) -> &Value {
        first(self.m, key)
    }
    fn rows(&self, key: &str) -> &[Value] {
        rows(self.m, key)
    }
    fn obj(&self, key: &str) -> &Value {
        self.m.g(key)
    }
}

// ---------------------------------------------------------------------------
//  Lookups
// ---------------------------------------------------------------------------
pub const CHASSIS: &[(i64, &str)] = &[
    (3, "Desktop"), (4, "Low Profile Desktop"), (5, "Pizza Box"), (6, "Mini Tower"), (7, "Tower"), (8, "Portable"),
    (9, "Laptop"), (10, "Notebook"), (11, "Handheld"), (13, "All in One"), (14, "Sub Notebook"), (15, "Space-saving"),
    (17, "Main System Chassis"), (23, "Rack Mount Chassis"), (24, "Sealed-case PC"), (30, "Tablet"), (31, "Convertible"),
    (32, "Detachable"), (35, "Mini PC"), (36, "Stick PC"),
];
pub const PC_TYPE: &[(i64, &str)] = &[
    (1, "Desktop"), (2, "Mobile"), (3, "Workstation"), (4, "Enterprise Server"), (5, "SOHO Server"), (6, "Appliance PC"),
    (7, "Performance Server"), (8, "Slate"),
];
pub const MEM_TYPE: &[(i64, &str)] = &[
    (20, "DDR"), (21, "DDR2"), (24, "DDR3"), (26, "DDR4"), (27, "LPDDR"), (28, "LPDDR2"), (29, "LPDDR3"), (30, "LPDDR4"),
    (34, "DDR5"), (35, "LPDDR5"),
];
pub const FORM_FACTOR: &[(i64, &str)] = &[(8, "DIMM"), (12, "SO-DIMM"), (13, "SRIMM"), (9, "TSOP"), (11, "RIMM")];
pub const ECC: &[(i64, &str)] = &[(3, "None"), (4, "Parity"), (5, "Single-bit ECC"), (6, "Multi-bit ECC"), (7, "CRC")];
pub const BUS_TYPE: &[(i64, &str)] = &[
    (1, "SCSI"), (2, "ATAPI"), (3, "ATA"), (4, "IEEE 1394"), (5, "SSA"), (6, "Fibre Channel"), (7, "USB"), (8, "RAID"),
    (9, "iSCSI"), (10, "SAS"), (11, "SATA"), (12, "SD"), (13, "MMC"), (15, "File Backed Virtual"), (16, "Storage Spaces"),
    (17, "NVMe"),
];
pub const DISK_MEDIA: &[(i64, &str)] = &[(3, "HDD"), (4, "SSD"), (5, "SCM")];
pub const HEALTH: &[(i64, &str)] = &[(0, "Healthy"), (1, "Warning"), (2, "Unhealthy")];
pub const DRIVE_TYPE: &[(i64, &str)] = &[(2, "Removable"), (3, "Local disk"), (4, "Network drive"), (5, "Optical drive"), (6, "RAM disk")];
pub const CPU_ARCH: &[(i64, &str)] = &[(0, "x86"), (5, "ARM"), (6, "IA-64"), (9, "x64"), (12, "ARM64")];
pub const CHEMISTRY: &[(i64, &str)] = &[(3, "Lead Acid"), (4, "NiCd"), (5, "NiMH"), (6, "Li-ion"), (7, "Zinc air"), (8, "Li-polymer")];
pub const SLOT_USAGE: &[(i64, &str)] = &[(3, "Available"), (4, "In use")];
pub const VIDEO_INPUT: &[(i64, &str)] = &[(0, "Analog"), (1, "Digital")];
pub const PORT_TYPE: &[(i64, &str)] = &[
    (16, "USB"), (17, "Audio"), (18, "Network"), (15, "Keyboard"), (14, "Mouse"), (28, "Video"), (31, "SATA"), (32, "SAS"),
    (0, "None"), (255, "Other"), (11, "Serial port"), (9, "Parallel"), (21, "Firewire"), (25, "Modem"), (33, "8251 Compatible"),
];

fn raw(table: &[(i64, &'static str)], key: &Value) -> Option<&'static str> {
    name_of(table, key)
}

// ---------------------------------------------------------------------------
//  Shared facts
// ---------------------------------------------------------------------------
fn computer_type(d: &D) -> Option<String> {
    let (enc, cs) = (d.first("enclosure"), d.first("cs"));
    let types = enc.list("ChassisTypes");
    let mut kind = types.first().and_then(|t| raw(CHASSIS, t));
    if kind.is_none() {
        kind = raw(PC_TYPE, cs.g("PCSystemType"));
    }
    let st = cs.s("SystemType").filter(|s| !s.is_empty());
    match (kind, st) {
        (Some(k), Some(st)) => Some(format!("{} ({})", tr!(k), st)),
        (Some(k), None) => Some(tr!(k)),
        (None, st) => st,
    }
}

fn os_name(d: &D) -> Option<String> {
    let caption = clean(d.first("os").g("Caption"));
    let disp = d.obj("winver").s("display").filter(|s| !s.is_empty());
    match (caption, disp) {
        (Some(c), Some(v)) => Some(format!("{c} {v}")),
        (c, _) => c,
    }
}

fn os_build(d: &D) -> Option<String> {
    let v = d.first("os").s("Version").filter(|s| !s.is_empty());
    let ubr = d.obj("winver").g("ubr");
    match (v, ubr) {
        (Some(v), u) if !u.is_null() => Some(format!("{v}.{}", py_str(u).unwrap_or_default())),
        (v, _) => v,
    }
}

fn cpu_name(d: &D) -> Option<String> {
    clean(d.obj("cpureg").g("name")).or_else(|| clean(d.first("cpu").g("Name")))
}

fn mem_modules<'a>(d: &'a D) -> Vec<&'a Value> {
    d.rows("mem").iter().filter(|m| m.t("Capacity")).collect()
}

fn num(v: &Value) -> Option<f64> {
    as_f64(v).or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn mem_installed(d: &D) -> Option<f64> {
    let mods = mem_modules(d);
    if !mods.is_empty() {
        return Some(mods.iter().filter_map(|m| num(m.g("Capacity"))).sum());
    }
    num(d.first("cs").g("TotalPhysicalMemory"))
}

fn mem_kind(d: &D) -> Option<String> {
    let mods = mem_modules(d);
    let mut kinds: Vec<&str> = mods.iter().filter_map(|m| raw(MEM_TYPE, m.g("SMBIOSMemoryType"))).collect();
    kinds.sort();
    kinds.dedup();
    let speed = mods.iter().filter_map(|m| m.i("Speed")).max().unwrap_or(0);
    if !kinds.is_empty() && speed != 0 {
        return Some(format!("{}-{}", kinds.join("/"), speed));
    }
    if kinds.is_empty() { None } else { Some(kinds.join("/")) }
}

fn gpu_vram<'a>(d: &'a D, g: &'a Value) -> &'a Value {
    let name = g.s("Name").unwrap_or_else(|| "None".into());
    match d.obj("vram").get(&name) {
        Some(v) if truthy(v) => v,
        _ => g.g("AdapterRAM"),
    }
}

fn gpu_mode(g: &Value) -> Option<String> {
    if !g.t("CurrentHorizontalResolution") {
        return None;
    }
    Some(format!(
        "{} x {}, {} {}, {} {}",
        or_none(g.s("CurrentHorizontalResolution")),
        or_none(g.s("CurrentVerticalResolution")),
        or_none(g.s("CurrentBitsPerPixel")),
        tr!("bit"),
        or_none(g.s("CurrentRefreshRate")),
        tr!("Hz")
    ))
}

struct Monitor {
    name: String,
    vendor: Option<String>,
    product: Option<String>,
    serial: Option<String>,
    made: Option<String>,
    size: Option<String>,
    input: Option<String>,
    pnp: String,
}

fn monitors(d: &D) -> Vec<Monitor> {
    let params: HashMap<String, &Value> =
        d.rows("monitor_params").iter().map(|p| (p.s("InstanceName").unwrap_or_default(), p)).collect();
    let empty = Value::Object(Map::new());
    let mut out = Vec::new();
    for m in d.rows("monitor_id") {
        let p = params.get(&m.s("InstanceName").unwrap_or_default()).copied().unwrap_or(&empty);
        let (w, h) = (num(p.g("MaxHorizontalImageSize")), num(p.g("MaxVerticalImageSize")));
        let size = match (w, h) {
            (Some(w), Some(h)) if w != 0.0 && h != 0.0 => Some(format!(
                "{} x {} {} ({:.1}\")",
                py_str(p.g("MaxHorizontalImageSize")).unwrap_or_default(),
                py_str(p.g("MaxVerticalImageSize")).unwrap_or_default(),
                tr!("cm"),
                (w * w + h * h).sqrt() / 2.54
            )),
            _ => None,
        };
        let made = if m.t("YearOfManufacture") {
            Some(format!("{} {} / {}", tr!("Week"), or_none(m.s("WeekOfManufacture")), or_none(m.s("YearOfManufacture"))))
        } else {
            None
        };
        let name = collect::wmi_chars(m.g("UserFriendlyName"));
        let inst = m.s("InstanceName").unwrap_or_default();
        out.push(Monitor {
            name: if name.is_empty() { tr!("Monitor") } else { name },
            vendor: Some(collect::wmi_chars(m.g("ManufacturerName"))),
            product: Some(collect::wmi_chars(m.g("ProductCodeID"))),
            serial: clean_str(&collect::wmi_chars(m.g("SerialNumberID"))),
            made,
            size,
            input: lookup(VIDEO_INPUT, p.g("VideoInputType")),
            pnp: inst.rsplit_once('_').map(|(a, _)| a.to_string()).unwrap_or(inst),
        });
    }
    if out.is_empty() {
        for m in d.rows("desktopmon") {
            let pnp = m.s("PNPDeviceID").unwrap_or_default();
            let parts: Vec<&str> = pnp.split('\\').collect();
            let vendor = if parts.len() >= 2 { Some(parts[1].chars().take(3).collect::<String>()) } else { None };
            let product = vendor.as_ref().map(|_| parts[1].chars().skip(3).collect::<String>());
            out.push(Monitor {
                name: clean(m.g("Name")).unwrap_or_else(|| tr!("Monitor")),
                vendor,
                product,
                serial: None,
                made: None,
                size: None,
                input: None,
                pnp,
            });
        }
    }
    out
}

/// Win32_DiskDrive merged with MSFT_PhysicalDisk (bus, SSD/HDD, health).
fn disk_details<'a>(d: &'a D) -> Vec<(&'a Value, Option<&'a Value>)> {
    let phys: HashMap<String, &Value> =
        d.rows("physdisk").iter().map(|p| (py_str(p.g("DeviceId")).unwrap_or_else(|| "None".into()), p)).collect();
    let mut disks: Vec<&Value> = d.rows("disk").iter().collect();
    disks.sort_by_key(|x| x.i("Index").unwrap_or(0));
    disks
        .into_iter()
        .map(|disk| (disk, phys.get(&py_str(disk.g("Index")).unwrap_or_else(|| "None".into())).copied()))
        .collect()
}

fn primary_nic<'a>(d: &'a D) -> &'a Value {
    static EMPTY: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    let confs = d.rows("nicconf");
    confs.iter().find(|c| c.t("DefaultIPGateway")).or(confs.first()).unwrap_or_else(|| EMPTY.get_or_init(|| Value::Object(Map::new())))
}

fn strs(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(py_str).collect(),
        Value::Null => vec![],
        other => py_str(other).into_iter().collect(),
    }
}

fn ipv4(conf: &Value) -> Vec<String> {
    strs(conf.g("IPAddress")).into_iter().filter(|a| a.contains('.')).collect()
}

fn ipv6(conf: &Value) -> Vec<String> {
    strs(conf.g("IPAddress")).into_iter().filter(|a| a.contains(':')).collect()
}

fn joined(v: Vec<String>) -> Option<String> {
    let s = v.join(", ");
    if s.is_empty() { None } else { Some(s) }
}

/// SecurityCenter2 productState -> (enabled, up to date).
fn av_state(state: &Value) -> (Option<bool>, Option<bool>) {
    match state {
        Value::Number(n) if n.is_i64() || n.is_u64() => {
            let s = as_i64(state).unwrap_or(0);
            (Some(matches!((s >> 12) & 0xF, 1 | 3)), Some((s >> 4) & 0xF == 0))
        }
        _ => (None, None),
    }
}

fn power_scheme(d: &D) -> Option<String> {
    let raw = d.rows("powerscheme").iter().map(|x| py_str(x).unwrap_or_else(|| "None".into())).collect::<Vec<_>>().join(" ");
    let open = raw.rfind('(')?;
    let close = raw.rfind(')').unwrap_or(raw.len());
    if close > open { Some(raw[open + 1..close].to_string()) } else { Some(String::new()) }
}

fn now() -> chrono::NaiveDateTime {
    Local::now().naive_local()
}

fn since(dt: Option<chrono::NaiveDateTime>) -> Option<f64> {
    dt.map(|b| (now() - b).num_milliseconds() as f64 / 1000.0)
}

// ---------------------------------------------------------------------------
//  Computer
// ---------------------------------------------------------------------------
fn page_summary(d: &D) -> Spec {
    let (cs, o, board, bios, cpu) = (d.first("cs"), d.first("os"), d.first("board"), d.first("bios"), d.first("cpu"));
    let boot = collect::cim_date(o.g("LastBootUpTime"));
    let computer = vec![
        it(tr!("Computer type"), computer_type(d)),
        it(tr!("Operating system"), os_name(d)),
        it(tr!("OS version"), os_build(d)),
        it(tr!("Computer name"), cs.s("Name")),
        it(tr!("User name"), cs.s("UserName").filter(|s| !s.is_empty()).or_else(|| std::env::var("USERNAME").ok())),
        it(tr!("Domain / workgroup"), cs.s("Domain")),
        it(tr!("Date / time"), fdatetime(Some(now()))),
        it(tr!("Uptime"), fdur(since(boot))),
    ];
    let mut mem_text = fmb(mem_installed(d));
    if let (Some(m), Some(k)) = (&mem_text, mem_kind(d)) {
        mem_text = Some(format!("{m}  ({k})"));
    }
    let bios_date = fdate(collect::cim_date(bios.g("ReleaseDate")));
    let cpu_type = if cpu.t("MaxClockSpeed") {
        Some(format!("{}, {} {}", or_none(cpu_name(d)), or_none(cpu.s("MaxClockSpeed")), tr!("MHz")))
    } else {
        cpu_name(d)
    };
    let motherboard = vec![
        it(tr!("CPU type"), cpu_type),
        it(tr!("Motherboard name"), clean_str(&format!("{} {}", clean(board.g("Manufacturer")).unwrap_or_default(), clean(board.g("Product")).unwrap_or_default()))),
        it(tr!("System memory"), mem_text),
        it(tr!("BIOS type"), clean_str(&format!(
            "{} {}{}",
            clean(bios.g("Manufacturer")).unwrap_or_default(),
            bios.s("SMBIOSBIOSVersion").unwrap_or_default(),
            bios_date.map(|d| format!(" ({d})")).unwrap_or_default()
        ))),
    ];
    let mut display: Vec<Item> = d
        .rows("gpu")
        .iter()
        .map(|g| {
            let v = gpu_vram(d, g);
            let name = g.s("Name");
            it(tr!("Video adapter"), if truthy(v) { Some(format!("{}  ({})", or_none(name), fsize_v(v, 0).unwrap_or_default())) } else { name })
        })
        .collect();
    display.extend(monitors(d).into_iter().map(|m| it(tr!("Monitor"), Some(m.name))));
    let desk = d.obj("desktop");
    if desk.t("width") {
        display.push(it(tr!("Desktop resolution"), Some(format!("{} x {}, {} {}", or_none(desk.s("width")), or_none(desk.s("height")), or_none(desk.s("refresh")), tr!("Hz")))));
    }
    let multimedia: Vec<Item> = d.rows("sound").iter().map(|s| it(tr!("Audio adapter"), s.s("Name"))).collect();
    let mut storage = Vec::new();
    for (disk, p) in disk_details(d) {
        let bus = p.and_then(|p| raw(BUS_TYPE, p.g("BusType")).map(String::from)).or_else(|| disk.s("InterfaceType"));
        let media = p.and_then(|p| raw(DISK_MEDIA, p.g("MediaType")).map(String::from));
        let extra = [fsize_v(disk.g("Size"), 0), bus, media].into_iter().flatten().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(", ");
        storage.push(it(tr!("Disk drive"), Some(format!("{}  ({extra})", or_none(clean(disk.g("Model")))))));
    }
    storage.extend(d.rows("optical").iter().map(|c| it(tr!("Optical drive"), c.s("Name"))));
    let health: Vec<Option<&str>> = disk_details(d).iter().filter_map(|(_, p)| p.map(|p| raw(HEALTH, p.g("HealthStatus")))).collect();
    if !health.is_empty() {
        storage.push(it(tr!("Disk health"), Some(if health.iter().all(|h| *h == Some("Healthy")) { tr!("OK") } else { tr!("Check the Physical Drives page") })));
    }
    let (mut parts, mut total, mut free) = (Vec::new(), 0.0, 0.0);
    for ld in d.rows("ldisk") {
        if ld.i("DriveType") == Some(3) && ld.t("Size") {
            let size = num(ld.g("Size")).unwrap_or(0.0);
            let f = num(ld.g("FreeSpace")).unwrap_or(0.0);
            total += size;
            free += f;
            parts.push(it(
                format!("{} ({})", or_none(ld.s("DeviceID")), or_none(ld.s("FileSystem"))),
                Some(format!("{} ({} {})", fsize(size, 1), fsize_v(ld.g("FreeSpace"), 1).unwrap_or_else(|| "None".into()), tr!("free"))),
            ));
        }
    }
    if !parts.is_empty() {
        parts.push(it(tr!("Total size"), Some(format!("{} ({} {})", fsize(total, 1), fsize(free, 1), tr!("free")))));
    }
    let mut inputs: Vec<Item> = d
        .rows("keyboard")
        .iter()
        .map(|k| it(tr!("Keyboard"), k.s("Description").filter(|s| !s.is_empty()).or_else(|| k.s("Name"))))
        .collect();
    inputs.extend(d.rows("mouse").iter().map(|m| it(tr!("Mouse"), m.s("Name"))));
    let conf = primary_nic(d);
    let mut network = vec![it(tr!("Primary IP address"), joined(ipv4(conf))), it(tr!("Primary MAC address"), conf.s("MACAddress"))];
    network.extend(d.rows("nic").iter().map(|n| it(tr!("Network adapter"), n.s("Name"))));
    let mut periph: Vec<Item> = d.rows("usb").iter().map(|u| it(tr!("USB controller"), u.s("Name"))).collect();
    periph.extend(d.rows("printer").iter().map(|p| it(tr!("Printer"), p.s("Name"))));
    periph.extend(d.rows("battery").iter().map(|b| it(tr!("Battery"), b.s("Name"))));
    Spec::Fields(vec![
        sec(tr!("Computer"), "computer", computer),
        sec(tr!("Motherboard"), "developer_board", motherboard),
        sec(tr!("Display"), "monitor", display),
        sec(tr!("Multimedia"), "speaker", multimedia),
        sec(tr!("Storage"), "storage", storage),
        sec(tr!("Partitions"), "pie_chart_outline", parts),
        sec(tr!("Input"), "keyboard", inputs),
        sec(tr!("Network"), "lan", network),
        sec(tr!("Peripherals"), "usb", periph),
    ])
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

fn page_computer_name(d: &D) -> Spec {
    let (n, cs) = (d.obj("names"), d.first("cs"));
    let part = cs.b("PartOfDomain");
    Spec::Fields(vec![
        sec(tr!("Computer name"), "badge", vec![
            it(tr!("NetBIOS name"), n.s("netbios")),
            it(tr!("DNS host name"), n.s("dns_host")),
            it(tr!("DNS domain"), n.s("dns_domain")),
            it(tr!("Fully qualified DNS name"), n.s("dns_full")),
            it(tr!("Physical NetBIOS name"), n.s("physical_netbios")),
        ]),
        sec(tr!("Network membership"), "groups", vec![
            it(tr!("Member of a domain"), yesno(opt_bool(cs.g("PartOfDomain")))),
            it(tr!("Domain"), if part == Some(true) { cs.s("Domain") } else { None }),
            it(tr!("Workgroup"), cs.s("Workgroup")),
            it(tr!("Logon domain"), env("USERDOMAIN")),
            it(tr!("Logon server"), env("LOGONSERVER").map(|s| s.trim_start_matches('\\').to_string()).filter(|s| !s.is_empty())),
            it(tr!("User name"), env("USERNAME")),
        ]),
    ])
}

fn page_dmi(d: &D) -> Spec {
    let (bios, csp, cs) = (d.first("bios"), d.first("csp"), d.first("cs"));
    let (board, enc, arr) = (d.first("board"), d.first("enclosure"), d.first("memarr"));
    let cpu = d.first("cpu");
    let sm = if bios.g("SMBIOSMajorVersion").is_null() { None } else { Some(format!("{}.{}", or_none(bios.s("SMBIOSMajorVersion")), or_none(bios.s("SMBIOSMinorVersion")))) };
    let ecm = bios.g("EmbeddedControllerMajorVersion");
    let ec = if ecm.is_null() || as_i64(ecm) == Some(255) { None } else { Some(format!("{}.{}", or_none(py_str(ecm)), or_none(bios.s("EmbeddedControllerMinorVersion")))) };
    let chassis = enc.list("ChassisTypes").first().cloned().unwrap_or(Value::Null);
    let pick = |a: &Value, b: &Value| if truthy(a) { a.clone() } else { b.clone() };
    let mut sections = vec![
        sec(tr!("BIOS"), "settings_applications", vec![
            it(tr!("Vendor"), clean(bios.g("Manufacturer"))),
            it(tr!("Version"), bios.s("SMBIOSBIOSVersion")),
            it(tr!("Release date"), fdate(collect::cim_date(bios.g("ReleaseDate")))),
            it(tr!("SMBIOS version"), sm),
            it(tr!("Embedded controller firmware"), ec),
        ]),
        sec(tr!("System"), "computer", vec![
            it(tr!("Manufacturer"), clean(&pick(csp.g("Vendor"), cs.g("Manufacturer")))),
            it(tr!("Product"), clean(&pick(csp.g("Name"), cs.g("Model")))),
            it(tr!("Version"), clean(csp.g("Version"))),
            it(tr!("Family"), clean(cs.g("SystemFamily"))),
            it(tr!("SKU"), clean(csp.g("SKUNumber"))),
            it(tr!("Serial number"), clean(csp.g("IdentifyingNumber"))),
            it(tr!("UUID"), clean(csp.g("UUID"))),
        ]),
        sec(tr!("Motherboard"), "developer_board", vec![
            it(tr!("Manufacturer"), clean(board.g("Manufacturer"))),
            it(tr!("Product"), clean(board.g("Product"))),
            it(tr!("Version"), clean(board.g("Version"))),
            it(tr!("Serial number"), clean(board.g("SerialNumber"))),
        ]),
        sec(tr!("Chassis"), "desktop_windows", vec![
            it(tr!("Type"), lookup(CHASSIS, &chassis)),
            it(tr!("Manufacturer"), clean(enc.g("Manufacturer"))),
            it(tr!("Version"), clean(enc.g("Version"))),
            it(tr!("Serial number"), clean(enc.g("SerialNumber"))),
            it(tr!("Asset tag"), clean(enc.g("SMBIOSAssetTag"))),
        ]),
        sec(tr!("Processor"), "memory", vec![
            it(tr!("Name"), cpu_name(d)),
            it(tr!("Manufacturer"), cpu.s("Manufacturer")),
            it(tr!("Socket"), cpu.s("SocketDesignation")),
            it(tr!("External clock"), fmhz_v(cpu.g("ExtClock"))),
            it(tr!("Maximum clock"), fmhz_v(cpu.g("MaxClockSpeed"))),
            it(tr!("Status"), cpu.s("Status")),
        ]),
        sec(tr!("Memory array"), "view_module", vec![
            it(tr!("Maximum capacity"), if arr.t("MaxCapacityEx") { Some(fsize(num(arr.g("MaxCapacityEx")).unwrap_or(0.0) * 1024.0, 0)) } else { None }),
            it(tr!("Memory slots"), arr.s("MemoryDevices")),
            it(tr!("Error correction"), lookup(ECC, arr.g("MemoryErrorCorrection"))),
        ]),
    ];
    for m in d.rows("mem") {
        sections.push(sec(format!("{}: {}", tr!("Memory device"), or_none(m.s("DeviceLocator"))), "view_module", vec![
            it(tr!("Bank"), m.s("BankLabel")),
            it(tr!("Size"), fmb_v(m.g("Capacity"))),
            it(tr!("Type"), lookup(MEM_TYPE, m.g("SMBIOSMemoryType"))),
            it(tr!("Speed"), if m.t("Speed") { Some(format!("{} MT/s", or_none(m.s("Speed")))) } else { None }),
            it(tr!("Manufacturer"), clean(m.g("Manufacturer"))),
            it(tr!("Part number"), clean(m.g("PartNumber"))),
        ]));
    }
    let caches: Vec<Item> = d
        .rows("cache")
        .iter()
        .map(|c| {
            let purpose = c.s("Purpose").unwrap_or_default();
            let level = purpose.split(' ').next().unwrap_or("").to_string();
            it(if level.is_empty() { tr!("Cache") } else { level }, Some(fsize(num(c.g("InstalledSize")).unwrap_or(0.0) * 1024.0, 0)))
        })
        .collect();
    sections.push(sec(tr!("Cache"), "layers", caches));
    let slots: Vec<Item> = d.rows("slot").iter().map(|s| it(s.s("SlotDesignation").unwrap_or_else(|| "None".into()), lookup(SLOT_USAGE, s.g("CurrentUsage")))).collect();
    sections.push(sec(tr!("System slots"), "view_column", slots));
    let mut ports = Vec::new();
    for p in d.rows("port") {
        if let Some(name) = clean(p.g("ExternalReferenceDesignator")).or_else(|| clean(p.g("InternalReferenceDesignator"))) {
            ports.push(it(name, lookup(PORT_TYPE, p.g("PortType"))));
        }
    }
    sections.push(sec(tr!("Port connectors"), "settings_input_hdmi", ports));
    Spec::Fields(sections)
}

fn page_power(d: &D) -> Spec {
    let pw = d.obj("power");
    let life = pw.f("life");
    let no_battery = pw.t("no_battery");
    let general = vec![
        it(tr!("Power scheme"), power_scheme(d)),
        it(tr!("AC line status"), pw.b("ac").map(|ac| if ac { tr!("Online") } else { tr!("On battery") })),
        it(tr!("Battery status"), if no_battery { Some(tr!("No battery")) } else { pw.s("percent").map(|p| format!("{p} %")) }),
        it(tr!("Remaining battery life"), life.filter(|l| *l != 0.0).and_then(|l| fdur(Some(l)))),
        it(tr!("Battery saver"), if no_battery { None } else { onoff(pw.b("saver")) }),
        it(tr!("Hibernation"), onoff(opt_bool(pw.g("hibernate")))),
        it(tr!("Fast startup"), onoff(opt_bool(pw.g("fast_startup")))),
    ];
    let mut sections = vec![sec(tr!("Power management"), "power", general)];
    let (st, full, cycle) = (d.first("battery_static"), d.first("battery_full"), d.first("battery_cycle"));
    for b in d.rows("battery") {
        let (design, cap) = (num(st.g("DesignedCapacity")).filter(|x| *x != 0.0), num(full.g("FullChargedCapacity")).filter(|x| *x != 0.0));
        let wear = match (design, cap) {
            (Some(de), Some(c)) => Some(format!("{:.0} %", (100.0 - c / de * 100.0).max(0.0))),
            _ => None,
        };
        let dv = num(b.g("DesignVoltage")).filter(|v| *v != 0.0);
        sections.push(sec(tr!("Battery"), "battery_full", vec![
            it(tr!("Name"), b.s("Name").filter(|s| !s.is_empty()).or_else(|| st.s("DeviceName"))),
            it(tr!("Manufacturer"), clean(st.g("ManufactureName"))),
            it(tr!("Serial number"), clean(st.g("SerialNumber"))),
            it(tr!("Chemistry"), lookup(CHEMISTRY, b.g("Chemistry"))),
            (tr!("Charge level"), pct_bar(num(b.g("EstimatedChargeRemaining")))),
            it(tr!("Designed capacity"), design.map(|_| format!("{} mWh", or_none(st.s("DesignedCapacity"))))),
            it(tr!("Full charge capacity"), cap.map(|_| format!("{} mWh", or_none(full.s("FullChargedCapacity"))))),
            it(tr!("Wear level"), wear),
            it(tr!("Charge cycles"), cycle.s("CycleCount").filter(|_| cycle.t("CycleCount"))),
            it(tr!("Design voltage"), dv.map(|v| format!("{:.2} V", v / 1000.0))),
        ]));
    }
    Spec::Fields(sections)
}

fn page_sensor(d: &D) -> Spec {
    let Some(s) = d.live else {
        return Spec::Fields(vec![sec(tr!("Sensor"), "thermostat", vec![it(tr!("Status"), Some(tr!("Reading…")))])]);
    };
    let mut cpu = vec![(tr!("CPU usage"), pct_bar(Some(s.cpu_total)))];
    cpu.extend(s.cpu_per.iter().enumerate().map(|(i, v)| (format!("{} #{}", tr!("CPU"), i + 1), pct_bar(Some(*v)))));
    let temps = match d.zones {
        Some(z) if !z.is_empty() => z.iter().map(|(name, c)| it(name.clone(), Some(format!("{c:.1} °C")))).collect(),
        Some(_) => vec![it(tr!("Temperatures"), Some(if d.admin { tr!("Not reported by the firmware") } else { tr!("Run as administrator to read the ACPI thermal zones") }))],
        None => vec![it(tr!("Temperatures"), Some(tr!("Reading…")))],
    };
    let mut sections = vec![
        sec(tr!("Temperatures"), "thermostat", temps),
        sec(tr!("CPU load"), "memory", cpu),
        sec(tr!("Clocks"), "speed", vec![it(tr!("CPU clock"), fmhz(s.freq)), it(tr!("Maximum clock"), fmhz(s.freq_max))]),
        sec(tr!("Memory"), "view_module", vec![
            (tr!("Memory usage"), pct_bar(Some(s.mem.percent))),
            it(tr!("Used memory"), Some(fsize(s.mem.used as f64, 1))),
            it(tr!("Available memory"), Some(fsize(s.mem.available as f64, 1))),
            (tr!("Page file usage"), pct_bar(Some(s.swap.percent))),
            it(tr!("Used page file"), Some(fsize(s.swap.used as f64, 1))),
        ]),
        sec(tr!("Disk activity"), "storage", vec![
            it(tr!("Read speed"), frate(Some(s.disk_read.unwrap_or(0.0)))),
            it(tr!("Write speed"), frate(Some(s.disk_write.unwrap_or(0.0)))),
        ]),
        sec(tr!("Network activity"), "lan", vec![
            it(tr!("Download"), frate(Some(s.net_recv.unwrap_or(0.0)))),
            it(tr!("Upload"), frate(Some(s.net_sent.unwrap_or(0.0)))),
        ]),
    ];
    if let Some(bat) = &s.battery {
        sections.push(sec(tr!("Battery"), "battery_full", vec![
            (tr!("Charge level"), pct_bar(Some(bat.percent))),
            it(tr!("AC line status"), Some(if bat.plugged { tr!("Online") } else { tr!("On battery") })),
            it(tr!("Remaining battery life"), bat.secsleft.filter(|s| *s > 0).and_then(|s| fdur(Some(s as f64)))),
        ]));
    }
    sections.push(sec(tr!("System"), "computer", vec![it(tr!("Processes"), Some(s.procs.to_string())), it(tr!("Uptime"), fdur(Some(s.uptime)))]));
    Spec::Fields(sections)
}

// ---------------------------------------------------------------------------
//  Motherboard
// ---------------------------------------------------------------------------
/// {"L1": bytes, ...} from Win32_CacheMemory, falling back to Win32_Processor.
fn cache_sizes(d: &D) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for c in d.rows("cache") {
        let purpose = c.s("Purpose").unwrap_or_default();
        let level = purpose.split(' ').next().unwrap_or("").to_string();
        if !level.is_empty() && c.t("InstalledSize") {
            *out.entry(level).or_insert(0.0) += num(c.g("InstalledSize")).unwrap_or(0.0) * 1024.0;
        }
    }
    let cpu = d.first("cpu");
    if !out.contains_key("L2") && cpu.t("L2CacheSize") {
        out.insert("L2".into(), num(cpu.g("L2CacheSize")).unwrap_or(0.0) * 1024.0);
    }
    if !out.contains_key("L3") && cpu.t("L3CacheSize") {
        out.insert("L3".into(), num(cpu.g("L3CacheSize")).unwrap_or(0.0) * 1024.0);
    }
    out
}

fn page_cpu(d: &D) -> Spec {
    let cpu = d.first("cpu");
    let live = d.live;
    let volt = cpu.g("CurrentVoltage");
    let voltage = match volt {
        Value::Number(_) => as_i64(volt).filter(|v| v & 0x7F != 0).map(|v| format!("{:.2} V", (v & 0x7F) as f64 / 10.0)),
        _ => None,
    };
    let current = live.and_then(|l| l.freq).filter(|f| *f != 0.0).or_else(|| num(cpu.g("CurrentClockSpeed")));
    let props = vec![
        it(tr!("CPU type"), cpu_name(d)),
        it(tr!("Vendor"), cpu.s("Manufacturer")),
        it(tr!("Description"), cpu.s("Description")),
        it(tr!("Socket"), cpu.s("SocketDesignation")),
        it(tr!("Cores"), cpu.s("NumberOfCores")),
        it(tr!("Threads"), cpu.s("NumberOfLogicalProcessors")),
        it(tr!("Base clock"), fmhz_v(cpu.g("MaxClockSpeed"))),
        it(tr!("Current clock"), fmhz(current)),
        it(tr!("Bus clock"), fmhz_v(cpu.g("ExtClock"))),
        it(tr!("Core voltage"), voltage),
    ];
    let cache: Vec<Item> = cache_sizes(d).into_iter().map(|(k, v)| it(format!("{} {}", tr!("Cache"), k), Some(fsize(v, 0)))).collect();
    let arch = vec![
        it(tr!("Architecture"), lookup(CPU_ARCH, cpu.g("Architecture"))),
        it(tr!("Address width"), if cpu.t("AddressWidth") { Some(format!("{} {}", or_none(cpu.s("AddressWidth")), tr!("bit"))) } else { None }),
        it(tr!("Virtualization"), supported(opt_bool(cpu.g("VMMonitorModeExtensions")))),
        it(tr!("Virtualization in firmware"), onoff(opt_bool(cpu.g("VirtualizationFirmwareEnabled")))),
        it(tr!("SLAT"), supported(opt_bool(cpu.g("SecondLevelAddressTranslationExtensions")))),
        it(tr!("Hypervisor present"), yesno(opt_bool(d.first("cs").g("HypervisorPresent")))),
    ];
    let load: Vec<Item> = live
        .map(|l| l.cpu_per.iter().enumerate().map(|(i, v)| (format!("{} #{}", tr!("CPU"), i + 1), pct_bar(Some(*v)))).collect())
        .unwrap_or_default();
    Spec::Fields(vec![
        sec(tr!("CPU properties"), "memory", props),
        sec(tr!("Cache"), "layers", cache),
        sec(tr!("Architecture"), "account_tree", arch),
        sec(tr!("CPU utilization"), "show_chart", load),
    ])
}

fn page_cpuid(d: &D) -> Spec {
    let (reg, cpu) = (d.obj("cpureg"), d.first("cpu"));
    let ident = reg.s("identifier").filter(|s| !s.is_empty()).or_else(|| cpu.s("Description")).unwrap_or_default();
    let parts: Vec<&str> = ident.split_whitespace().collect();
    let mut fam: HashMap<String, String> = HashMap::new();
    for i in 0..parts.len().saturating_sub(1) {
        let k = parts[i].to_lowercase();
        if ["family", "model", "stepping"].contains(&k.as_str()) {
            fam.insert(k, parts[i + 1].to_string());
        }
    }
    let features: Vec<Item> = d
        .obj("cpu_features")
        .as_array()
        .map(|a| a.iter().map(|f| it(f[0].as_str().unwrap_or("").to_string(), supported(f[1].as_bool()))).collect())
        .unwrap_or_default();
    Spec::Fields(vec![
        sec(tr!("CPUID properties"), "fingerprint", vec![
            it(tr!("Vendor string"), reg.s("vendor")),
            it(tr!("CPU name string"), cpu_name(d)),
            it(tr!("Family"), fam.get("family").cloned()),
            it(tr!("Model"), fam.get("model").cloned()),
            it(tr!("Stepping"), fam.get("stepping").cloned()),
            it(tr!("Processor ID"), cpu.s("ProcessorId")),
            it(tr!("Revision"), cpu.s("Revision")),
            it(tr!("Registry clock"), fmhz_v(reg.g("mhz"))),
        ]),
        sec(tr!("Instruction set"), "code", features),
    ])
}

fn page_board(d: &D) -> Spec {
    let (board, cs, bios) = (d.first("board"), d.first("cs"), d.first("bios"));
    let mut bridges: Vec<String> = Vec::new();
    for p in d.rows("pnp") {
        let name = p.s("Name").unwrap_or_default();
        if p.s("PNPClass").as_deref() == Some("System")
            && ["Root Complex", "Host Bridge", "Chipset", "SMBus", "LPC"].iter().any(|k| name.contains(k))
            && !bridges.contains(&name)
        {
            bridges.push(name);
        }
    }
    let slots = d.rows("slot");
    let used = slots.iter().filter(|s| s.i("CurrentUsage") == Some(4)).count();
    Spec::Fields(vec![
        sec(tr!("Motherboard properties"), "developer_board", vec![
            it(tr!("Manufacturer"), clean(board.g("Manufacturer"))),
            it(tr!("Model"), clean(board.g("Product"))),
            it(tr!("Version"), clean(board.g("Version"))),
            it(tr!("Serial number"), clean(board.g("SerialNumber"))),
        ]),
        sec(tr!("System"), "computer", vec![
            it(tr!("Manufacturer"), clean(cs.g("Manufacturer"))),
            it(tr!("Model"), clean(cs.g("Model"))),
            it(tr!("Computer type"), computer_type(d)),
        ]),
        sec(tr!("Chipset"), "hub", bridges.into_iter().map(|b| it(tr!("Device"), Some(b))).collect()),
        sec(tr!("Expansion"), "view_column", vec![
            it(tr!("System slots"), if slots.is_empty() { None } else { Some(format!("{} ({} {})", slots.len(), used, tr!("in use"))) }),
            it(tr!("Port connectors"), Some(d.rows("port").len()).filter(|n| *n > 0).map(|n| n.to_string())),
            it(tr!("Memory slots"), d.first("memarr").s("MemoryDevices")),
        ]),
        sec(tr!("BIOS"), "settings_applications", vec![
            it(tr!("Vendor"), clean(bios.g("Manufacturer"))),
            it(tr!("Version"), bios.s("SMBIOSBIOSVersion")),
        ]),
    ])
}

fn usage(total: f64, free: f64) -> Vec<Item> {
    let used = total - free;
    vec![
        it(tr!("Total"), fmb(Some(total * 1024.0))),
        it(tr!("Used"), fmb(Some(used * 1024.0))),
        it(tr!("Free"), fmb(Some(free * 1024.0))),
        (tr!("Utilization"), pct_bar(Some(used / total * 100.0))),
    ]
}

fn page_memory(d: &D) -> Spec {
    let (o, arr) = (d.first("os"), d.first("memarr"));
    let phys = match num(o.g("TotalVisibleMemorySize")).filter(|t| *t != 0.0) {
        Some(tot) => usage(tot, num(o.g("FreePhysicalMemory")).unwrap_or(0.0)),
        None => vec![],
    };
    let virt = match num(o.g("TotalVirtualMemorySize")).filter(|t| *t != 0.0) {
        Some(tot) => usage(tot, num(o.g("FreeVirtualMemory")).unwrap_or(0.0)),
        None => vec![],
    };
    let mut pages = Vec::new();
    for p in d.rows("pagefile") {
        pages.push(it(tr!("File"), p.s("Name")));
        pages.push(it(tr!("Allocated"), Some(format!("{} {}", or_none(p.s("AllocatedBaseSize")), tr!("MB")))));
        pages.push(it(tr!("Current usage"), Some(format!("{} {}", or_none(p.s("CurrentUsage")), tr!("MB")))));
        pages.push(it(tr!("Peak usage"), Some(format!("{} {}", or_none(p.s("PeakUsage")), tr!("MB")))));
    }
    let mods = mem_modules(d);
    let slots_text = if arr.t("MemoryDevices") {
        Some(format!("{} / {} {}", mods.len(), or_none(arr.s("MemoryDevices")), tr!("used")))
    } else if mods.is_empty() {
        None
    } else {
        Some(mods.len().to_string())
    };
    let slots = vec![
        it(tr!("Installed memory"), fmb(mem_installed(d))),
        it(tr!("Memory type"), mem_kind(d)),
        it(tr!("Memory slots"), slots_text),
        it(tr!("Maximum capacity"), if arr.t("MaxCapacityEx") { Some(fsize(num(arr.g("MaxCapacityEx")).unwrap_or(0.0) * 1024.0, 0)) } else { None }),
        it(tr!("Error correction"), lookup(ECC, arr.g("MemoryErrorCorrection"))),
    ];
    Spec::Fields(vec![
        sec(tr!("Physical memory"), "view_module", phys),
        sec(tr!("Virtual memory"), "swap_horiz", virt),
        sec(tr!("Page file"), "description", pages),
        sec(tr!("Memory slots"), "view_column", slots),
    ])
}

fn page_spd(d: &D) -> Spec {
    let mut sections = Vec::new();
    for m in d.rows("mem") {
        let title = [m.s("DeviceLocator"), clean(m.g("Manufacturer")), clean(m.g("PartNumber"))]
            .into_iter()
            .flatten()
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let (dw, tw) = (num(m.g("DataWidth")).filter(|x| *x != 0.0), num(m.g("TotalWidth")).filter(|x| *x != 0.0));
        let volt = num(m.g("ConfiguredVoltage")).filter(|v| *v != 0.0);
        sections.push(sec(title, "view_module", vec![
            it(tr!("Module size"), fmb_v(m.g("Capacity"))),
            it(tr!("Memory type"), lookup(MEM_TYPE, m.g("SMBIOSMemoryType"))),
            it(tr!("Form factor"), lookup(FORM_FACTOR, m.g("FormFactor"))),
            it(tr!("Rated speed"), if m.t("Speed") { Some(format!("{} MT/s", or_none(m.s("Speed")))) } else { None }),
            it(tr!("Configured speed"), if m.t("ConfiguredClockSpeed") { Some(format!("{} MT/s", or_none(m.s("ConfiguredClockSpeed")))) } else { None }),
            it(tr!("Manufacturer"), clean(m.g("Manufacturer"))),
            it(tr!("Part number"), clean(m.g("PartNumber"))),
            it(tr!("Serial number"), clean(m.g("SerialNumber"))),
            it(tr!("Bank"), m.s("BankLabel")),
            it(tr!("Slot"), m.s("DeviceLocator")),
            it(tr!("Rank"), m.s("Rank").filter(|_| m.t("Rank"))),
            it(tr!("Data width"), dw.map(|_| format!("{} {}", or_none(m.s("DataWidth")), tr!("bit")))),
            it(tr!("ECC"), match (dw, tw) { (Some(dw), Some(tw)) => yesno(Some(tw > dw)), _ => None }),
            it(tr!("Voltage"), volt.map(|v| format!("{:.3} V", v / 1000.0))),
        ]));
    }
    if sections.is_empty() {
        sections = vec![sec(tr!("SPD"), "view_module", vec![it(tr!("Memory modules"), Some(tr!("Not reported")))])];
    }
    Spec::Fields(sections)
}

fn page_bios(d: &D) -> Spec {
    let (bios, fw) = (d.first("bios"), d.obj("firmware"));
    let sbm = bios.g("SystemBiosMajorVersion");
    let sysv = if sbm.is_null() || as_i64(sbm) == Some(255) { None } else { Some(format!("{}.{}", or_none(py_str(sbm)), or_none(bios.s("SystemBiosMinorVersion")))) };
    let smb = if bios.g("SMBIOSMajorVersion").is_null() { None } else { Some(format!("{}.{}", or_none(bios.s("SMBIOSMajorVersion")), or_none(bios.s("SMBIOSMinorVersion")))) };
    Spec::Fields(vec![
        sec(tr!("BIOS properties"), "settings_applications", vec![
            it(tr!("Vendor"), clean(bios.g("Manufacturer"))),
            it(tr!("Version"), bios.s("SMBIOSBIOSVersion")),
            it(tr!("Version string"), clean(bios.g("Version"))),
            it(tr!("Release date"), fdate(collect::cim_date(bios.g("ReleaseDate")))),
            it(tr!("System BIOS version"), sysv),
            it(tr!("SMBIOS version"), smb),
            it(tr!("Serial number"), clean(bios.g("SerialNumber"))),
        ]),
        sec(tr!("Firmware"), "security", vec![
            it(tr!("Boot mode"), fw.s("type")),
            it(tr!("Secure Boot"), onoff(fw.b("secure_boot"))),
        ]),
    ])
}

// ---------------------------------------------------------------------------
//  Operating system
// ---------------------------------------------------------------------------
fn page_os(d: &D) -> Spec {
    let (o, wv, tz) = (d.first("os"), d.obj("winver"), d.first("timezone"));
    let boot = collect::cim_date(o.g("LastBootUpTime"));
    Spec::Fields(vec![
        sec(tr!("Operating system properties"), "window", vec![
            it(tr!("Name"), clean(o.g("Caption"))),
            it(tr!("Edition"), wv.s("edition")),
            it(tr!("Version"), wv.s("display")),
            it(tr!("Build"), os_build(d)),
            it(tr!("Architecture"), o.s("OSArchitecture")),
            it(tr!("Install date"), fdatetime(collect::cim_date(o.g("InstallDate")))),
            it(tr!("Registered owner"), clean(o.g("RegisteredUser"))),
            it(tr!("Registered organization"), clean(o.g("Organization"))),
            it(tr!("Product ID"), wv.s("product_id")),
        ]),
        sec(tr!("Folders"), "folder", vec![
            it(tr!("Windows folder"), o.s("WindowsDirectory")),
            it(tr!("System folder"), o.s("SystemDirectory")),
            it(tr!("System drive"), o.s("SystemDrive")),
            it(tr!("Boot device"), o.s("BootDevice")),
            it(tr!("Temporary folder"), env("TEMP")),
        ]),
        sec(tr!("Locale"), "language", vec![
            it(tr!("Locale"), d.obj("regional").s("name")),
            it(tr!("Time zone"), tz.s("Caption")),
        ]),
        sec(tr!("Status"), "info_outline", vec![
            it(tr!("Last boot"), fdatetime(boot)),
            it(tr!("Uptime"), fdur(since(boot))),
            it(tr!("Processes"), o.s("NumberOfProcesses")),
            it(tr!("Data Execution Prevention"), supported(opt_bool(o.g("DataExecutionPrevention_Available")))),
            it(tr!("Encryption level"), if o.t("EncryptionLevel") { Some(format!("{} {}", or_none(o.s("EncryptionLevel")), tr!("bit"))) } else { None }),
        ]),
    ])
}

fn page_processes(d: &D) -> Spec {
    let rows = d
        .processes
        .iter()
        .map(|p| {
            let started = if p.started > 0.0 {
                chrono::DateTime::from_timestamp(p.started as i64, 0).map(|t| t.with_timezone(&Local).naive_local())
            } else {
                None
            };
            let user = p.user.rsplit('\\').next().unwrap_or("").to_string();
            (vec![
                cs(Some(p.name.clone())),
                cn(Some(p.pid.to_string()), p.pid as f64),
                cs(Some(user)),
                cn((p.mem > 0).then(|| fsize(p.mem as f64, 1)), p.mem as f64),
                cn(Some(p.threads.to_string()), p.threads as f64),
                cdate(fdatetime(started), p.started),
                cs(Some(p.exe.clone())),
            ], None)
        })
        .collect();
    table(&[("Process", 220), ("PID", 70), ("User", 130), ("Memory", 100), ("Threads", 70), ("Started", 150), ("Path", 0)], rows, false)
}

fn tr_s(v: Option<String>) -> String {
    tr!(&v.unwrap_or_default())
}

fn page_drivers(d: &D) -> Spec {
    let rows = d
        .rows("driver")
        .iter()
        .map(|r| (vec![
            cv(r.g("DisplayName")),
            cv(r.g("Name")),
            cs(Some(tr_s(r.s("State")))),
            cs(Some(tr_s(r.s("StartMode")))),
            cs(Some(tr_s(r.s("ServiceType")))),
            cv(r.g("PathName")),
        ], None))
        .collect();
    table(&[("Driver", 280), ("Name", 140), ("State", 100), ("Start mode", 100), ("Type", 130), ("File", 0)], rows, false)
}

pub const SERVICE_STATUS: &[(&str, &str)] = &[
    ("running", "Running"), ("stopped", "Stopped"), ("paused", "Paused"), ("start_pending", "Starting"),
    ("stop_pending", "Stopping"), ("continue_pending", "Resuming"), ("pause_pending", "Pausing"),
];
pub const SERVICE_START: &[(&str, &str)] = &[("automatic", "Automatic"), ("manual", "Manual"), ("disabled", "Disabled")];

pub fn map_name<'a>(table: &[(&str, &'a str)], key: &'a str) -> &'a str {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v).unwrap_or(key)
}

fn page_services(d: &D) -> Spec {
    let rows = d
        .services
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let pid = if s.pid != 0 { s.pid.to_string() } else { String::new() };
            (vec![
                cs(Some(s.display.clone())),
                cs(Some(s.name.clone())),
                cs(Some(tr!(map_name(SERVICE_STATUS, &s.status)))),
                cs(Some(tr!(map_name(SERVICE_START, &s.start)))),
                cs(Some(s.account.clone())),
                cs(Some(tr!(&s.sec_label))),
                cn(Some(pid), s.pid as f64),
            ], Some(i))
        })
        .collect();
    table(&[("Service", 300), ("Name", 170), ("Status", 110), ("Startup", 110), ("Account", 190), ("Privilege", 110), ("PID", 0)], rows, true)
}

fn page_uptime(d: &D) -> Spec {
    let o = d.first("os");
    let boot = collect::cim_date(o.g("LastBootUpTime"));
    let install = collect::cim_date(o.g("InstallDate"));
    let n = now();
    Spec::Fields(vec![
        sec(tr!("Current session"), "timer", vec![
            it(tr!("Current time"), fdatetime(Some(n))),
            it(tr!("Last boot"), fdatetime(boot)),
            it(tr!("Uptime"), fdur(since(boot))),
        ]),
        sec(tr!("Installation"), "event", vec![
            it(tr!("Install date"), fdatetime(install)),
            it(tr!("Windows age"), install.map(|i| format!("{} {}", (n - i).num_days(), tr!("days")))),
        ]),
    ])
}

// ---------------------------------------------------------------------------
//  Display / multimedia
// ---------------------------------------------------------------------------
fn not_found(title: String, icon: &'static str, status: &str) -> Spec {
    Spec::Fields(vec![sec(title, icon, vec![it(tr!("Status"), Some(tr!(status)))])])
}

fn page_gpu(d: &D) -> Spec {
    let sections: Vec<Section> = d
        .rows("gpu")
        .iter()
        .map(|g| {
            sec(g.s("Name").filter(|s| !s.is_empty()).unwrap_or_else(|| tr!("Video adapter")), "videogame_asset", vec![
                it(tr!("Adapter"), g.s("Name")),
                it(tr!("GPU"), g.s("VideoProcessor")),
                it(tr!("Vendor"), g.s("AdapterCompatibility")),
                it(tr!("Video memory"), fsize_v(gpu_vram(d, g), 0)),
                it(tr!("DAC type"), clean(g.g("AdapterDACType"))),
                it(tr!("Current mode"), gpu_mode(g)),
                it(tr!("Driver version"), g.s("DriverVersion")),
                it(tr!("Driver date"), fdate(collect::cim_date(g.g("DriverDate")))),
                it(tr!("Status"), g.s("Status")),
                it(tr!("Device ID"), g.s("PNPDeviceID")),
            ])
        })
        .collect();
    if sections.is_empty() { not_found(tr!("Video adapter"), "videogame_asset", "Not found") } else { Spec::Fields(sections) }
}

fn page_monitor(d: &D) -> Spec {
    let sections: Vec<Section> = monitors(d)
        .into_iter()
        .map(|m| {
            sec(m.name.clone(), "monitor", vec![
                it(tr!("Monitor name"), Some(m.name)),
                it(tr!("Manufacturer code"), m.vendor),
                it(tr!("Product code"), m.product),
                it(tr!("Serial number"), m.serial),
                it(tr!("Manufactured"), m.made),
                it(tr!("Maximum visible size"), m.size),
                it(tr!("Input type"), m.input),
                it(tr!("Device ID"), Some(m.pnp)),
            ])
        })
        .collect();
    if sections.is_empty() { not_found(tr!("Monitor"), "monitor", "Not found") } else { Spec::Fields(sections) }
}

fn page_desktop(d: &D) -> Spec {
    let k = d.obj("desktop");
    let virt = k.list("virtual");
    let light = |v: &Value| match as_i64(v) {
        Some(0) => Some(tr!("Dark")),
        Some(1) => Some(tr!("Light")),
        _ => None,
    };
    let dpi = k.f("dpi").filter(|x| *x != 0.0);
    Spec::Fields(vec![
        sec(tr!("Desktop"), "desktop_windows", vec![
            it(tr!("Resolution"), if k.t("width") { Some(format!("{} x {}", or_none(k.s("width")), or_none(k.s("height")))) } else { None }),
            it(tr!("Color depth"), if k.t("bpp") { Some(format!("{} {}", or_none(k.s("bpp")), tr!("bit"))) } else { None }),
            it(tr!("Refresh rate"), if k.t("refresh") { Some(format!("{} {}", or_none(k.s("refresh")), tr!("Hz"))) } else { None }),
            it(tr!("DPI"), dpi.map(|x| format!("{} ({} %)", x as i64, scope_common::palette::py_round(x / 96.0 * 100.0) as i64))),
            it(tr!("Monitors"), k.s("monitors")),
            it(tr!("Virtual desktop"), virt.first().filter(|v| truthy(v)).map(|w| format!("{} x {}", or_none(py_str(w)), or_none(virt.get(1).and_then(py_str))))),
        ]),
        sec(tr!("Appearance"), "palette", vec![
            it(tr!("App theme"), light(k.g("apps_light"))),
            it(tr!("System theme"), light(k.g("system_light"))),
            it(tr!("Transparency effects"), onoff(opt_bool(k.g("transparency")))),
            it(tr!("Animation effects"), onoff(opt_bool(k.g("animations")))),
            it(tr!("Font smoothing"), onoff(opt_bool(k.g("font_smoothing")))),
            it(tr!("ClearType"), onoff(opt_bool(k.g("cleartype")))),
            it(tr!("Wallpaper"), k.s("wallpaper").filter(|s| !s.is_empty())),
        ]),
    ])
}

fn page_fonts(d: &D) -> Spec {
    let rows = d.obj("fonts").as_array().map(|a| a.iter().map(|f| (vec![cv(f.g("name")), cv(f.g("type")), cv(f.g("file"))], None)).collect()).unwrap_or_default();
    table(&[("Font", 340), ("Type", 140), ("File", 0)], rows, false)
}

fn page_audio(d: &D) -> Spec {
    let sections: Vec<Section> = d
        .rows("sound")
        .iter()
        .map(|s| {
            sec(s.s("Name").unwrap_or_else(|| "None".into()), "speaker", vec![
                it(tr!("Device"), s.s("Name")),
                it(tr!("Manufacturer"), s.s("Manufacturer")),
                it(tr!("Status"), s.s("Status")),
                it(tr!("Device ID"), s.s("PNPDeviceID")),
            ])
        })
        .collect();
    if sections.is_empty() { not_found(tr!("Audio"), "speaker", "Not found") } else { Spec::Fields(sections) }
}

// ---------------------------------------------------------------------------
//  Storage
// ---------------------------------------------------------------------------
fn page_logical(d: &D) -> Spec {
    let rows = d
        .rows("ldisk")
        .iter()
        .map(|ld| {
            let size = num(ld.g("Size")).unwrap_or(0.0);
            let free = num(ld.g("FreeSpace")).unwrap_or(0.0);
            let pct = if size != 0.0 { Some(free / size * 100.0) } else { None };
            let shown = |v: f64| if size != 0.0 { fsize(v, 1) } else { String::new() };
            (vec![
                cv(ld.g("DeviceID")),
                cs(ld.s("VolumeName")),
                cs(lookup(DRIVE_TYPE, ld.g("DriveType"))),
                cs(ld.s("FileSystem")),
                cn(Some(shown(size)), size),
                cn(Some(shown(size - free)), size - free),
                cn(Some(shown(free)), free),
                cn(Some(pct.map(|p| format!("{p:.0} %")).unwrap_or_default()), pct.unwrap_or(0.0)),
                cs(ld.s("VolumeSerialNumber")),
            ], None)
        })
        .collect();
    table(&[("Drive", 60), ("Label", 140), ("Type", 120), ("File system", 90), ("Total", 100), ("Used", 100), ("Free", 100), ("Free %", 70), ("Serial number", 0)], rows, false)
}

/// Field / value rows of the drive counters; drives report only some of them.
pub fn disk_counters(admin: bool, health: Option<&Map<String, Value>>, index: &Value) -> Vec<Item> {
    if !admin {
        return vec![it(tr!("Drive counters"), Some(tr!("Run as administrator to see them.")))];
    }
    let key = py_str(index).unwrap_or_else(|| "None".into());
    let empty = Value::Object(Map::new());
    let c = health.and_then(|h| h.get(&key)).unwrap_or(&empty);
    let errors: Vec<Option<i64>> = ["ReadErrorsUncorrected", "WriteErrorsUncorrected"].iter().map(|k| c.i(k)).collect();
    let hottest = c.g("TemperatureMax");
    let hours = c.i("PowerOnHours");
    vec![
        it(tr!("Temperature"), if c.t("Temperature") { Some(format!("{} °C", or_none(c.s("Temperature")))) } else { None }),
        it(tr!("Maximum temperature"), if truthy(hottest) { Some(format!("{} °C", or_none(py_str(hottest)))) } else { None }),
        it(tr!("Wear"), if c.g("Wear").is_null() { None } else { Some(format!("{} %", or_none(c.s("Wear")))) }),
        it(tr!("Power-on time"), hours.map(|h| tr!("{n} h", n = scope_common::thousands(h)))),
        it(tr!("Read errors"), c.s("ReadErrorsTotal")),
        it(tr!("Write errors"), c.s("WriteErrorsTotal")),
        it(tr!("Uncorrected errors"), if errors.iter().any(|e| e.is_some()) { Some(errors.iter().flatten().sum::<i64>().to_string()) } else { None }),
    ]
}

fn page_physical(d: &D) -> Spec {
    let mut sections = Vec::new();
    for (disk, p) in disk_details(d) {
        let geo = if disk.t("TotalCylinders") {
            Some(format!("{} / {} / {}", or_none(disk.s("TotalCylinders")), or_none(disk.s("TotalHeads")), or_none(disk.s("SectorsPerTrack"))))
        } else {
            None
        };
        let empty = Value::Object(Map::new());
        let p = p.unwrap_or(&empty);
        let rpm = p.i("SpindleSpeed");
        let size = num(disk.g("Size")).filter(|s| *s != 0.0);
        let mut items = vec![
            it(tr!("Model"), clean(disk.g("Model"))),
            it(tr!("Capacity"), size.map(|s| format!("{} ({} {})", fsize(s, 1), scope_common::thousands(s as i64), tr!("bytes")))),
            it(tr!("Bus type"), raw(BUS_TYPE, p.g("BusType")).map(String::from).or_else(|| disk.s("InterfaceType"))),
            it(tr!("Media type"), raw(DISK_MEDIA, p.g("MediaType")).map(String::from).or_else(|| disk.s("MediaType"))),
            it(tr!("Health status"), lookup(HEALTH, p.g("HealthStatus"))),
        ];
        items.extend(disk_counters(d.admin, d.diskhealth, disk.g("Index")));
        items.extend([
            it(tr!("Rotation speed"), match rpm {
                Some(r) if r != 0 && r != 4294967295 => Some(format!("{r} RPM")),
                Some(0) => Some(tr!("SSD")),
                _ => None,
            }),
            it(tr!("Firmware"), clean(disk.g("FirmwareRevision")).or_else(|| p.s("FirmwareVersion"))),
            it(tr!("Serial number"), clean_str(disk.s("SerialNumber").unwrap_or_default().trim_matches(|c| c == ' ' || c == '.'))),
            it(tr!("Partitions"), disk.s("Partitions")),
            it(tr!("Bytes per sector"), disk.s("BytesPerSector")),
            it(tr!("Cylinders / heads / sectors"), geo),
            it(tr!("Device ID"), disk.s("PNPDeviceID")),
        ]);
        sections.push(sec(clean(disk.g("Model")).unwrap_or_else(|| tr!("Disk drive")), "storage", items));
    }
    if sections.is_empty() { not_found(tr!("Physical drives"), "storage", "Not found") } else { Spec::Fields(sections) }
}

fn page_optical(d: &D) -> Spec {
    let sections: Vec<Section> = d
        .rows("optical")
        .iter()
        .map(|c| {
            sec(c.s("Name").unwrap_or_else(|| "None".into()), "album", vec![
                it(tr!("Drive"), c.s("Drive")),
                it(tr!("Device"), c.s("Name")),
                it(tr!("Manufacturer"), clean(c.g("Manufacturer"))),
                it(tr!("Media type"), c.s("MediaType")),
            ])
        })
        .collect();
    if sections.is_empty() { not_found(tr!("Optical drives"), "album", "No optical drives") } else { Spec::Fields(sections) }
}

// ---------------------------------------------------------------------------
//  Network
// ---------------------------------------------------------------------------
fn page_nic(d: &D) -> Spec {
    let confs: HashMap<String, &Value> = d.rows("nicconf").iter().map(|c| (py_str(c.g("Index")).unwrap_or_default(), c)).collect();
    let empty = Value::Object(Map::new());
    let mut sections = Vec::new();
    for n in d.rows("nic") {
        let c = confs.get(&py_str(n.g("Index")).unwrap_or_default()).copied().unwrap_or(&empty);
        let speed = match n.g("Speed") {
            Value::String(s) if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) => s.parse::<i64>().ok(),
            v @ Value::Number(_) => as_i64(v),
            _ => None,
        };
        let speed_txt = speed.filter(|s| *s > 0 && *s < i64::MAX).map(|s| {
            if s as f64 >= 1e9 {
                format!("{} {}", scope_common::fmt_g(s as f64 / 1e9), tr!("Gbit/s"))
            } else {
                format!("{} {}", scope_common::fmt_g(s as f64 / 1e6), tr!("Mbit/s"))
            }
        });
        let title = format!("{}: {}", n.s("NetConnectionID").unwrap_or_default(), or_none(n.s("Name")));
        let title = title.trim_start_matches([':', ' ']).to_string();
        let has_conf = c.as_object().is_some_and(|o| !o.is_empty());
        sections.push(sec(title, "lan", vec![
            it(tr!("Adapter"), n.s("Name")),
            it(tr!("Connection name"), n.s("NetConnectionID")),
            it(tr!("Manufacturer"), n.s("Manufacturer")),
            it(tr!("Type"), n.s("AdapterType")),
            it(tr!("MAC address"), n.s("MACAddress")),
            it(tr!("Connection speed"), speed_txt),
            it(tr!("Connected"), yesno(opt_bool(n.g("NetEnabled")))),
            it(tr!("IPv4 address"), joined(ipv4(c))),
            it(tr!("Subnet mask"), joined(strs(c.g("IPSubnet")).into_iter().filter(|x| x.contains('.')).collect())),
            it(tr!("IPv6 address"), joined(ipv6(c))),
            it(tr!("Default gateway"), joined(strs(c.g("DefaultIPGateway")))),
            it(tr!("DNS servers"), joined(strs(c.g("DNSServerSearchOrder")))),
            it(tr!("DNS domain"), c.s("DNSDomain")),
            it(tr!("DHCP"), if has_conf { onoff(opt_bool(c.g("DHCPEnabled"))) } else { None }),
            it(tr!("DHCP server"), c.s("DHCPServer")),
            it(tr!("Lease obtained"), fdatetime(collect::cim_date(c.g("DHCPLeaseObtained")))),
            it(tr!("Lease expires"), fdatetime(collect::cim_date(c.g("DHCPLeaseExpires")))),
            it(tr!("MTU"), c.s("MTU")),
            it(tr!("Device ID"), n.s("PNPDeviceID")),
        ]));
    }
    if sections.is_empty() { not_found(tr!("Network adapters"), "lan", "Not found") } else { Spec::Fields(sections) }
}

/// "TIME_WAIT" -> "Time Wait" (str.title()).
fn title_case(s: &str) -> String {
    let mut out = String::new();
    let mut up = true;
    for c in s.chars() {
        if c.is_alphabetic() {
            if up {
                out.extend(c.to_uppercase());
            } else {
                out.extend(c.to_lowercase());
            }
            up = false;
        } else {
            out.push(c);
            up = true;
        }
    }
    out
}

fn page_connections(d: &D) -> Spec {
    let rows = d
        .connections
        .iter()
        .map(|c| {
            let state = if c.state.is_empty() { String::new() } else { tr!(&title_case(&c.state.replace('_', " "))) };
            (vec![
                cs(Some(c.proto.clone())),
                cs(Some(c.local.clone())),
                cs(Some(c.remote.clone())),
                cs(Some(state)),
                cn(Some(if c.pid != 0 { c.pid.to_string() } else { String::new() }), c.pid as f64),
                cs(Some(c.process.clone())),
            ], None)
        })
        .collect();
    table(&[("Protocol", 80), ("Local address", 210), ("Remote address", 210), ("State", 120), ("PID", 70), ("Process", 0)], rows, false)
}

fn page_routes(d: &D) -> Spec {
    let rows = d
        .rows("routes")
        .iter()
        .map(|r| (vec![cv(r.g("DestinationPrefix")), cv(r.g("NextHop")), cv(r.g("RouteMetric")), cv(r.g("InterfaceAlias"))], None))
        .collect();
    table(&[("Destination", 200), ("Gateway", 160), ("Metric", 80), ("Interface", 0)], rows, false)
}

fn page_shares(d: &D) -> Spec {
    let rows = d.rows("share").iter().map(|s| (vec![cv(s.g("Name")), cv(s.g("Path")), cv(s.g("Description"))], None)).collect();
    table(&[("Share", 160), ("Path", 300), ("Description", 0)], rows, false)
}

// ---------------------------------------------------------------------------
//  DirectX / devices
// ---------------------------------------------------------------------------
fn page_dx_files(d: &D) -> Spec {
    let rows = d
        .obj("dxfiles")
        .as_array()
        .map(|a| {
            a.iter()
                .map(|f| {
                    let ts = f.f("date").unwrap_or(0.0);
                    let when = chrono::DateTime::from_timestamp(ts as i64, 0).map(|t| t.with_timezone(&Local).naive_local());
                    let size = f.f("size").unwrap_or(0.0);
                    (vec![cv(f.g("name")), cv(f.g("version")), cn(Some(fsize(size, 1)), size), cdate(fdatetime(when), ts)], None)
                })
                .collect()
        })
        .unwrap_or_default();
    table(&[("File", 200), ("Version", 180), ("Size", 110), ("Date", 0)], rows, false)
}

fn page_dx_video(d: &D) -> Spec {
    let files: HashMap<String, String> = d
        .obj("dxfiles")
        .as_array()
        .map(|a| a.iter().map(|f| (f.s("name").unwrap_or_default(), f.s("version").unwrap_or_default())).collect())
        .unwrap_or_default();
    let runtime = |dll: &str| match files.get(dll) {
        Some(v) => format!("{} ({})", tr!("Installed"), v),
        None => tr!("Not installed"),
    };
    let mut sections = vec![sec(tr!("Runtimes"), "view_in_ar", vec![
        it("Direct3D 12", Some(runtime("d3d12.dll"))),
        it("Direct3D 11", Some(runtime("d3d11.dll"))),
        it("Direct3D 10", Some(runtime("d3d10.dll"))),
        it("Direct3D 9", Some(runtime("d3d9.dll"))),
        it("DXGI", Some(runtime("dxgi.dll"))),
        it("Direct2D", Some(runtime("d2d1.dll"))),
        it("DirectWrite", Some(runtime("dwrite.dll"))),
        it("Vulkan", Some(runtime("vulkan-1.dll"))),
        it("OpenGL", Some(runtime("opengl32.dll"))),
    ])];
    for g in d.rows("gpu") {
        let drivers = g
            .s("InstalledDisplayDrivers")
            .unwrap_or_default()
            .split(',')
            .filter(|x| !x.is_empty())
            .map(|x| x.rsplit(['\\', '/']).next().unwrap_or(x).to_string())
            .collect::<Vec<_>>()
            .join(", ");
        sections.push(sec(g.s("Name").unwrap_or_else(|| "None".into()), "videogame_asset", vec![
            it(tr!("Adapter"), g.s("Name")),
            it(tr!("Video memory"), fsize_v(gpu_vram(d, g), 0)),
            it(tr!("Driver version"), g.s("DriverVersion")),
            it(tr!("Display drivers"), if drivers.is_empty() { None } else { Some(drivers) }),
            it(tr!("Current mode"), gpu_mode(g)),
        ]));
    }
    Spec::Fields(sections)
}

fn page_devices(d: &D) -> Spec {
    let mut rows: Vec<(Vec<Cell>, Option<usize>)> = d
        .rows("pnp")
        .iter()
        .filter(|p| p.t("Name"))
        .map(|p| (vec![cs(p.s("PNPClass")), cv(p.g("Name")), cv(p.g("Manufacturer")), cs(Some(tr_s(p.s("Status")))), cv(p.g("DeviceID"))], None))
        .collect();
    rows.sort_by(|a, b| (a.0[0].0.to_lowercase(), a.0[1].0.to_lowercase()).cmp(&(b.0[0].0.to_lowercase(), b.0[1].0.to_lowercase())));
    table(&[("Class", 140), ("Device", 330), ("Manufacturer", 200), ("Status", 80), ("Device ID", 0)], rows, false)
}

fn page_usb(d: &D) -> Spec {
    let devs: Vec<Item> = d
        .rows("pnp")
        .iter()
        .filter(|p| p.s("DeviceID").unwrap_or_default().starts_with("USB\\"))
        .map(|p| it(p.s("PNPClass").filter(|s| !s.is_empty()).unwrap_or_else(|| tr!("Device")), p.s("Name")))
        .collect();
    Spec::Fields(vec![
        sec(tr!("USB controllers"), "usb", d.rows("usb").iter().map(|u| it(tr!("Controller"), u.s("Name"))).collect()),
        sec(tr!("USB devices"), "devices_other", devs),
    ])
}

fn page_input(d: &D) -> Spec {
    let mut kb = Vec::new();
    for k in d.rows("keyboard") {
        kb.push(it(tr!("Device"), k.s("Description").filter(|s| !s.is_empty()).or_else(|| k.s("Name"))));
        kb.push(it(tr!("Type"), k.s("Name")));
        kb.push(it(tr!("Layout"), k.s("Layout")));
    }
    let mut mice = Vec::new();
    for m in d.rows("mouse") {
        mice.push(it(tr!("Device"), m.s("Name")));
        mice.push(it(tr!("Manufacturer"), m.s("Manufacturer")));
        mice.push(it(tr!("Buttons"), m.s("NumberOfButtons").filter(|_| m.t("NumberOfButtons"))));
    }
    Spec::Fields(vec![sec(tr!("Keyboard"), "keyboard", kb), sec(tr!("Pointing devices"), "mouse", mice)])
}

fn page_printers(d: &D) -> Spec {
    let yn = |v: &Value| cs(yesno(opt_bool(v)));
    let rows = d
        .rows("printer")
        .iter()
        .map(|p| (vec![cv(p.g("Name")), cv(p.g("DriverName")), cv(p.g("PortName")), yn(p.g("Default")), yn(p.g("Network")), yn(p.g("Shared"))], None))
        .collect();
    table(&[("Printer", 260), ("Driver", 220), ("Port", 140), ("Default", 80), ("Network", 80), ("Shared", 0)], rows, false)
}

// ---------------------------------------------------------------------------
//  Software / security / config
// ---------------------------------------------------------------------------
fn install_date(s: &str) -> String {
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) { format!("{}.{}.{}", &s[6..], &s[4..6], &s[..4]) } else { s.to_string() }
}

fn page_programs(d: &D) -> Spec {
    let rows = d
        .obj("programs")
        .as_array()
        .map(|a| {
            a.iter()
                .map(|p| {
                    let date = p.s("date").unwrap_or_default();
                    let size = p.f("size").unwrap_or(0.0);
                    (vec![
                        cv(p.g("name")),
                        cv(p.g("version")),
                        cv(p.g("publisher")),
                        Cell(install_date(&date), Key::Str(date.to_lowercase()), false),
                        cn(Some(if p.t("size") { fsize(size * 1024.0, 1) } else { String::new() }), size),
                    ], None)
                })
                .collect()
        })
        .unwrap_or_default();
    table(&[("Program", 340), ("Version", 140), ("Publisher", 220), ("Installed", 100), ("Size", 0)], rows, false)
}

fn page_startup(d: &D) -> Spec {
    let rows = d.rows("startup").iter().map(|s| (vec![cv(s.g("Name")), cv(s.g("Command")), cv(s.g("Location")), cv(s.g("User"))], None)).collect();
    table(&[("Program", 200), ("Command", 380), ("Location", 300), ("User", 0)], rows, false)
}

fn page_updates(d: &D) -> Spec {
    let rows = d
        .rows("hotfix")
        .iter()
        .map(|h| {
            let dt = collect::cim_date(h.g("InstalledOn"));
            let ts = dt.and_then(|d| d.and_local_timezone(Local).single()).map(|d| d.timestamp() as f64).unwrap_or(0.0);
            (vec![cv(h.g("HotFixID")), cv(h.g("Description")), cdate(fdate(dt), ts), cv(h.g("InstalledBy"))], None)
        })
        .collect();
    table(&[("Update", 130), ("Description", 200), ("Installed", 120), ("Installed by", 0)], rows, false)
}

fn page_security(d: &D) -> Spec {
    let (fw, tpm) = (d.obj("firmware"), d.first("tpm"));
    let uac = d.rows("uac");
    let defender = d.first("defender");
    let has_tpm = tpm.as_object().is_some_and(|o| !o.is_empty());
    let mut sections = vec![sec(tr!(if cfg!(windows) { "Windows security" } else { "Security" }), "security", vec![
        it(tr!("User Account Control"), uac.first().map(|u| onoff(Some(truthy(u))).unwrap())),
        it(tr!("Secure Boot"), onoff(fw.b("secure_boot"))),
        it(tr!("Boot mode"), fw.s("type")),
        it(tr!("Data Execution Prevention"), supported(opt_bool(d.first("os").g("DataExecutionPrevention_Available")))),
        it(tr!("Running as administrator"), yesno(Some(d.admin))),
    ])];
    if d.admin {
        sections.push(sec(tr!("TPM"), "key", vec![
            it(tr!("TPM"), Some(if has_tpm { tr!("Present") } else { tr!("Not found") })),
            it(tr!("Enabled"), if has_tpm { yesno(opt_bool(tpm.g("IsEnabled_InitialValue"))) } else { None }),
            it(tr!("Activated"), if has_tpm { yesno(opt_bool(tpm.g("IsActivated_InitialValue"))) } else { None }),
            it(tr!("Manufacturer"), tpm.s("ManufacturerIdTxt")),
            it(tr!("Spec version"), tpm.s("SpecVersion").map(|s| s.split(',').next().unwrap_or("").to_string()).filter(|s| !s.is_empty())),
        ]));
        sections.push(sec(tr!("BitLocker"), "lock", d
            .rows("bitlocker")
            .iter()
            .map(|v| it(v.s("DriveLetter").filter(|s| !s.is_empty()).unwrap_or_else(|| "?".into()), Some(if v.i("ProtectionStatus") == Some(1) { tr!("Protected") } else { tr!("Not protected") })))
            .collect()));
    } else {
        sections.push(sec(tr!("TPM / BitLocker"), "key", vec![it(tr!("Status"), Some(tr!("Run as administrator to read TPM and BitLocker status")))]));
    }
    if defender.as_object().is_some_and(|o| !o.is_empty()) {
        sections.push(sec(tr!("Microsoft Defender"), "shield", vec![
            it(tr!("Antivirus"), onoff(opt_bool(defender.g("AntivirusEnabled")))),
            it(tr!("Real-time protection"), onoff(opt_bool(defender.g("RealTimeProtectionEnabled")))),
            it(tr!("Signature version"), defender.s("AntivirusSignatureVersion")),
            it(tr!("Signatures updated"), fdatetime(collect::cim_date(defender.g("AntivirusSignatureLastUpdated")))),
        ]));
    }
    Spec::Fields(sections)
}

fn page_antivirus(d: &D) -> Spec {
    let mut sections = Vec::new();
    for (key, title) in [("av", "Antivirus"), ("as", "Antispyware")] {
        for p in d.rows(key) {
            let (enabled, current) = av_state(p.g("productState"));
            sections.push(sec(p.s("displayName").unwrap_or_else(|| "None".into()), "shield", vec![
                it(tr!("Type"), Some(tr!(title))),
                it(tr!("Product"), p.s("displayName")),
                it(tr!("State"), onoff(enabled)),
                it(tr!("Definitions"), current.map(|c| if c { tr!("Up to date") } else { tr!("Out of date") })),
                it(tr!("File"), p.s("pathToSignedReportingExe")),
                it(tr!("Last report"), p.s("timestamp")),
            ]));
        }
    }
    if sections.is_empty() { not_found(tr!("Antivirus"), "shield", "Not found") } else { Spec::Fields(sections) }
}

fn page_firewall(d: &D) -> Spec {
    // Enabled is a GpoBoolean: 0 False, 1 True, 2 NotConfigured (not "on")
    let profiles = d
        .rows("firewall")
        .iter()
        .map(|p| {
            let e = p.g("Enabled");
            let on = matches!(e, Value::Bool(true)) || as_i64(e) == Some(1);
            it(tr!(&p.s("Name").unwrap_or_default()), onoff(Some(on)))
        })
        .collect();
    let products = d.rows("fwprod").iter().map(|p| it(p.s("displayName").unwrap_or_else(|| "None".into()), onoff(av_state(p.g("productState")).0))).collect();
    Spec::Fields(vec![
        sec(tr!(if cfg!(windows) { "Windows Firewall profiles" } else { "Firewall services" }), "local_fire_department", profiles),
        sec(tr!("Firewall products"), "shield", products),
    ])
}

fn quoted(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.is_empty()).map(|s| {
        // Python repr() of a short string
        if s.contains('\'') && !s.contains('"') { format!("\"{s}\"") } else { format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'")) }
    })
}

fn page_regional(d: &D) -> Spec {
    let (r, tz) = (d.obj("regional"), d.first("timezone"));
    let offset = collect::utc_offset_minutes();
    let metric = match r.g("metric") {
        Value::Bool(true) => Some(tr!("Metric system")),
        Value::Bool(false) => Some(tr!("U.S.")),
        _ => None,
    };
    Spec::Fields(vec![
        sec(tr!("Time zone"), "schedule", vec![
            it(tr!("Time zone"), tz.s("Caption")),
            it(tr!("Standard name"), tz.s("StandardName")),
            it(tr!("Daylight name"), tz.s("DaylightName")),
            it(tr!("Current UTC offset"), Some(format!("UTC{}{:02}:{:02}", if offset >= 0 { '+' } else { '-' }, offset.abs() / 60, offset.abs() % 60))),
        ]),
        sec(tr!("Language"), "language", vec![
            it(tr!("Locale"), r.s("locale")),
            it(tr!("Locale name"), r.s("name")),
            it(tr!("Language"), r.s("language")),
            it(tr!("Country / region"), r.s("country")),
            it(tr!("Keyboard layout"), r.s("keyboard")),
        ]),
        sec(tr!("Formats"), "format_list_numbered", vec![
            it(tr!("Short date"), r.s("short_date")),
            it(tr!("Long date"), r.s("long_date")),
            it(tr!("Time"), r.s("time")),
            it(tr!("Decimal separator"), quoted(r.s("decimal"))),
            it(tr!("Thousands separator"), quoted(r.s("thousand"))),
            it(tr!("Currency"), r.s("currency").filter(|s| !s.is_empty()).map(|c| format!("{c} ({})", or_none(r.s("currency_intl"))))),
            it(tr!("First day of week"), r.s("first_day").map(|f| tr!(&f))),
            it(tr!("Measurement system"), metric),
        ]),
    ])
}

fn page_environment(_d: &D) -> Spec {
    let mut vars: Vec<(String, String)> = std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
    vars.sort_by_key(|(k, _)| k.to_lowercase());
    let rows = vars.into_iter().map(|(k, v)| (vec![cs(Some(k)), cs(Some(v))], None)).collect();
    table(&[("Variable", 240), ("Value", 0)], rows, false)
}

fn page_eventlogs(d: &D) -> Spec {
    let rows = d
        .rows("eventlog")
        .iter()
        .map(|e| {
            let n = |k: &str| num(e.g(k)).unwrap_or(0.0);
            (vec![
                cv(e.g("LogfileName")),
                cn(e.s("NumberOfRecords"), n("NumberOfRecords")),
                cn(fsize_v(e.g("FileSize"), 1), n("FileSize")),
                cn(fsize_v(e.g("MaxFileSize"), 1), n("MaxFileSize")),
                cv(e.g("Name")),
            ], None)
        })
        .collect();
    table(&[("Log", 160), ("Records", 100), ("Size", 100), ("Maximum size", 110), ("File", 0)], rows, false)
}

fn page_users(d: &D) -> Spec {
    let rows = d
        .rows("user")
        .iter()
        .map(|u| (vec![
            cv(u.g("Name")),
            cv(u.g("FullName")),
            cs(yesno(opt_bool(u.g("Disabled")))),
            cs(yesno(opt_bool(u.g("PasswordRequired")))),
            cv(u.g("Description")),
            cv(u.g("SID")),
        ], None))
        .collect();
    table(&[("User", 160), ("Full name", 160), ("Disabled", 90), ("Password required", 140), ("Description", 320), ("SID", 0)], rows, false)
}

fn page_groups(d: &D) -> Spec {
    let rows = d.rows("group").iter().map(|g| (vec![cv(g.g("Name")), cv(g.g("Description")), cv(g.g("SID"))], None)).collect();
    table(&[("Group", 240), ("Description", 460), ("SID", 0)], rows, false)
}

// ---------------------------------------------------------------------------
//  Benchmarks
// ---------------------------------------------------------------------------
pub const BENCH_INFO: &[(&str, &str, &str)] = &[
    ("mem_read", "Memory Read", "Sequential read of a 256 MB buffer (memchr scan), one thread."),
    ("mem_write", "Memory Write", "Sequential fill of a 256 MB buffer (memset), one thread."),
    ("mem_copy", "Memory Copy", "Copy between two 256 MB buffers (memcpy), one thread."),
    ("sha256", "CPU SHA-256", "SHA-256 hashing of a 32 MB block, one thread."),
    ("sha256_mt", "CPU SHA-256 (all threads)", "SHA-256 hashing on every logical processor."),
    ("zlib", "CPU ZLib", "zlib compression (level 6) of compressible data, one thread."),
    ("zlib_mt", "CPU ZLib (all threads)", "zlib compression (level 6) on every logical processor."),
];

pub fn bench_name(id: &str) -> &'static str {
    BENCH_INFO.iter().find(|b| b.0 == id).map(|b| b.1).unwrap_or("")
}

fn page_bench(d: &D, bid: &str) -> Spec {
    let hist: &[BenchEntry] = d.bench.get(bid).map(|v| v.as_slice()).unwrap_or(&[]);
    let unit = crate::bench::unit(bid);
    let best = hist.iter().map(|h| h.value).fold(0.0, f64::max);
    let best = if best == 0.0 { 1.0 } else { best };
    let mut results: Vec<Item> = Vec::new();
    if d.bench_running == Some(bid) {
        results.push(it(tr!("Now"), Some(tr!("Running…"))));
    }
    for h in hist.iter().rev() {
        let when = chrono::NaiveDateTime::parse_from_str(&h.date, "%Y-%m-%dT%H:%M:%S").ok();
        results.push((fdatetime(when).unwrap_or_else(|| h.date.clone()), Some(FVal::Bar(format!("{:.2} {}", h.value, tr!(unit)), h.value / best))));
    }
    if results.is_empty() {
        results = vec![it(tr!("No results yet"), Some(tr!("Press Start to run the test")))];
    }
    let cs = d.first("cs");
    let info = BENCH_INFO.iter().find(|b| b.0 == bid).unwrap();
    let threads = cs.s("NumberOfLogicalProcessors").filter(|_| cs.t("NumberOfLogicalProcessors")).unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).to_string());
    let memory = [fmb(mem_installed(d)), mem_kind(d)].into_iter().flatten().collect::<Vec<_>>().join(" ");
    Spec::Bench {
        bench: bid.to_string(),
        sections: vec![
            sec(tr!("Test"), "speed", vec![
                it(tr!("Test"), Some(tr!(info.1))),
                it(tr!("Description"), Some(tr!(info.2))),
                it(tr!("Unit"), Some(format!("{} — {}", tr!(unit), tr!("higher is better")))),
            ]),
            sec(tr!("This system"), "computer", vec![
                it(tr!("CPU"), cpu_name(d)),
                it(tr!("Threads"), Some(threads)),
                it(tr!("Memory"), if memory.is_empty() { None } else { Some(memory) }),
                it(tr!("Motherboard"), clean(d.first("board").g("Product"))),
            ]),
            sec(tr!("Results"), "leaderboard", results),
        ],
    }
}

// ---------------------------------------------------------------------------
//  Tree: (id, title, icon, children)
// ---------------------------------------------------------------------------
/// A child page: (id, title, icon).
pub type Leaf = (&'static str, &'static str, &'static str);

pub const TREE: &[(&str, &str, &str, &[Leaf])] = &[
    ("computer", "Computer", "computer", &[
        ("summary", "Summary", "summarize"),
        ("computer_name", "Computer Name", "badge"),
        ("dmi", "DMI", "list_alt"),
        ("power", "Power Management", "battery_charging_full"),
        ("sensor", "Sensor", "thermostat"),
    ]),
    ("motherboard", "Motherboard", "developer_board", &[
        ("cpu", "CPU", "memory"),
        ("cpuid", "CPUID", "fingerprint"),
        ("board", "Motherboard", "developer_board"),
        ("memory", "Memory", "view_module"),
        ("spd", "SPD", "view_comfy"),
        ("bios", "BIOS", "settings_applications"),
    ]),
    ("os_group", "Operating System", "window", &[
        ("os", "Operating System", "window"),
        ("processes", "Processes", "apps"),
        ("drivers", "System Drivers", "extension"),
        ("services", "Services", "miscellaneous_services"),
        ("uptime", "Uptime", "timer"),
    ]),
    ("display", "Display", "monitor", &[
        ("gpu", "Windows Video", "videogame_asset"),
        ("monitor", "Monitor", "monitor"),
        ("desktop", "Desktop", "desktop_windows"),
        ("fonts", "Fonts", "font_download"),
    ]),
    ("multimedia", "Multimedia", "speaker", &[("audio", "Audio Devices", "speaker")]),
    ("storage", "Storage", "storage", &[
        ("logical", "Logical Drives", "pie_chart_outline"),
        ("physical", "Physical Drives", "storage"),
        ("optical", "Optical Drives", "album"),
    ]),
    ("network", "Network", "lan", &[
        ("nic", "Network Adapters", "lan"),
        ("connections", "Connections", "settings_ethernet"),
        ("routes", "Routes", "alt_route"),
        ("shares", "Network Shares", "folder_shared"),
    ]),
    ("directx", "DirectX", "view_in_ar", &[
        ("dx_files", "DirectX Files", "insert_drive_file"),
        ("dx_video", "DirectX Video", "view_in_ar"),
    ]),
    ("devices", "Devices", "devices_other", &[
        ("pnp", "Windows Devices", "devices_other"),
        ("usb", "USB Devices", "usb"),
        ("input", "Input Devices", "keyboard"),
        ("printers", "Printers", "print"),
    ]),
    ("software", "Software", "apps", &[
        ("programs", "Installed Programs", "install_desktop"),
        ("startup", "Startup Programs", "rocket_launch"),
        ("updates", "Windows Updates", "system_update_alt"),
    ]),
    ("security", "Security", "security", &[
        ("winsec", "Windows Security", "security"),
        ("antivirus", "Antivirus", "shield"),
        ("firewall", "Firewall", "local_fire_department"),
    ]),
    ("config", "Config", "tune", &[
        ("regional", "Regional", "language"),
        ("environment", "Environment", "data_object"),
        ("eventlogs", "Event Logs", "receipt_long"),
        ("users", "Users", "person"),
        ("groups", "Groups", "groups"),
    ]),
    ("benchmark", "Benchmark", "speed", &[
        ("bench_mem_read", "Memory Read", "speed"),
        ("bench_mem_write", "Memory Write", "speed"),
        ("bench_mem_copy", "Memory Copy", "speed"),
        ("bench_sha256", "CPU SHA-256", "speed"),
        ("bench_sha256_mt", "CPU SHA-256 (all threads)", "speed"),
        ("bench_zlib", "CPU ZLib", "speed"),
        ("bench_zlib_mt", "CPU ZLib (all threads)", "speed"),
    ]),
];

/// One tree node.
#[derive(Clone, Debug)]
pub struct Node {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub parent: Option<&'static str>,
    pub children: Vec<&'static str>,
}

/// Pages with nothing to show on Linux (DirectX, Windows Security Center, event logs,
/// SMB shares).
const LINUX_HIDDEN: &[&str] = &["directx", "dx_files", "dx_video", "antivirus", "eventlogs", "shares"];

fn hidden_here(id: &str) -> bool {
    cfg!(not(windows)) && LINUX_HIDDEN.contains(&id)
}

/// Linux names of the pages that are about Windows by name.
fn local_title(id: &str, title: &'static str) -> &'static str {
    if cfg!(windows) {
        return title;
    }
    match id {
        "os_group" => "Operating System",
        "gpu" => "Video",
        "pnp" => "Devices",
        "drivers" => "Kernel Modules",
        "programs" => "Installed Packages",
        "updates" => "Package Updates",
        "winsec" => "Security",
        _ => title,
    }
}

/// Every node in tree order (categories and their pages).
pub fn nodes() -> &'static [Node] {
    static NODES: std::sync::OnceLock<Vec<Node>> = std::sync::OnceLock::new();
    NODES.get_or_init(|| {
        let mut out = Vec::new();
        for (cid, title, icon, kids) in TREE {
            if hidden_here(cid) {
                continue;
            }
            let kids: Vec<_> = kids.iter().filter(|k| !hidden_here(k.0)).collect();
            out.push(Node { id: cid, title: local_title(cid, title), icon, parent: None, children: kids.iter().map(|k| k.0).collect() });
            for (kid, ktitle, kicon) in kids {
                out.push(Node { id: kid, title: local_title(kid, ktitle), icon: kicon, parent: Some(cid), children: vec![] });
            }
        }
        out
    })
}

pub fn node(id: &str) -> Option<&'static Node> {
    nodes().iter().find(|n| n.id == id)
}

/// Every page (no categories), in tree order.
pub fn leaves() -> Vec<&'static str> {
    nodes().iter().filter(|n| n.parent.is_some()).map(|n| n.id).collect()
}

/// Pages whose data is read on demand (not part of collect()).
pub const NEEDS: &[&str] = &["physical", "processes", "connections"];
/// Rebuilt every second while visible.
pub const LIVE: &[&str] = &["sensor"];

pub fn build(pid: &str, d: &D) -> Spec {
    match pid {
        "summary" => page_summary(d),
        "computer_name" => page_computer_name(d),
        "dmi" => page_dmi(d),
        "power" => page_power(d),
        "sensor" => page_sensor(d),
        "cpu" => page_cpu(d),
        "cpuid" => page_cpuid(d),
        "board" => page_board(d),
        "memory" => page_memory(d),
        "spd" => page_spd(d),
        "bios" => page_bios(d),
        "os" => page_os(d),
        "processes" => page_processes(d),
        "drivers" => page_drivers(d),
        "services" => page_services(d),
        "uptime" => page_uptime(d),
        "gpu" => page_gpu(d),
        "monitor" => page_monitor(d),
        "desktop" => page_desktop(d),
        "fonts" => page_fonts(d),
        "audio" => page_audio(d),
        "logical" => page_logical(d),
        "physical" => page_physical(d),
        "optical" => page_optical(d),
        "nic" => page_nic(d),
        "connections" => page_connections(d),
        "routes" => page_routes(d),
        "shares" => page_shares(d),
        "dx_files" => page_dx_files(d),
        "dx_video" => page_dx_video(d),
        "pnp" => page_devices(d),
        "usb" => page_usb(d),
        "input" => page_input(d),
        "printers" => page_printers(d),
        "programs" => page_programs(d),
        "startup" => page_startup(d),
        "updates" => page_updates(d),
        "winsec" => page_security(d),
        "antivirus" => page_antivirus(d),
        "firewall" => page_firewall(d),
        "regional" => page_regional(d),
        "environment" => page_environment(d),
        "eventlogs" => page_eventlogs(d),
        "users" => page_users(d),
        "groups" => page_groups(d),
        other => match other.strip_prefix("bench_") {
            Some(bid) if crate::bench::BENCHMARKS.iter().any(|b| b.0 == bid) => page_bench(d, bid),
            _ => Spec::Fields(vec![]),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(admin: bool, health: serde_json::Value) -> HashMap<String, Option<String>> {
        let h: Map<String, Value> = serde_json::from_value(health).unwrap();
        disk_counters(admin, Some(&h), &serde_json::json!(0))
            .into_iter()
            .map(|(k, v)| (k, v.map(|v| v.text().to_string())))
            .collect()
    }

    #[test]
    fn without_admin_says_so() {
        scope_common::i18n::init(&[]);
        assert_eq!(disk_counters(false, None, &serde_json::json!(0)).len(), 1);
    }

    #[test]
    fn counter_values() {
        scope_common::i18n::init(&[]);
        let r = rows(true, serde_json::json!({"0": {"Temperature": 41, "Wear": 0, "PowerOnHours": 12345,
            "ReadErrorsUncorrected": 2, "WriteErrorsUncorrected": null}}));
        let values: Vec<String> = r.values().flatten().cloned().collect();
        assert!(values.contains(&"41 °C".to_string()));
        assert!(values.contains(&"0 %".to_string()));
        assert!(values.contains(&"2".to_string()));
        assert!(values.contains(&"12 345 h".to_string()));
    }

    #[test]
    fn unreported_counters_stay_hidden() {
        scope_common::i18n::init(&[]);
        let r = rows(true, serde_json::json!({"0": {"Temperature": 0}}));
        assert!(r.values().all(|v| v.is_none()));
    }

    #[test]
    fn titles() {
        assert_eq!(title_case("TIME WAIT"), "Time Wait");
        assert_eq!(title_case("FIN WAIT1"), "Fin Wait1");
    }

    #[test]
    fn every_page_builds_on_empty_data() {
        scope_common::i18n::init(&[]);
        let m = Map::new();
        let bench = BTreeMap::new();
        let d = D { m: &m, admin: false, live: None, zones: None, diskhealth: None, processes: &[], connections: &[], services: &[], bench: &bench, bench_running: None };
        for pid in leaves() {
            let _ = build(pid, &d);
        }
    }
}
