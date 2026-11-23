//! Linux side of collect.rs: the same WMI / CIM-shaped tables, read from /proc, /sys,
//! udev (DMI memory devices), EDID, and a few standard tools (lsblk, lspci, ip, df,
//! systemctl, hyprctl, fc-list, nvidia-smi, smartctl). Nothing needs root; what only
//! root can read (serial numbers, SMART) is filled in when running as root.
//!
//! Units follow the Windows classes so the pages need no changes: memory sizes of
//! Win32_OperatingSystem in KB, caches in KB, clocks in MHz, disk sizes in bytes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone};
use serde_json::{json, Map, Value};

use scope_common::win;

use super::{Conn, Proc};

// ---------------------------------------------------------------------------
//  Small readers
// ---------------------------------------------------------------------------
/// A sysfs / procfs file, trimmed; None when missing, unreadable or empty.
fn read(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn read_u64(path: impl AsRef<Path>) -> Option<u64> {
    read(path).and_then(|s| s.parse().ok())
}

/// DMI strings that only say "fill me in".
fn dmi(name: &str) -> Value {
    match read(format!("/sys/class/dmi/id/{name}")) {
        Some(s) if !is_rubbish(&s) => json!(s),
        _ => Value::Null,
    }
}

fn is_rubbish(s: &str) -> bool {
    let l = s.to_lowercase();
    ["to be filled", "default string", "not specified", "system product name", "system manufacturer", "o.e.m.", "unknown"]
        .iter()
        .any(|r| l.contains(r))
        || l.chars().all(|c| c == '0' || c == ' ' || c == '-')
}

fn sh(program: &str, args: &[&str]) -> String {
    win::output(program, args)
}

/// "KEY=value" lines (os-release, udev properties).
fn kv(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().trim_matches('"').to_string()))
        .collect()
}

fn meminfo() -> HashMap<String, u64> {
    fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let (k, v) = l.split_once(':')?;
            Some((k.to_string(), v.split_whitespace().next()?.parse().ok()?))
        })
        .collect()
}

fn hostname() -> String {
    read("/proc/sys/kernel/hostname").or_else(|| read("/etc/hostname")).unwrap_or_else(|| "localhost".into())
}

/// Boot time as Unix seconds.
fn boot_time() -> f64 {
    fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse().ok())))
        .unwrap_or_else(|| chrono::Utc::now().timestamp() as f64 - win::uptime_secs())
}

fn iso(ts: f64) -> Value {
    Local.timestamp_opt(ts as i64, 0).single().map(|d| json!(d.format("%Y-%m-%dT%H:%M:%S").to_string())).unwrap_or(Value::Null)
}

fn passwd() -> Vec<Vec<String>> {
    fs::read_to_string("/etc/passwd").unwrap_or_default().lines().map(|l| l.split(':').map(String::from).collect()).filter(|f: &Vec<String>| f.len() >= 7).collect()
}

fn user_names() -> HashMap<u32, String> {
    passwd().into_iter().filter_map(|f| Some((f[2].parse().ok()?, f[0].clone()))).collect()
}

// ---------------------------------------------------------------------------
//  CPU
// ---------------------------------------------------------------------------
struct CpuInfo {
    first: HashMap<String, String>,
    threads: usize,
    cores: usize,
    sockets: usize,
    flags: HashSet<String>,
}

fn cpuinfo() -> CpuInfo {
    let text = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let blocks: Vec<HashMap<String, String>> = text
        .split("\n\n")
        .filter(|b| !b.trim().is_empty())
        .map(|b| b.lines().filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect())
        .collect();
    let cores: HashSet<(String, String)> = blocks
        .iter()
        .map(|b| (b.get("physical id").cloned().unwrap_or_default(), b.get("core id").cloned().unwrap_or_else(|| b.get("processor").cloned().unwrap_or_default())))
        .collect();
    let sockets: HashSet<String> = blocks.iter().filter_map(|b| b.get("physical id").cloned()).collect();
    let first = blocks.first().cloned().unwrap_or_default();
    let flags = first.get("flags").or(first.get("Features")).map(|f| f.split_whitespace().map(String::from).collect()).unwrap_or_default();
    CpuInfo { threads: blocks.len().max(1), cores: cores.len().max(1), sockets: sockets.len().max(1), first, flags }
}

/// [(level name, size KB)] summed over the CPUs (each shared cache counted once).
fn caches() -> Vec<(String, u64)> {
    let mut sizes: BTreeMap<String, u64> = BTreeMap::new();
    let mut seen = HashSet::new();
    let Ok(cpus) = fs::read_dir("/sys/devices/system/cpu") else { return vec![] };
    for cpu in cpus.flatten() {
        let name = cpu.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cpu") || !name[3..].chars().all(|c| c.is_ascii_digit()) || name.len() == 3 {
            continue;
        }
        let Ok(idx) = fs::read_dir(cpu.path().join("cache")) else { continue };
        for i in idx.flatten() {
            let p = i.path();
            let (Some(level), Some(kind), Some(size), Some(shared)) =
                (read(p.join("level")), read(p.join("type")), read(p.join("size")), read(p.join("shared_cpu_list")))
            else {
                continue;
            };
            if !seen.insert((level.clone(), kind.clone(), shared)) {
                continue;
            }
            let kb: u64 = size.trim_end_matches('K').parse().unwrap_or(0);
            let label = match kind.as_str() {
                "Data" => format!("L{level} Data"),
                "Instruction" => format!("L{level} Instruction"),
                _ => format!("L{level}"),
            };
            *sizes.entry(label).or_insert(0) += kb;
        }
    }
    sizes.into_iter().collect()
}

fn cpu_table(ci: &CpuInfo, caches: &[(String, u64)]) -> Value {
    let f = &ci.first;
    let get = |k: &str| f.get(k).cloned();
    let khz = |name: &str| read_u64(format!("/sys/devices/system/cpu/cpu0/cpufreq/{name}")).map(|v| v / 1000);
    let mhz_now = khz("scaling_cur_freq").or_else(|| get("cpu MHz").and_then(|m| m.parse::<f64>().ok()).map(|m| m as u64));
    let has = |x: &str| ci.flags.contains(x);
    let vendor = get("vendor_id");
    let arch = match std::env::consts::ARCH {
        "x86_64" => 9,
        "aarch64" => 12,
        "x86" => 0,
        "arm" => 5,
        _ => 9,
    };
    let level = |l: &str| caches.iter().find(|(n, _)| n == l).map(|(_, kb)| *kb);
    json!([{
        "Name": get("model name").or(get("Model")),
        "Manufacturer": vendor,
        "Description": cpu_identifier(ci),
        "Caption": cpu_identifier(ci),
        "NumberOfCores": ci.cores,
        "NumberOfLogicalProcessors": ci.threads,
        "MaxClockSpeed": khz("cpuinfo_max_freq"),
        "CurrentClockSpeed": mhz_now,
        "L2CacheSize": level("L2"),
        "L3CacheSize": level("L3"),
        "Architecture": arch,
        "AddressWidth": if cfg!(target_pointer_width = "64") { 64 } else { 32 },
        "DataWidth": if cfg!(target_pointer_width = "64") { 64 } else { 32 },
        "VMMonitorModeExtensions": has("vmx") || has("svm"),
        "VirtualizationFirmwareEnabled": Path::new("/dev/kvm").exists(),
        "SecondLevelAddressTranslationExtensions": has("ept") || has("npt"),
        "Revision": get("microcode"),
        "Family": get("cpu family"),
        "Stepping": get("stepping"),
        "Status": "OK",
    }])
}

/// "AMD64 Family 25 Model 33 Stepping 2" (the Windows identifier the CPUID page parses).
fn cpu_identifier(ci: &CpuInfo) -> Option<String> {
    let f = &ci.first;
    let fam = f.get("cpu family")?;
    let arch = if f.get("vendor_id").map(|v| v.contains("AMD")) == Some(true) { "AMD64" } else { "Intel64" };
    Some(format!("{arch} Family {fam} Model {} Stepping {}", f.get("model").cloned().unwrap_or_default(), f.get("stepping").cloned().unwrap_or_default()))
}

const CPU_FLAGS: &[(&str, &[&str])] = &[
    ("MMX", &["mmx"]), ("SSE", &["sse"]), ("SSE2", &["sse2"]), ("SSE3", &["pni", "sse3"]), ("SSSE3", &["ssse3"]),
    ("SSE4.1", &["sse4_1"]), ("SSE4.2", &["sse4_2"]), ("AVX", &["avx"]), ("AVX2", &["avx2"]), ("AVX-512F", &["avx512f"]),
    ("NX / DEP", &["nx"]), ("RDRAND", &["rdrand"]), ("RDTSCP", &["rdtscp"]), ("CMPXCHG16B", &["cx16"]),
    ("Virtualization (VT-x / AMD-V)", &["vmx", "svm"]), ("SLAT", &["ept", "npt"]), ("ARM NEON", &["asimd", "neon"]),
];

fn cpu_features(ci: &CpuInfo) -> Value {
    Value::Array(CPU_FLAGS.iter().map(|(name, flags)| json!([name, flags.iter().any(|f| ci.flags.contains(*f))])).collect())
}

// ---------------------------------------------------------------------------
//  DMI: system, board, BIOS, chassis, memory (udev reads SMBIOS memory without root)
// ---------------------------------------------------------------------------
fn dmi_tables(out: &mut Map<String, Value>) {
    let (major, minor) = read("/sys/class/dmi/id/bios_release")
        .and_then(|r| r.split_once('.').map(|(a, b)| (a.to_string(), b.to_string())))
        .map(|(a, b)| (json!(a.parse::<i64>().ok()), json!(b.parse::<i64>().ok())))
        .unwrap_or((Value::Null, Value::Null));
    out.insert("bios".into(), json!([{
        "Manufacturer": dmi("bios_vendor"),
        "SMBIOSBIOSVersion": dmi("bios_version"),
        "Version": dmi("bios_version"),
        "ReleaseDate": dmi("bios_date"),
        "SystemBiosMajorVersion": major,
        "SystemBiosMinorVersion": minor,
        "SerialNumber": Value::Null,
    }]));
    out.insert("board".into(), json!([{
        "Manufacturer": dmi("board_vendor"),
        "Product": dmi("board_name"),
        "Version": dmi("board_version"),
        "SerialNumber": dmi("board_serial"),
    }]));
    out.insert("csp".into(), json!([{
        "Vendor": dmi("sys_vendor"),
        "Name": dmi("product_name"),
        "Version": dmi("product_version"),
        "SKUNumber": dmi("product_sku"),
        "IdentifyingNumber": dmi("product_serial"),
        "UUID": dmi("product_uuid"),
    }]));
    let chassis: Option<i64> = read("/sys/class/dmi/id/chassis_type").and_then(|c| c.parse().ok());
    out.insert("enclosure".into(), json!([{
        "ChassisTypes": chassis.map(|c| vec![c]).unwrap_or_default(),
        "Manufacturer": dmi("chassis_vendor"),
        "Version": dmi("chassis_version"),
        "SerialNumber": dmi("chassis_serial"),
        "SMBIOSAssetTag": dmi("chassis_asset_tag"),
    }]));

    let props = kv(&sh("udevadm", &["info", "-q", "property", "-p", "/sys/devices/virtual/dmi/id"]));
    let mut mods = Vec::new();
    for i in 0..64 {
        let g = |k: &str| props.get(&format!("MEMORY_DEVICE_{i}_{k}")).cloned();
        if g("LOCATOR").is_none() && g("SIZE").is_none() {
            if i > 8 {
                break;
            }
            continue;
        }
        let Some(size) = g("SIZE").and_then(|s| s.parse::<u64>().ok()) else { continue };
        let kind = match g("TYPE").as_deref() {
            Some("DDR") => 20, Some("DDR2") => 21, Some("DDR3") => 24, Some("DDR4") => 26, Some("LPDDR") => 27,
            Some("LPDDR2") => 28, Some("LPDDR3") => 29, Some("LPDDR4") => 30, Some("DDR5") => 34, Some("LPDDR5") => 35,
            _ => 0,
        };
        let form = match g("FORM_FACTOR").as_deref() {
            Some("DIMM") => 8, Some("SODIMM") | Some("SO-DIMM") => 12, Some("RIMM") => 11, Some("TSOP") => 9, _ => 0,
        };
        let clean = |v: Option<String>| v.filter(|s| !is_rubbish(s));
        let volts = g("CONFIGURED_VOLTAGE").and_then(|v| v.parse::<f64>().ok()).map(|v| (v * 1000.0).round() as i64);
        mods.push(json!({
            "BankLabel": g("BANK_LOCATOR"),
            "DeviceLocator": g("LOCATOR"),
            "Capacity": size,
            "Speed": g("SPEED_MTS").and_then(|s| s.parse::<i64>().ok()),
            "ConfiguredClockSpeed": g("CONFIGURED_SPEED_MTS").and_then(|s| s.parse::<i64>().ok()),
            "Manufacturer": clean(g("MANUFACTURER")),
            "PartNumber": clean(g("PART_NUMBER")),
            "SerialNumber": clean(g("SERIAL_NUMBER")),
            "FormFactor": form,
            "SMBIOSMemoryType": kind,
            "ConfiguredVoltage": volts,
            "DataWidth": g("DATA_WIDTH").and_then(|s| s.parse::<i64>().ok()),
            "TotalWidth": g("TOTAL_WIDTH").and_then(|s| s.parse::<i64>().ok()),
            "Rank": g("RANK").and_then(|s| s.parse::<i64>().ok()),
        }));
    }
    out.insert("mem".into(), Value::Array(mods));
    let ecc = match props.get("MEMORY_ARRAY_EC_TYPE").map(|s| s.as_str()) {
        Some("None") => json!(3), Some("Parity") => json!(4), Some("Single-bit ECC") => json!(5), Some("Multi-bit ECC") => json!(6), Some("CRC") => json!(7),
        _ => Value::Null,
    };
    let max_kb = props.get("MEMORY_ARRAY_MAX_CAPACITY").and_then(|s| s.parse::<u64>().ok()).map(|b| b / 1024);
    let slots = props.get("MEMORY_ARRAY_NUM_DEVICES").cloned().or_else(|| {
        let n = (0..64).filter(|i| props.contains_key(&format!("MEMORY_DEVICE_{i}_LOCATOR"))).count();
        (n > 0).then(|| n.to_string())
    });
    out.insert("memarr".into(), json!([{"MaxCapacityEx": max_kb, "MemoryDevices": slots, "MemoryErrorCorrection": ecc}]));
}

// ---------------------------------------------------------------------------
//  OS, computer system, names, regional, time zone, page files
// ---------------------------------------------------------------------------
fn os_release() -> HashMap<String, String> {
    kv(&fs::read_to_string("/etc/os-release").or_else(|_| fs::read_to_string("/usr/lib/os-release")).unwrap_or_default())
}

/// First line of pacman.log: when the system was installed.
fn install_date() -> Value {
    let Ok(text) = fs::read_to_string("/var/log/pacman.log") else { return Value::Null };
    let first = text.lines().next().unwrap_or("");
    // "[2025-10-27T03:22:11+0200] [PACMAN] ..."
    first.strip_prefix('[').and_then(|r| r.get(..19)).map(|s| json!(s)).unwrap_or(Value::Null)
}

/// The block device mounted at `target`.
fn mount_source(target: &str) -> Option<String> {
    fs::read_to_string("/proc/self/mounts").ok()?.lines().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.get(1) == Some(&target)).then(|| f[0].to_string())
    })
}

fn os_tables(out: &mut Map<String, Value>, ci: &CpuInfo) {
    let rel = os_release();
    let m = meminfo();
    let g = |k: &str| m.get(k).copied().unwrap_or(0);
    let procs = fs::read_dir("/proc").map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())).count()).unwrap_or(0);
    let users: HashSet<String> = sh("who", &[]).lines().filter_map(|l| l.split_whitespace().next().map(String::from)).collect();
    let kernel = read("/proc/sys/kernel/osrelease");
    out.insert("os".into(), json!([{
        "Caption": rel.get("PRETTY_NAME").or(rel.get("NAME")),
        "Version": kernel,
        "OSArchitecture": if cfg!(target_pointer_width = "64") { "64-bit" } else { "32-bit" },
        "InstallDate": install_date(),
        "LastBootUpTime": iso(boot_time()),
        "SystemDirectory": "/usr/bin",
        "SystemDrive": mount_source("/"),
        "BootDevice": mount_source("/boot").or_else(|| mount_source("/efi")).or_else(|| mount_source("/boot/efi")),
        "Locale": win::ui_language(),
        "TotalVisibleMemorySize": g("MemTotal"),
        "FreePhysicalMemory": g("MemAvailable"),
        "TotalVirtualMemorySize": g("MemTotal") + g("SwapTotal"),
        "FreeVirtualMemory": g("MemAvailable") + g("SwapFree"),
        "SizeStoredInPagingFiles": g("SwapTotal"),
        "FreeSpaceInPagingFiles": g("SwapFree"),
        "NumberOfProcesses": procs,
        "NumberOfUsers": users.len(),
        "DataExecutionPrevention_Available": ci.flags.contains("nx"),
    }]));
    out.insert("winver".into(), json!({
        "display": rel.get("VERSION_ID").or(rel.get("BUILD_ID")).filter(|v| *v != "rolling"),
        "edition": rel.get("VARIANT").or(rel.get("ID")),
        "product": rel.get("NAME"),
        "ubr": Value::Null,
        "build": kernel,
        "product_id": Value::Null,
    }));
    let chassis: i64 = read("/sys/class/dmi/id/chassis_type").and_then(|c| c.parse().ok()).unwrap_or(0);
    let host = hostname();
    let domain = sh("hostname", &["-d"]).trim().to_string();
    out.insert("cs".into(), json!([{
        "Name": host,
        "Domain": if domain.is_empty() { Value::Null } else { json!(domain) },
        "PartOfDomain": false,
        "Manufacturer": dmi("sys_vendor"),
        "Model": dmi("product_name"),
        "SystemType": std::env::consts::ARCH,
        "SystemFamily": dmi("product_family"),
        "TotalPhysicalMemory": g("MemTotal") * 1024,
        "NumberOfProcessors": ci.sockets,
        "NumberOfLogicalProcessors": ci.threads,
        "UserName": win::user_name(),
        "PCSystemType": if (8..=14).contains(&chassis) || (30..=32).contains(&chassis) { 2 } else { 1 },
        "HypervisorPresent": ci.flags.contains("hypervisor"),
    }]));
    let fqdn = sh("hostname", &["-f"]).trim().to_string();
    out.insert("names".into(), json!({
        "netbios": host.to_uppercase(),
        "dns_host": host,
        "dns_domain": if domain.is_empty() { Value::Null } else { json!(domain) },
        "dns_full": if fqdn.is_empty() { json!(host) } else { json!(fqdn) },
    }));

    // time zone: /etc/localtime -> ../usr/share/zoneinfo/Europe/Kyiv
    let zone = fs::read_link("/etc/localtime").ok().map(|p| {
        let s = p.to_string_lossy().into_owned();
        s.split("zoneinfo/").nth(1).map(String::from).unwrap_or(s)
    });
    let now = Local::now();
    out.insert("timezone".into(), json!([{
        "Caption": zone,
        "StandardName": now.format("%Z").to_string(),
        "Bias": now.offset().local_minus_utc() / 60,
    }]));

    // swap areas
    let swaps: Vec<Value> = fs::read_to_string("/proc/swaps")
        .unwrap_or_default()
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (size, used) = (f.get(2)?.parse::<u64>().ok()?, f.get(3)?.parse::<u64>().ok()?);
            Some(json!({"Name": f[0], "AllocatedBaseSize": size / 1024, "CurrentUsage": used / 1024, "PeakUsage": used / 1024}))
        })
        .collect();
    out.insert("pagefile".into(), Value::Array(swaps));
}

/// `locale -k <category>` as a map.
fn locale_keys(category: &str) -> HashMap<String, String> {
    kv(&sh("locale", &["-k", category]))
}

fn regional() -> Value {
    let (addr, time, num, money, meas) = (locale_keys("LC_ADDRESS"), locale_keys("LC_TIME"), locale_keys("LC_NUMERIC"), locale_keys("LC_MONETARY"), locale_keys("LC_MEASUREMENT"));
    let days = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    // first_weekday counts from week-1stday (19971130 = a Sunday) starting at 1
    let first_day = time.get("first_weekday").and_then(|d| d.parse::<usize>().ok()).and_then(|d| days.get((d + 6) % 7)).map(|d| json!(d));
    let locale = std::env::var("LC_ALL").or_else(|_| std::env::var("LANG")).unwrap_or_default();
    json!({
        "locale": win::ui_language(),
        "name": locale,
        "language": addr.get("lang_name"),
        "country": addr.get("country_name"),
        "short_date": time.get("d_fmt"),
        "long_date": time.get("date_fmt"),
        "time": time.get("t_fmt"),
        "decimal": num.get("decimal_point"),
        "thousand": num.get("thousands_sep"),
        "currency": money.get("currency_symbol"),
        "currency_intl": money.get("int_curr_symbol").map(|s| s.trim().to_string()),
        "first_day": first_day,
        "metric": meas.get("measurement").map(|m| json!(m == "1")).unwrap_or(Value::Null),
        "keyboard": keyboard_layout(),
    })
}

/// The active keymap of the main keyboard (Hyprland), else XKB_DEFAULT_LAYOUT.
fn keyboard_layout() -> Value {
    let devs: Value = serde_json::from_str(&sh("hyprctl", &["devices", "-j"])).unwrap_or(Value::Null);
    if let Some(kbs) = devs.get("keyboards").and_then(|k| k.as_array()) {
        let main = kbs.iter().find(|k| k.get("main").and_then(|m| m.as_bool()) == Some(true)).or(kbs.first());
        if let Some(km) = main.and_then(|k| k.get("active_keymap")).and_then(|k| k.as_str()) {
            return json!(km);
        }
    }
    std::env::var("XKB_DEFAULT_LAYOUT").map(Value::String).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------
//  PCI / USB devices
// ---------------------------------------------------------------------------
struct Pci {
    slot: String,
    class_id: String,
    vendor: String,
    vendor_id: String,
    device: String,
    device_id: String,
    driver: String,
}

/// "Advanced Micro Devices, Inc. [AMD] [1022]" -> ("Advanced Micro Devices, Inc. [AMD]", "1022")
fn split_id(s: &str) -> (String, String) {
    match s.rfind(" [") {
        Some(i) if s.ends_with(']') => (s[..i].to_string(), s[i + 2..s.len() - 1].to_string()),
        _ => (s.to_string(), String::new()),
    }
}

fn pci_devices() -> Vec<Pci> {
    sh("lspci", &["-vmm", "-nn", "-k"])
        .split("\n\n")
        .filter_map(|b| {
            let m: HashMap<&str, &str> = b.lines().filter_map(|l| l.split_once(":\t")).collect();
            let (_, class_id) = split_id(m.get("Class")?);
            let (vendor, vendor_id) = split_id(m.get("Vendor").copied().unwrap_or(""));
            let (device, device_id) = split_id(m.get("Device").copied().unwrap_or(""));
            Some(Pci {
                slot: m.get("Slot")?.to_string(),
                class_id,
                vendor,
                vendor_id,
                device,
                device_id,
                driver: m.get("Driver").copied().unwrap_or("").to_string(),
            })
        })
        .collect()
}

impl Pci {
    fn name(&self) -> String {
        format!("{} {}", short_vendor(&self.vendor), self.device).trim().to_string()
    }
    fn pnp(&self) -> String {
        format!("PCI\\VEN_{}&DEV_{}\\{}", self.vendor_id.to_uppercase(), self.device_id.to_uppercase(), self.slot)
    }
    /// Windows-like device class.
    fn pnp_class(&self) -> &'static str {
        match self.class_id.get(..2).unwrap_or("") {
            "01" => "SCSIAdapter",
            "02" => "Net",
            "03" => "Display",
            "04" => "MEDIA",
            "06" => "System",
            "0c" if self.class_id.starts_with("0c03") => "USB",
            "0c" => "System",
            "08" => "System",
            "0d" => "Bluetooth",
            _ => "System",
        }
    }
}

/// "Advanced Micro Devices, Inc. [AMD/ATI]" -> "AMD/ATI"; "NVIDIA Corporation" -> "NVIDIA".
fn short_vendor(v: &str) -> String {
    if let (Some(a), Some(b)) = (v.rfind('['), v.rfind(']')) {
        if a < b {
            return v[a + 1..b].to_string();
        }
    }
    v.replace(" Corporation", "").replace(" Co., Ltd.", "").replace(", Inc.", "").replace(" Inc.", "").trim().to_string()
}

struct Usb {
    bus_dev: String,
    vid: String,
    pid: String,
    name: String,
    manufacturer: String,
    class: &'static str,
}

fn usb_class(code: &str) -> &'static str {
    match code {
        "01" => "MEDIA",
        "02" | "0a" => "Ports",
        "03" => "HIDClass",
        "06" => "Image",
        "07" => "Printer",
        "08" => "DiskDrive",
        "09" => "USB",
        "0e" => "Camera",
        "e0" => "Bluetooth",
        _ => "USBDevice",
    }
}

fn usb_devices() -> Vec<Usb> {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/sys/bus/usb/devices") else { return out };
    for e in dir.flatten() {
        let p = e.path();
        let (Some(vid), Some(pid)) = (read(p.join("idVendor")), read(p.join("idProduct"))) else { continue };
        let mut class = read(p.join("bDeviceClass")).unwrap_or_default();
        if class == "00" || class == "ef" {
            // per-interface: take the first interface's class
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(c) = read(p.join(format!("{name}:1.0/bInterfaceClass"))) {
                class = c;
            }
        }
        let product = read(p.join("product")).unwrap_or_else(|| format!("USB {vid}:{pid}"));
        let manufacturer = read(p.join("manufacturer")).unwrap_or_default();
        let (bus, dev) = (read_u64(p.join("busnum")).unwrap_or(0), read_u64(p.join("devnum")).unwrap_or(0));
        out.push(Usb { bus_dev: format!("{bus:03}-{dev:03}"), vid, pid, name: product, manufacturer, class: usb_class(&class) });
    }
    out.sort_by(|a, b| a.bus_dev.cmp(&b.bus_dev));
    out
}

fn device_tables(out: &mut Map<String, Value>, pci: &[Pci], usb: &[Usb]) {
    let mut pnp: Vec<Value> = pci
        .iter()
        .map(|p| json!({"Name": p.name(), "PNPClass": p.pnp_class(), "Manufacturer": short_vendor(&p.vendor), "Status": "OK", "DeviceID": p.pnp(), "Service": p.driver, "Present": true}))
        .collect();
    pnp.extend(usb.iter().filter(|u| u.vid != "1d6b").map(|u| {
        json!({
            "Name": u.name, "PNPClass": u.class, "Manufacturer": u.manufacturer, "Status": "OK",
            "DeviceID": format!("USB\\VID_{}&PID_{}\\{}", u.vid.to_uppercase(), u.pid.to_uppercase(), u.bus_dev), "Present": true,
        })
    }));
    out.insert("pnp".into(), Value::Array(pnp));
    out.insert("usb".into(), Value::Array(
        pci.iter().filter(|p| p.class_id.starts_with("0c03")).map(|p| json!({"Name": p.name(), "Manufacturer": short_vendor(&p.vendor), "PNPDeviceID": p.pnp(), "Status": "OK"})).collect(),
    ));
    // sound cards (ALSA), named after their PCI device when there is one
    let mut sound = Vec::new();
    for p in pci.iter().filter(|p| p.class_id.starts_with("0403") || p.class_id.starts_with("0401")) {
        sound.push(json!({"Name": p.name(), "Manufacturer": short_vendor(&p.vendor), "Status": "OK", "PNPDeviceID": p.pnp()}));
    }
    for u in usb.iter().filter(|u| u.class == "MEDIA") {
        sound.push(json!({"Name": u.name, "Manufacturer": u.manufacturer, "Status": "OK", "PNPDeviceID": format!("USB\\VID_{}&PID_{}", u.vid.to_uppercase(), u.pid.to_uppercase())}));
    }
    out.insert("sound".into(), Value::Array(sound));
}

// ---------------------------------------------------------------------------
//  Display: GPUs, monitors (EDID), desktop (Hyprland)
// ---------------------------------------------------------------------------
fn hypr_monitors() -> Vec<Value> {
    serde_json::from_str::<Value>(&sh("hyprctl", &["monitors", "-j"])).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()
}

fn gpu_tables(out: &mut Map<String, Value>, pci: &[Pci], mons: &[Value]) {
    let nvidia_mem: Vec<u64> = sh("nvidia-smi", &["--query-gpu=memory.total", "--format=csv,noheader,nounits"])
        .lines()
        .filter_map(|l| l.trim().parse::<u64>().ok().map(|mb| mb * 1024 * 1024))
        .collect();
    let nvidia_ver = read("/sys/module/nvidia/version");
    let kernel = read("/proc/sys/kernel/osrelease");
    let mode = mons.first();
    let mut nv = 0;
    let mut gpus = Vec::new();
    for p in pci.iter().filter(|p| p.class_id.starts_with("030") || p.class_id.starts_with("0380")) {
        let sys = PathBuf::from(format!("/sys/bus/pci/devices/0000:{}", p.slot));
        let vram = read_u64(sys.join("mem_info_vram_total")).or_else(|| {
            if p.driver.starts_with("nvidia") {
                nv += 1;
                nvidia_mem.get(nv - 1).copied()
            } else {
                None
            }
        });
        let version = if p.driver.starts_with("nvidia") { nvidia_ver.clone() } else { kernel.clone() };
        gpus.push(json!({
            "Name": p.name(),
            "VideoProcessor": p.device,
            "AdapterCompatibility": short_vendor(&p.vendor),
            "AdapterRAM": vram,
            "DriverVersion": version.map(|v| format!("{} {v}", p.driver)),
            "CurrentHorizontalResolution": mode.and_then(|m| m.get("width")).cloned(),
            "CurrentVerticalResolution": mode.and_then(|m| m.get("height")).cloned(),
            "CurrentRefreshRate": mode.and_then(|m| m.get("refreshRate")).and_then(|r| r.as_f64()).map(|r| r.round() as i64),
            "CurrentBitsPerPixel": mode.map(|_| 32),
            "PNPDeviceID": p.pnp(),
            "InstalledDisplayDrivers": p.driver,
            "Status": "OK",
        }));
    }
    out.insert("gpu".into(), Value::Array(gpus));
    out.insert("vram".into(), json!({}));
}

/// EDID (128-byte base block) -> WmiMonitorID + WmiMonitorBasicDisplayParams rows.
fn edid_rows(connector: &str, e: &[u8]) -> Option<(Value, Value)> {
    if e.len() < 128 || e[..8] != [0, 255, 255, 255, 255, 255, 255, 0] {
        return None;
    }
    let m = u16::from_be_bytes([e[8], e[9]]);
    let maker: String = [(m >> 10) & 31, (m >> 5) & 31, m & 31].iter().map(|c| (b'A' - 1 + *c as u8) as char).collect();
    let product = format!("{:04X}", u16::from_le_bytes([e[10], e[11]]));
    let mut name = String::new();
    let mut serial = String::new();
    for d in (54..126).step_by(18) {
        if e[d] == 0 && e[d + 1] == 0 {
            let text: String = e[d + 5..d + 18].iter().take_while(|b| **b != 0x0A).map(|b| *b as char).collect();
            match e[d + 3] {
                0xFC => name = text.trim().to_string(),
                0xFF => serial = text.trim().to_string(),
                _ => {}
            }
        }
    }
    if serial.is_empty() {
        let n = u32::from_le_bytes([e[12], e[13], e[14], e[15]]);
        if n != 0 {
            serial = n.to_string();
        }
    }
    let codes = |s: &str| Value::Array(s.chars().map(|c| json!(c as u32)).collect());
    let inst = format!("DISPLAY\\{maker}{product}\\{connector}_0");
    let id = json!({
        "InstanceName": inst,
        "UserFriendlyName": codes(&name),
        "ManufacturerName": codes(&maker),
        "ProductCodeID": codes(&product),
        "SerialNumberID": codes(&serial),
        "WeekOfManufacture": e[16],
        "YearOfManufacture": 1990 + e[17] as i64,
    });
    let params = json!({
        "InstanceName": inst,
        "MaxHorizontalImageSize": e[21],
        "MaxVerticalImageSize": e[22],
        "VideoInputType": (e[20] >> 7) & 1,
    });
    Some((id, params))
}

fn monitor_tables(out: &mut Map<String, Value>) {
    let (mut ids, mut params) = (Vec::new(), Vec::new());
    if let Ok(dir) = fs::read_dir("/sys/class/drm") {
        let mut entries: Vec<_> = dir.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            if read(p.join("status")).as_deref() != Some("connected") {
                continue;
            }
            let Ok(edid) = fs::read(p.join("edid")) else { continue };
            let connector = e.file_name().to_string_lossy().split_once('-').map(|(_, c)| c.to_string()).unwrap_or_default();
            if let Some((id, par)) = edid_rows(&connector, &edid) {
                ids.push(id);
                params.push(par);
            }
        }
    }
    out.insert("monitor_id".into(), Value::Array(ids));
    out.insert("monitor_params".into(), Value::Array(params));
    out.insert("desktopmon".into(), json!([]));
}

fn gsetting(schema: &str, key: &str) -> Option<String> {
    let s = sh("gsettings", &["get", schema, key]);
    let s = s.trim().trim_matches('\'').to_string();
    (!s.is_empty()).then_some(s)
}

fn desktop(mons: &[Value]) -> Value {
    let first = mons.first();
    let num = |m: Option<&Value>, k: &str| m.and_then(|m| m.get(k)).and_then(|v| v.as_f64());
    let (mut vw, mut vh) = (0.0f64, 0.0f64);
    for m in mons {
        let scale = num(Some(m), "scale").unwrap_or(1.0).max(0.1);
        vw = vw.max(num(Some(m), "x").unwrap_or(0.0) + num(Some(m), "width").unwrap_or(0.0) / scale);
        vh = vh.max(num(Some(m), "y").unwrap_or(0.0) + num(Some(m), "height").unwrap_or(0.0) / scale);
    }
    let dark = scope_common::palette::system_dark();
    let anim = gsetting("org.gnome.desktop.interface", "enable-animations").map(|v| v == "true");
    let aa = gsetting("org.gnome.desktop.interface", "font-antialiasing");
    json!({
        "width": num(first, "width").map(|v| v as i64),
        "height": num(first, "height").map(|v| v as i64),
        "bpp": first.map(|_| 32),
        "refresh": num(first, "refreshRate").map(|r| r.round() as i64),
        "dpi": num(first, "scale").map(|s| (s * 96.0).round() as i64),
        "monitors": if mons.is_empty() { Value::Null } else { json!(mons.len()) },
        "virtual": if vw > 0.0 { json!([vw as i64, vh as i64]) } else { json!([]) },
        "font_smoothing": aa.as_ref().map(|a| json!(a != "none")).unwrap_or(Value::Null),
        "cleartype": aa.map(|a| json!(a == "rgba")).unwrap_or(Value::Null),
        "animations": anim,
        "apps_light": if dark { 0 } else { 1 },
        "system_light": if dark { 0 } else { 1 },
        "wallpaper": Value::Null,
    })
}

// ---------------------------------------------------------------------------
//  Storage
// ---------------------------------------------------------------------------
fn lsblk() -> Vec<Value> {
    let out = sh("lsblk", &["-J", "-b", "-o", "NAME,KNAME,MODEL,SIZE,TRAN,ROTA,SERIAL,REV,TYPE,PHY-SEC,LOG-SEC,RM,FSTYPE,LABEL,UUID,VENDOR"]);
    serde_json::from_str::<Value>(&out).ok().and_then(|v| v.get("blockdevices").and_then(|b| b.as_array()).cloned()).unwrap_or_default()
}

fn bus_code(tran: &str) -> i64 {
    match tran {
        "nvme" => 17,
        "sata" => 11,
        "usb" => 7,
        "ata" => 3,
        "sas" => 10,
        "scsi" | "spi" => 1,
        "mmc" => 13,
        "iscsi" => 9,
        "fc" => 6,
        _ => 0,
    }
}

fn storage_tables(out: &mut Map<String, Value>, blocks: &[Value]) {
    let s = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(|x| x.trim().to_string()).filter(|x| !x.is_empty());
    let b = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_bool().or_else(|| x.as_str().map(|s| s == "1")));
    let (mut disks, mut phys, mut optical) = (Vec::new(), Vec::new(), Vec::new());
    let mut index = 0;
    for d in blocks {
        let kind = s(d, "type").unwrap_or_default();
        let name = s(d, "name").unwrap_or_default();
        if kind == "rom" {
            optical.push(json!({"Name": s(d, "model").unwrap_or_else(|| name.clone()), "Drive": format!("/dev/{name}"), "MediaType": "CD-ROM", "Manufacturer": s(d, "vendor")}));
            continue;
        }
        if kind != "disk" || name.starts_with("zram") || name.starts_with("loop") || name.starts_with("ram") {
            continue;
        }
        let tran = s(d, "tran").unwrap_or_default();
        let rota = b(d, "rota").unwrap_or(false);
        let parts = d.get("children").and_then(|c| c.as_array()).map(|c| c.len()).unwrap_or(0);
        let model = s(d, "model").or_else(|| s(d, "vendor")).unwrap_or_else(|| name.clone());
        disks.push(json!({
            "Model": model,
            "Size": d.get("size"),
            "InterfaceType": tran.to_uppercase(),
            "MediaType": if b(d, "rm") == Some(true) { "Removable Media" } else { "Fixed hard disk media" },
            "SerialNumber": s(d, "serial"),
            "FirmwareRevision": s(d, "rev"),
            "Partitions": parts,
            "BytesPerSector": d.get("log-sec"),
            "Index": index,
            "PNPDeviceID": format!("/dev/{name}"),
            "Status": "OK",
        }));
        phys.push(json!({
            "DeviceId": index.to_string(),
            "FriendlyName": model,
            "MediaType": if rota { 3 } else { 4 },
            "BusType": bus_code(&tran),
            "SpindleSpeed": if rota { Value::Null } else { json!(0) },
            "Size": d.get("size"),
        }));
        index += 1;
    }
    out.insert("disk".into(), Value::Array(disks));
    out.insert("physdisk".into(), Value::Array(phys));
    out.insert("optical".into(), Value::Array(optical));

    // labels / uuids / removable by device path
    let mut info: HashMap<String, (Option<String>, Option<String>, bool)> = HashMap::new();
    fn walk(v: &Value, parent_rm: bool, info: &mut HashMap<String, (Option<String>, Option<String>, bool)>) {
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(String::from).filter(|x| !x.is_empty());
        let rm = parent_rm || v.get("rm").and_then(|x| x.as_bool()) == Some(true);
        if let Some(n) = s("name") {
            info.insert(format!("/dev/{n}"), (s("label"), s("uuid"), rm));
        }
        for c in v.get("children").and_then(|c| c.as_array()).into_iter().flatten() {
            walk(c, rm, info);
        }
    }
    for d in blocks {
        walk(d, false, &mut info);
    }
    // mounted file systems (one row per device: btrfs subvolumes mount it many times)
    let df = sh("df", &["-B1", "--output=source,fstype,size,avail,target", "-x", "tmpfs", "-x", "devtmpfs", "-x", "squashfs", "-x", "overlay", "-x", "efivarfs"]);
    let mut seen = HashSet::new();
    let mut ld = Vec::new();
    for l in df.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 5 || !f[0].starts_with("/dev/") || !seen.insert(f[0].to_string()) {
            continue;
        }
        let target = f[4..].join(" ");
        let (label, uuid, rm) = info.get(f[0]).cloned().unwrap_or((None, None, false));
        ld.push(json!({
            "DeviceID": target,
            "VolumeName": label,
            "FileSystem": f[1],
            "Size": f[2].parse::<u64>().ok(),
            "FreeSpace": f[3].parse::<u64>().ok(),
            "DriveType": if rm { 2 } else { 3 },
            "VolumeSerialNumber": uuid,
        }));
    }
    out.insert("ldisk".into(), Value::Array(ld));
}

// ---------------------------------------------------------------------------
//  Network
// ---------------------------------------------------------------------------
fn prefix_mask(len: u32) -> String {
    let m: u32 = if len == 0 { 0 } else { u32::MAX << (32 - len.min(32)) };
    std::net::Ipv4Addr::from(m).to_string()
}

fn network_tables(out: &mut Map<String, Value>, pci: &[Pci]) {
    let addrs: Vec<Value> = serde_json::from_str(&sh("ip", &["-j", "addr"])).unwrap_or_default();
    let routes: Vec<Value> = serde_json::from_str(&sh("ip", &["-j", "-4", "route"])).unwrap_or_default();
    let dns: Vec<String> = fs::read_to_string("/etc/resolv.conf")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.strip_prefix("nameserver").map(|v| v.trim().to_string()))
        .collect();
    let search = fs::read_to_string("/etc/resolv.conf").unwrap_or_default().lines().find_map(|l| l.strip_prefix("search").map(|v| v.trim().to_string()));
    let gw = |dev: &str| -> Vec<String> {
        routes
            .iter()
            .filter(|r| r.get("dst").and_then(|d| d.as_str()) == Some("default") && r.get("dev").and_then(|d| d.as_str()) == Some(dev))
            .filter_map(|r| r.get("gateway").and_then(|g| g.as_str()).map(String::from))
            .collect()
    };
    let by_slot: HashMap<&str, &Pci> = pci.iter().map(|p| (p.slot.as_str(), p)).collect();
    let (mut nics, mut confs) = (Vec::new(), Vec::new());
    for a in &addrs {
        let ifname = a.get("ifname").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if ifname.is_empty() || ifname == "lo" {
            continue;
        }
        let index = a.get("ifindex").cloned().unwrap_or(Value::Null);
        let mac = a.get("address").and_then(|v| v.as_str()).map(|m| m.to_uppercase());
        let sys = PathBuf::from(format!("/sys/class/net/{ifname}"));
        let device = fs::read_link(sys.join("device")).ok();
        let up = a.get("operstate").and_then(|v| v.as_str()) == Some("UP");
        if let Some(dev) = device {
            // a physical adapter
            let slot = dev.file_name().map(|f| f.to_string_lossy().trim_start_matches("0000:").to_string()).unwrap_or_default();
            let p = by_slot.get(slot.as_str());
            let wireless = sys.join("wireless").exists() || sys.join("phy80211").exists();
            let speed = read(sys.join("speed")).and_then(|s| s.parse::<i64>().ok()).filter(|s| *s > 0).map(|mb| mb * 1_000_000);
            nics.push(json!({
                "Name": p.map(|p| p.name()).unwrap_or_else(|| ifname.clone()),
                "Manufacturer": p.map(|p| short_vendor(&p.vendor)),
                "MACAddress": mac,
                "Speed": speed,
                "NetConnectionID": ifname,
                "NetEnabled": up,
                "AdapterType": if wireless { "Wireless (802.11)" } else { "Ethernet 802.3" },
                "Index": index,
                "PNPDeviceID": p.map(|p| p.pnp()),
            }));
        }
        let infos = a.get("addr_info").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        if infos.is_empty() {
            continue;
        }
        let ips: Vec<String> = infos.iter().filter_map(|i| i.get("local").and_then(|v| v.as_str()).map(String::from)).collect();
        let masks: Vec<String> = infos
            .iter()
            .filter(|i| i.get("family").and_then(|v| v.as_str()) == Some("inet"))
            .filter_map(|i| i.get("prefixlen").and_then(|v| v.as_u64()).map(|p| prefix_mask(p as u32)))
            .collect();
        let dhcp = infos.iter().any(|i| i.get("dynamic").and_then(|v| v.as_bool()) == Some(true));
        confs.push(json!({
            "Index": index,
            "Description": ifname,
            "IPAddress": ips,
            "IPSubnet": masks,
            "DefaultIPGateway": gw(&ifname),
            "DNSServerSearchOrder": dns,
            "DHCPEnabled": dhcp,
            "MACAddress": mac,
            "DNSDomain": search,
            "DNSHostName": hostname(),
            "MTU": a.get("mtu"),
        }));
    }
    out.insert("nic".into(), Value::Array(nics));
    out.insert("nicconf".into(), Value::Array(confs));
    out.insert("routes".into(), Value::Array(
        routes
            .iter()
            .map(|r| {
                let dst = r.get("dst").and_then(|d| d.as_str()).unwrap_or("");
                json!({
                    "DestinationPrefix": if dst == "default" { "0.0.0.0/0".to_string() } else if dst.contains('/') { dst.to_string() } else { format!("{dst}/32") },
                    "NextHop": r.get("gateway").and_then(|g| g.as_str()).unwrap_or("0.0.0.0"),
                    "RouteMetric": r.get("metric").cloned().unwrap_or(json!(0)),
                    "InterfaceAlias": r.get("dev"),
                })
            })
            .collect(),
    ));
}

// ---------------------------------------------------------------------------
//  Power, input devices, printers
// ---------------------------------------------------------------------------
fn power_supplies() -> Vec<(PathBuf, String)> {
    fs::read_dir("/sys/class/power_supply")
        .map(|d| d.flatten().filter_map(|e| Some((e.path(), read(e.path().join("type"))?))).collect())
        .unwrap_or_default()
}

fn power_profile() -> Option<String> {
    let p = sh("powerprofilesctl", &["get"]).trim().to_string();
    if !p.is_empty() {
        return Some(p);
    }
    read("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
}

fn power_tables(out: &mut Map<String, Value>) {
    let supplies = power_supplies();
    let mains: Vec<bool> = supplies.iter().filter(|(_, t)| t == "Mains").filter_map(|(p, _)| read_u64(p.join("online")).map(|o| o == 1)).collect();
    // system batteries only (not a gamepad's): scope "Device" marks peripherals
    let bats: Vec<&PathBuf> = supplies.iter().filter(|(p, t)| t == "Battery" && read(p.join("scope")).as_deref() != Some("Device")).map(|(p, _)| p).collect();
    let profile = power_profile();
    let mut info = Map::new();
    info.insert("ac".into(), if mains.is_empty() { if bats.is_empty() { json!(true) } else { Value::Null } } else { json!(mains.iter().any(|m| *m)) });
    info.insert("no_battery".into(), json!(bats.is_empty()));
    let mut rows = Vec::new();
    let (mut st, mut full, mut cyc) = (Vec::new(), Vec::new(), Vec::new());
    for p in &bats {
        let pct = read_u64(p.join("capacity"));
        if info.get("percent").is_none() {
            info.insert("percent".into(), json!(pct));
        }
        // µWh / µAh -> mWh (charge in µAh is turned into mWh with the design voltage)
        let volt_min = read_u64(p.join("voltage_min_design")).map(|v| v as f64 / 1e6);
        let energy = |e: &str, c: &str| read_u64(p.join(e)).map(|v| v / 1000).or_else(|| Some((read_u64(p.join(c))? as f64 / 1e3 * volt_min?) as u64));
        let chem = match read(p.join("technology")).as_deref() {
            Some("Li-ion") => json!(6), Some("Li-poly") => json!(8), Some("NiMH") => json!(5), Some("NiCd") => json!(4), _ => Value::Null,
        };
        let name = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        rows.push(json!({
            "Name": read(p.join("model_name")).unwrap_or(name.clone()),
            "DeviceID": name,
            "EstimatedChargeRemaining": pct,
            "DesignVoltage": volt_min.map(|v| (v * 1000.0) as i64),
            "Chemistry": chem,
        }));
        st.push(json!({"DesignedCapacity": energy("energy_full_design", "charge_full_design"), "ManufactureName": read(p.join("manufacturer")), "SerialNumber": read(p.join("serial_number")), "DeviceName": read(p.join("model_name"))}));
        full.push(json!({"FullChargedCapacity": energy("energy_full", "charge_full")}));
        cyc.push(json!({"CycleCount": read_u64(p.join("cycle_count"))}));
    }
    info.insert("saver".into(), json!(profile.as_deref() == Some("power-saver") || profile.as_deref() == Some("powersave")));
    info.insert("hibernate".into(), Value::Null);
    info.insert("fast_startup".into(), Value::Null);
    out.insert("power".into(), Value::Object(info));
    out.insert("battery".into(), Value::Array(rows));
    out.insert("battery_static".into(), Value::Array(st));
    out.insert("battery_full".into(), Value::Array(full));
    out.insert("battery_cycle".into(), Value::Array(cyc));
    // power_scheme() shows what is between the last parentheses
    out.insert("powerscheme".into(), json!([profile.map(|p| format!("Power profile ({p})"))]));
}

fn input_tables(out: &mut Map<String, Value>) {
    let text = fs::read_to_string("/proc/bus/input/devices").unwrap_or_default();
    let layout = keyboard_layout();
    let (mut kbs, mut mice) = (Vec::new(), Vec::new());
    let mut seen = HashSet::new();
    for block in text.split("\n\n") {
        let mut name = String::new();
        let mut handlers = String::new();
        let mut phys = String::new();
        let mut ev = String::new();
        for l in block.lines() {
            if let Some(n) = l.strip_prefix("N: Name=") {
                name = n.trim_matches('"').to_string();
            } else if let Some(h) = l.strip_prefix("H: Handlers=") {
                handlers = h.to_string();
            } else if let Some(p) = l.strip_prefix("P: Phys=") {
                phys = p.to_string();
            } else if let Some(e) = l.strip_prefix("B: EV=") {
                ev = e.to_string();
            }
        }
        // virtual devices have no physical path; a real keyboard repeats keys (EV_REP)
        if name.is_empty() || phys.is_empty() || !seen.insert(name.clone()) {
            continue;
        }
        let evbits = u64::from_str_radix(&ev, 16).unwrap_or(0);
        if handlers.contains("kbd") && evbits & (1 << 20) != 0 && handlers.contains("leds") {
            kbs.push(json!({"Name": name, "Description": name, "Layout": layout}));
        } else if handlers.contains("mouse") {
            mice.push(json!({"Name": name, "Manufacturer": Value::Null}));
        }
    }
    out.insert("keyboard".into(), Value::Array(kbs));
    out.insert("mouse".into(), Value::Array(mice));
}

fn printer_table() -> Value {
    let default = sh("lpstat", &["-d"]).split(':').nth(1).map(|s| s.trim().to_string()).unwrap_or_default();
    Value::Array(
        sh("lpstat", &["-v"])
            .lines()
            .filter_map(|l| {
                // "device for NAME: URI"
                let rest = l.strip_prefix("device for ")?;
                let (name, uri) = rest.split_once(": ")?;
                Some(json!({"Name": name, "PortName": uri, "Default": name == default, "Network": !uri.starts_with("usb:"), "Shared": Value::Null}))
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
//  Software: kernel modules, autostart, packages, updates, fonts, users
// ---------------------------------------------------------------------------
fn modules() -> Value {
    Value::Array(
        fs::read_to_string("/proc/modules")
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                let name = *f.first()?;
                let users = f.get(3).map(|u| u.trim_end_matches(',').replace(',', ", ")).filter(|u| u != "-").unwrap_or_default();
                Some(json!({
                    "Name": name,
                    "DisplayName": name,
                    "State": f.get(4).map(|s| if *s == "Live" { "Running" } else { *s }),
                    "StartMode": "Kernel",
                    "PathName": Value::Null,
                    "ServiceType": "Kernel Driver",
                    "Description": if users.is_empty() { Value::Null } else { json!(users) },
                }))
            })
            .collect(),
    )
}

/// XDG autostart entries and Hyprland exec-once lines.
fn startup() -> Value {
    let home = std::env::var("HOME").unwrap_or_default();
    let user = win::user_name();
    let mut rows = Vec::new();
    for (dir, who) in [(format!("{home}/.config/autostart"), user.as_str()), ("/etc/xdg/autostart".to_string(), "All users")] {
        let Ok(d) = fs::read_dir(&dir) else { continue };
        let mut entries: Vec<_> = d.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "desktop")).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let text = fs::read_to_string(e.path()).unwrap_or_default();
            let props = kv(&text);
            if props.get("Hidden").map(|h| h == "true").unwrap_or(false) {
                continue;
            }
            if let Some(only) = props.get("OnlyShowIn") {
                if !only.to_lowercase().contains("hyprland") {
                    continue;
                }
            }
            rows.push(json!({
                "Name": props.get("Name").cloned().unwrap_or_else(|| e.file_name().to_string_lossy().into_owned()),
                "Command": props.get("Exec"),
                "Location": e.path().display().to_string(),
                "User": who,
            }));
        }
    }
    let conf = format!("{home}/.config/hypr/hyprland.conf");
    for l in fs::read_to_string(&conf).unwrap_or_default().lines() {
        let l = l.trim();
        if let Some(cmd) = l.strip_prefix("exec-once").map(|r| r.trim_start().trim_start_matches('=').trim()) {
            let prog = cmd.split_whitespace().find(|w| !w.contains('=')).unwrap_or(cmd);
            rows.push(json!({"Name": Path::new(prog).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(), "Command": cmd, "Location": conf, "User": user}));
        }
    }
    Value::Array(rows)
}

/// pacman's local database: explicitly installed packages.
fn programs() -> Value {
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/var/lib/pacman/local") else { return json!([]) };
    for e in dir.flatten() {
        let Ok(text) = fs::read_to_string(e.path().join("desc")) else { continue };
        let mut fields: HashMap<String, String> = HashMap::new();
        let mut key = String::new();
        for l in text.lines() {
            if l.starts_with('%') && l.ends_with('%') {
                key = l.trim_matches('%').to_string();
            } else if !l.is_empty() && !key.is_empty() {
                fields.entry(key.clone()).or_insert_with(|| l.to_string());
            }
        }
        if fields.get("REASON").map(|r| r == "1").unwrap_or(false) {
            continue; // installed as a dependency
        }
        let date = fields
            .get("INSTALLDATE")
            .and_then(|d| d.parse::<i64>().ok())
            .and_then(|t| Local.timestamp_opt(t, 0).single())
            .map(|d| d.format("%Y%m%d").to_string())
            .unwrap_or_default();
        let packager = fields.get("PACKAGER").map(|p| p.split('<').next().unwrap_or(p).trim().to_string()).unwrap_or_default();
        out.push(json!({
            "name": fields.get("NAME"),
            "version": fields.get("VERSION"),
            "publisher": packager,
            "date": date,
            "size": fields.get("SIZE").and_then(|s| s.parse::<u64>().ok()).map(|b| b / 1024),
            "location": fields.get("URL"),
        }));
    }
    out.sort_by_key(|p| p.get("name").and_then(|n| n.as_str()).unwrap_or("").to_lowercase());
    Value::Array(out)
}

/// Recent package upgrades from pacman.log, newest first (the "updates" page).
fn updates() -> Value {
    let text = fs::read_to_string("/var/log/pacman.log").unwrap_or_default();
    let mut rows: Vec<Value> = text
        .lines()
        .filter(|l| l.contains("[ALPM] upgraded ") || l.contains("[ALPM] installed "))
        .filter_map(|l| {
            let when = l.strip_prefix('[')?.get(..19)?;
            let rest = l.split("[ALPM] ").nth(1)?;
            let (verb, rest) = rest.split_once(' ')?;
            let (pkg, ver) = rest.split_once(' ')?;
            Some(json!({"HotFixID": pkg, "Description": format!("{verb} {}", ver.trim_matches(|c| c == '(' || c == ')')), "InstalledOn": when, "InstalledBy": "pacman"}))
        })
        .collect();
    rows.reverse();
    rows.truncate(500);
    Value::Array(rows)
}

fn fonts() -> Value {
    let out = sh("fc-list", &["--format", "%{family[0]}|%{style[0]}|%{fontformat}|%{file}\n"]);
    let mut seen = HashSet::new();
    let mut rows: Vec<Value> = out
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.splitn(4, '|').collect();
            if f.len() < 4 {
                return None;
            }
            let name = if f[1].is_empty() || f[1] == "Regular" { f[0].to_string() } else { format!("{} {}", f[0], f[1]) };
            let file = Path::new(f[3]).file_name().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
            seen.insert((name.clone(), file.clone())).then(|| json!({"name": name, "type": f[2], "file": file}))
        })
        .collect();
    rows.sort_by_key(|f| f.get("name").and_then(|n| n.as_str()).unwrap_or("").to_lowercase());
    Value::Array(rows)
}

fn accounts(out: &mut Map<String, Value>) {
    let users: Vec<Value> = passwd()
        .into_iter()
        .filter(|f| f[2].parse::<u32>().map(|u| u == 0 || (1000..65534).contains(&u)).unwrap_or(false))
        .map(|f| {
            let shell = &f[6];
            json!({
                "Name": f[0],
                "FullName": f[4].split(',').next().unwrap_or(""),
                "Disabled": shell.ends_with("nologin") || shell.ends_with("false"),
                "Description": format!("{} · {}", f[5], shell),
                "SID": format!("UID {}", f[2]),
                "PasswordRequired": Value::Null,
            })
        })
        .collect();
    let groups: Vec<Value> = fs::read_to_string("/etc/group")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() >= 4).then(|| json!({"Name": f[0], "Description": f[3].replace(',', ", "), "SID": format!("GID {}", f[2])}))
        })
        .collect();
    out.insert("user".into(), Value::Array(users));
    out.insert("group".into(), Value::Array(groups));
}

// ---------------------------------------------------------------------------
//  Firmware, security
// ---------------------------------------------------------------------------
fn firmware() -> Value {
    let uefi = Path::new("/sys/firmware/efi").exists();
    let sb = fs::read_dir("/sys/firmware/efi/efivars").ok().and_then(|d| {
        d.flatten().find(|e| e.file_name().to_string_lossy().starts_with("SecureBoot-")).and_then(|e| fs::read(e.path()).ok()).and_then(|b| b.get(4).map(|v| *v == 1))
    });
    json!({"type": if uefi { "UEFI" } else { "BIOS (Legacy)" }, "secure_boot": sb})
}

fn security_tables(out: &mut Map<String, Value>) {
    let tpm = Path::new("/sys/class/tpm/tpm0");
    out.insert("tpm".into(), if tpm.exists() {
        json!([{
            "IsEnabled_InitialValue": true,
            "IsActivated_InitialValue": true,
            "SpecVersion": read(tpm.join("tpm_version_major")).map(|v| format!("{v}.0")),
        }])
    } else {
        json!([])
    });
    // LUKS volumes stand in for BitLocker
    let crypt: Vec<Value> = sh("lsblk", &["-rno", "NAME,FSTYPE"])
        .lines()
        .filter_map(|l| l.split_once(' ').filter(|(_, t)| *t == "crypto_LUKS").map(|(n, _)| json!({"DriveLetter": format!("/dev/{n}"), "ProtectionStatus": 1})))
        .collect();
    out.insert("bitlocker".into(), Value::Array(crypt));
    let fw: Vec<Value> = ["firewalld", "ufw", "nftables", "iptables"]
        .iter()
        .filter(|s| !sh("systemctl", &["list-unit-files", "--no-legend", &format!("{s}.service")]).trim().is_empty())
        .map(|s| json!({"Name": s, "Enabled": sh("systemctl", &["is-active", &format!("{s}.service")]).trim() == "active"}))
        .collect();
    out.insert("firewall".into(), Value::Array(fw));
}

// ---------------------------------------------------------------------------
//  Everything at once (called off the UI thread)
// ---------------------------------------------------------------------------
pub fn collect() -> Map<String, Value> {
    let programs = std::thread::spawn(programs);
    let fonts = std::thread::spawn(fonts);
    let updates = std::thread::spawn(updates);
    let blocks = std::thread::spawn(lsblk);
    let pci = std::thread::spawn(pci_devices);

    let mut out = Map::new();
    let ci = cpuinfo();
    let caches = caches();
    out.insert("cpu".into(), cpu_table(&ci, &caches));
    out.insert("cache".into(), Value::Array(caches.iter().map(|(n, kb)| json!({"Purpose": n, "InstalledSize": kb})).collect()));
    out.insert("cpureg".into(), json!({
        "name": ci.first.get("model name"),
        "vendor": ci.first.get("vendor_id"),
        "identifier": cpu_identifier(&ci),
        "mhz": read_u64("/sys/devices/system/cpu/cpu0/cpufreq/cpuinfo_max_freq").map(|k| k / 1000),
    }));
    out.insert("cpu_features".into(), cpu_features(&ci));
    dmi_tables(&mut out);
    os_tables(&mut out, &ci);
    out.insert("regional".into(), regional());
    let mons = hypr_monitors();
    let pci = pci.join().unwrap_or_default();
    let usb = usb_devices();
    device_tables(&mut out, &pci, &usb);
    gpu_tables(&mut out, &pci, &mons);
    monitor_tables(&mut out);
    out.insert("desktop".into(), desktop(&mons));
    storage_tables(&mut out, &blocks.join().unwrap_or_default());
    network_tables(&mut out, &pci);
    power_tables(&mut out);
    input_tables(&mut out);
    out.insert("printer".into(), printer_table());
    out.insert("driver".into(), modules());
    out.insert("startup".into(), startup());
    accounts(&mut out);
    out.insert("firmware".into(), firmware());
    security_tables(&mut out);
    out.insert("programs".into(), programs.join().unwrap_or(json!([])));
    out.insert("fonts".into(), fonts.join().unwrap_or(json!([])));
    out.insert("hotfix".into(), updates.join().unwrap_or(json!([])));
    // Windows-only classes: empty, so their pages say "not found" (or are hidden)
    for key in ["dxfiles", "av", "fwprod", "as", "share", "eventlog", "slot", "port", "uac", "defender", "secureboot"] {
        out.entry(key.to_string()).or_insert(json!([]));
    }
    out
}

// ---------------------------------------------------------------------------
//  On-demand readers
// ---------------------------------------------------------------------------
/// [(sensor, °C)] from hwmon (CPU, GPU, NVMe, ...); no root needed.
pub fn thermal() -> Vec<(String, f64)> {
    let mut zones = Vec::new();
    let Ok(dir) = fs::read_dir("/sys/class/hwmon") else { return zones };
    let mut hw: Vec<_> = dir.flatten().map(|e| e.path()).collect();
    hw.sort();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for p in hw {
        let name = read(p.join("name")).unwrap_or_else(|| "hwmon".into());
        if name.starts_with("ps_controller") || name.contains("battery") {
            continue;
        }
        let n = counts.entry(name.clone()).or_insert(0);
        *n += 1;
        let shown = if *n > 1 { format!("{name} {}", n) } else { name.clone() };
        let mut inputs: Vec<_> = fs::read_dir(&p)
            .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|f| f.starts_with("temp") && f.ends_with("_input")).collect())
            .unwrap_or_default();
        inputs.sort();
        for f in inputs {
            let Some(milli) = read(p.join(&f)).and_then(|v| v.parse::<f64>().ok()) else { continue };
            let label = read(p.join(f.replace("_input", "_label")));
            let c = (milli / 100.0).round() / 10.0;
            if c <= -40.0 || c >= 150.0 {
                continue;
            }
            zones.push((match label { Some(l) => format!("{shown} {l}"), None => shown.clone() }, c));
        }
    }
    zones
}

/// {disk index: SMART counters} — smartctl, root only.
pub fn disk_health() -> Map<String, Value> {
    let mut map = Map::new();
    if !win::is_admin() {
        return map;
    }
    let mut index = 0;
    for d in lsblk() {
        let name = d.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if d.get("type").and_then(|v| v.as_str()) != Some("disk") || name.starts_with("zram") || name.starts_with("loop") {
            continue;
        }
        let j: Value = serde_json::from_str(&sh("smartctl", &["-j", "-a", &format!("/dev/{name}")])).unwrap_or(Value::Null);
        let nv = j.get("nvme_smart_health_information_log");
        let temp = j.pointer("/temperature/current").cloned().unwrap_or(Value::Null);
        let hours = j.pointer("/power_on_time/hours").cloned().unwrap_or(Value::Null);
        map.insert(index.to_string(), json!({
            "DeviceId": index.to_string(),
            "Temperature": temp,
            "TemperatureMax": Value::Null,
            "Wear": nv.and_then(|n| n.get("percentage_used")).cloned(),
            "PowerOnHours": hours,
            "ReadErrorsUncorrected": nv.and_then(|n| n.get("media_errors")).cloned(),
            "WriteErrorsUncorrected": Value::Null,
        }));
        index += 1;
    }
    map
}

fn clock_ticks() -> f64 {
    100.0 // USER_HZ on every mainstream architecture
}

pub fn processes() -> Vec<Proc> {
    let users = user_names();
    let boot = boot_time();
    let mut out = Vec::new();
    let Ok(dir) = fs::read_dir("/proc") else { return out };
    for e in dir.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let p = e.path();
        let Ok(status) = fs::read_to_string(p.join("status")) else { continue };
        let field = |k: &str| status.lines().find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()));
        let name = field("Name:").unwrap_or_default();
        let uid: u32 = field("Uid:").and_then(|u| u.split_whitespace().next().and_then(|x| x.parse().ok())).unwrap_or(0);
        let rss_kb: u64 = field("VmRSS:").and_then(|v| v.split_whitespace().next().and_then(|x| x.parse().ok())).unwrap_or(0);
        let threads = field("Threads:").and_then(|t| t.parse().ok()).unwrap_or(0);
        let started = fs::read_to_string(p.join("stat"))
            .ok()
            .and_then(|s| s.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(19).and_then(|v| v.parse::<f64>().ok())))
            .map(|ticks| boot + ticks / clock_ticks())
            .unwrap_or(0.0);
        out.push(Proc {
            pid,
            name,
            user: users.get(&uid).cloned().unwrap_or_else(|| uid.to_string()),
            mem: rss_kb * 1024,
            threads,
            exe: fs::read_link(p.join("exe")).map(|x| x.display().to_string()).unwrap_or_default(),
            started,
        });
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

pub fn process_count() -> usize {
    fs::read_dir("/proc").map(|d| d.flatten().filter(|e| e.file_name().to_string_lossy().chars().all(|c| c.is_ascii_digit())).count()).unwrap_or(0)
}

pub fn process_names() -> Vec<(u32, String)> {
    processes().into_iter().map(|p| (p.pid, p.name)).collect()
}

const TCP_STATES: [&str; 12] = ["", "ESTABLISHED", "SYN_SENT", "SYN_RECV", "FIN_WAIT1", "FIN_WAIT2", "TIME_WAIT", "CLOSE", "CLOSE_WAIT", "LAST_ACK", "LISTEN", "CLOSING"];

/// "0100007F:0035" (little-endian words) -> "127.0.0.1:53"
fn sock_addr(hex: &str, v6: bool) -> Option<(String, bool)> {
    let (ip, port) = hex.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let bytes: Vec<u8> = (0..ip.len() / 2).filter_map(|i| u8::from_str_radix(&ip[2 * i..2 * i + 2], 16).ok()).collect();
    let (text, zero) = if v6 && bytes.len() == 16 {
        let mut b = [0u8; 16];
        for w in 0..4 {
            for k in 0..4 {
                b[w * 4 + k] = bytes[w * 4 + 3 - k];
            }
        }
        let a = std::net::Ipv6Addr::from(b);
        (a.to_string(), a.is_unspecified())
    } else if bytes.len() == 4 {
        let a = std::net::Ipv4Addr::new(bytes[3], bytes[2], bytes[1], bytes[0]);
        (a.to_string(), a.is_unspecified())
    } else {
        return None;
    };
    Some((format!("{text}:{port}"), zero && port == 0))
}

pub fn connections() -> Vec<Conn> {
    // socket inode -> pid (only our own processes unless root)
    let mut owner: HashMap<String, u32> = HashMap::new();
    let names: HashMap<u32, String> = process_names().into_iter().collect();
    for pid in names.keys() {
        let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        for fd in fds.flatten() {
            if let Ok(t) = fs::read_link(fd.path()) {
                if let Some(inode) = t.to_string_lossy().strip_prefix("socket:[").and_then(|r| r.strip_suffix(']')) {
                    owner.insert(inode.to_string(), *pid);
                }
            }
        }
    }
    let mut out = Vec::new();
    for (file, proto, v6) in [("tcp", "TCP", false), ("tcp6", "TCP6", true), ("udp", "UDP", false), ("udp6", "UDP6", true)] {
        let text = fs::read_to_string(format!("/proc/net/{file}")).unwrap_or_default();
        for l in text.lines().skip(1) {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 10 {
                continue;
            }
            let (Some((local, _)), Some((remote, remote_zero))) = (sock_addr(f[1], v6), sock_addr(f[2], v6)) else { continue };
            let state = if proto.starts_with("TCP") { usize::from_str_radix(f[3], 16).ok().and_then(|s| TCP_STATES.get(s)).copied().unwrap_or("") } else { "" };
            let pid = owner.get(f[9]).copied().unwrap_or(0);
            out.push(Conn {
                proto: proto.into(),
                local,
                remote: if remote_zero { String::new() } else { remote },
                state: state.into(),
                pid,
                process: names.get(&pid).cloned().unwrap_or_default(),
            });
        }
    }
    out.sort_by(|a, b| (&a.proto, &a.state, &a.local).cmp(&(&b.proto, &b.state, &b.local)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_addresses() {
        assert_eq!(sock_addr("0100007F:0035", false).unwrap().0, "127.0.0.1:53");
        assert!(sock_addr("00000000:0000", false).unwrap().1);
        assert_eq!(sock_addr("00000000000000000000000001000000:0016", true).unwrap().0, "::1:22");
    }

    #[test]
    fn masks_and_ids() {
        assert_eq!(prefix_mask(24), "255.255.255.0");
        assert_eq!(prefix_mask(0), "0.0.0.0");
        assert_eq!(split_id("NVIDIA Corporation [10de]"), ("NVIDIA Corporation".into(), "10de".into()));
        assert_eq!(short_vendor("Advanced Micro Devices, Inc. [AMD/ATI]"), "AMD/ATI");
        assert!(is_rubbish("To be filled by O.E.M."));
    }

    #[test]
    fn collects_this_machine() {
        let d = collect();
        for key in ["cpu", "os", "cs", "mem", "disk", "ldisk", "nic", "gpu", "programs"] {
            assert!(d.contains_key(key), "{key}");
        }
        assert!(!d["cpu"][0]["Name"].is_null());
    }
}
