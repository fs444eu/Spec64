//! System information for SpecScope — everything the pages show comes from here.
//!
//! * [`collect`]      PowerShell runs that read all WMI / CIM classes at once (a few
//!                    seconds), plus the registry and file versions.
//! * [`thermal`]      ACPI thermal zones (admin only, often unsupported by firmware).
//! * [`disk_health`]  SMART reliability counters (admin only).
//! * [`processes`] / [`connections`]: read on demand for their pages.
//! * [`private_values`] / [`hide_private`]: reports without personal data.
//!
//! No UI code here; values are returned raw (bytes, MHz, ...) and formatted by the pages.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::ptr::null_mut;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde_json::{json, Map, Value};
use winreg::enums::*;
use winreg::{RegKey, RegValue};

use scope_common::win::{self, from_wide};

use crate::val::Get;

// ---------------------------------------------------------------------------
//  WMI / CIM — PowerShell processes for every class
// ---------------------------------------------------------------------------
/// key: (namespace, class, properties, filter)
pub const CIM: &[(&str, &str, &str, &str, &str)] = &[
    ("cs", "root/cimv2", "Win32_ComputerSystem",
     "Name,Domain,Workgroup,PartOfDomain,Manufacturer,Model,SystemType,SystemFamily,TotalPhysicalMemory,NumberOfProcessors,NumberOfLogicalProcessors,UserName,PCSystemType,HypervisorPresent,BootupState", ""),
    ("os", "root/cimv2", "Win32_OperatingSystem",
     "Caption,Version,BuildNumber,OSArchitecture,InstallDate,LastBootUpTime,RegisteredUser,Organization,SerialNumber,SystemDirectory,WindowsDirectory,Locale,CountryCode,OSLanguage,TotalVisibleMemorySize,FreePhysicalMemory,TotalVirtualMemorySize,FreeVirtualMemory,SizeStoredInPagingFiles,FreeSpaceInPagingFiles,BootDevice,SystemDrive,NumberOfProcesses,NumberOfUsers,CurrentTimeZone,EncryptionLevel,DataExecutionPrevention_Available", ""),
    ("cpu", "root/cimv2", "Win32_Processor",
     "Name,Manufacturer,Description,NumberOfCores,NumberOfEnabledCore,NumberOfLogicalProcessors,MaxClockSpeed,CurrentClockSpeed,ExtClock,L2CacheSize,L3CacheSize,SocketDesignation,ProcessorId,Architecture,AddressWidth,DataWidth,VirtualizationFirmwareEnabled,VMMonitorModeExtensions,SecondLevelAddressTranslationExtensions,Revision,Family,Stepping,CurrentVoltage,Caption,UpgradeMethod,Status", ""),
    ("cache", "root/cimv2", "Win32_CacheMemory", "Purpose,InstalledSize,Level,Associativity", ""),
    ("board", "root/cimv2", "Win32_BaseBoard", "Manufacturer,Product,Version,SerialNumber", ""),
    ("bios", "root/cimv2", "Win32_BIOS",
     "Manufacturer,SMBIOSBIOSVersion,ReleaseDate,Version,SMBIOSMajorVersion,SMBIOSMinorVersion,SerialNumber,EmbeddedControllerMajorVersion,EmbeddedControllerMinorVersion,SystemBiosMajorVersion,SystemBiosMinorVersion", ""),
    ("csp", "root/cimv2", "Win32_ComputerSystemProduct", "UUID,IdentifyingNumber,Vendor,Name,Version,SKUNumber", ""),
    ("enclosure", "root/cimv2", "Win32_SystemEnclosure", "ChassisTypes,Manufacturer,SerialNumber,SMBIOSAssetTag,Version", ""),
    ("mem", "root/cimv2", "Win32_PhysicalMemory",
     "BankLabel,DeviceLocator,Capacity,Speed,ConfiguredClockSpeed,Manufacturer,PartNumber,SerialNumber,FormFactor,SMBIOSMemoryType,ConfiguredVoltage,MinVoltage,MaxVoltage,DataWidth,TotalWidth,Rank", ""),
    ("memarr", "root/cimv2", "Win32_PhysicalMemoryArray", "MaxCapacityEx,MemoryDevices,MemoryErrorCorrection", ""),
    ("gpu", "root/cimv2", "Win32_VideoController",
     "Name,AdapterRAM,DriverVersion,DriverDate,VideoProcessor,AdapterCompatibility,CurrentHorizontalResolution,CurrentVerticalResolution,CurrentRefreshRate,CurrentBitsPerPixel,AdapterDACType,PNPDeviceID,VideoModeDescription,InstalledDisplayDrivers,Status", ""),
    ("monitor_id", "root/wmi", "WmiMonitorID",
     "InstanceName,UserFriendlyName,ManufacturerName,ProductCodeID,SerialNumberID,YearOfManufacture,WeekOfManufacture", ""),
    ("monitor_params", "root/wmi", "WmiMonitorBasicDisplayParams", "InstanceName,MaxHorizontalImageSize,MaxVerticalImageSize,VideoInputType", ""),
    ("desktopmon", "root/cimv2", "Win32_DesktopMonitor", "Name,MonitorManufacturer,MonitorType,ScreenWidth,ScreenHeight,PNPDeviceID", ""),
    ("sound", "root/cimv2", "Win32_SoundDevice", "Name,Manufacturer,Status,PNPDeviceID", ""),
    ("disk", "root/cimv2", "Win32_DiskDrive",
     "Model,Size,InterfaceType,MediaType,SerialNumber,FirmwareRevision,Partitions,BytesPerSector,Index,PNPDeviceID,Status,TotalCylinders,TotalHeads,TotalSectors,SectorsPerTrack", ""),
    ("physdisk", "root/Microsoft/Windows/Storage", "MSFT_PhysicalDisk",
     "DeviceId,FriendlyName,MediaType,BusType,HealthStatus,Size,SpindleSpeed,FirmwareVersion,SerialNumber", ""),
    ("ldisk", "root/cimv2", "Win32_LogicalDisk", "DeviceID,VolumeName,FileSystem,Size,FreeSpace,DriveType,VolumeSerialNumber,Compressed", ""),
    ("optical", "root/cimv2", "Win32_CDROMDrive", "Name,Drive,MediaType,Manufacturer", ""),
    ("nic", "root/cimv2", "Win32_NetworkAdapter",
     "Name,Manufacturer,MACAddress,Speed,NetConnectionID,NetEnabled,AdapterType,Index,PNPDeviceID,NetConnectionStatus", "PhysicalAdapter=True"),
    ("nicconf", "root/cimv2", "Win32_NetworkAdapterConfiguration",
     "Index,Description,IPAddress,IPSubnet,DefaultIPGateway,DNSServerSearchOrder,DHCPEnabled,DHCPServer,DHCPLeaseObtained,DHCPLeaseExpires,MACAddress,DNSDomain,DNSHostName,MTU", "IPEnabled=True"),
    ("battery", "root/cimv2", "Win32_Battery", "Name,DeviceID,EstimatedChargeRemaining,BatteryStatus,DesignVoltage,Chemistry,EstimatedRunTime", ""),
    ("battery_static", "root/wmi", "BatteryStaticData", "DesignedCapacity,ManufactureName,SerialNumber,DeviceName", ""),
    ("battery_full", "root/wmi", "BatteryFullChargedCapacity", "FullChargedCapacity", ""),
    ("battery_cycle", "root/wmi", "BatteryCycleCount", "CycleCount", ""),
    ("usb", "root/cimv2", "Win32_USBController", "Name,Manufacturer,PNPDeviceID,Status", ""),
    ("pnp", "root/cimv2", "Win32_PnPEntity", "Name,PNPClass,Manufacturer,Status,DeviceID,Service,Present", ""),
    ("printer", "root/cimv2", "Win32_Printer",
     "Name,DriverName,PortName,Default,Network,Shared,PrinterStatus,HorizontalResolution,VerticalResolution", ""),
    ("keyboard", "root/cimv2", "Win32_Keyboard", "Name,Description,Layout,PNPDeviceID", ""),
    ("mouse", "root/cimv2", "Win32_PointingDevice", "Name,Manufacturer,NumberOfButtons,HardwareType,PNPDeviceID", ""),
    ("driver", "root/cimv2", "Win32_SystemDriver", "Name,DisplayName,State,StartMode,PathName,ServiceType,Description", ""),
    ("startup", "root/cimv2", "Win32_StartupCommand", "Name,Command,Location,User", ""),
    ("hotfix", "root/cimv2", "Win32_QuickFixEngineering", "HotFixID,Description,InstalledOn,InstalledBy", ""),
    ("av", "root/SecurityCenter2", "AntiVirusProduct", "displayName,productState,pathToSignedReportingExe,timestamp", ""),
    ("fwprod", "root/SecurityCenter2", "FirewallProduct", "displayName,productState", ""),
    ("as", "root/SecurityCenter2", "AntiSpywareProduct", "displayName,productState", ""),
    ("user", "root/cimv2", "Win32_UserAccount",
     "Name,FullName,Disabled,Description,SID,PasswordRequired,PasswordExpires,Lockout", "LocalAccount=True"),
    ("group", "root/cimv2", "Win32_Group", "Name,Description,SID", "LocalAccount=True"),
    ("share", "root/cimv2", "Win32_Share", "Name,Path,Description,Type", ""),
    ("tpm", "root/cimv2/security/microsofttpm", "Win32_Tpm",
     "IsEnabled_InitialValue,IsActivated_InitialValue,IsOwned_InitialValue,ManufacturerIdTxt,ManufacturerVersion,SpecVersion", ""),
    ("bitlocker", "root/cimv2/security/microsoftvolumeencryption", "Win32_EncryptableVolume",
     "DriveLetter,ProtectionStatus,ConversionStatus,EncryptionMethod", ""),
    ("timezone", "root/cimv2", "Win32_TimeZone", "Caption,StandardName,DaylightName,Bias", ""),
    ("pagefile", "root/cimv2", "Win32_PageFileUsage", "Name,AllocatedBaseSize,CurrentUsage,PeakUsage", ""),
    ("eventlog", "root/cimv2", "Win32_NTEventlogFile", "LogfileName,NumberOfRecords,FileSize,MaxFileSize,Name", ""),
    ("slot", "root/cimv2", "Win32_SystemSlot", "SlotDesignation,CurrentUsage,ConnectorType,MaxDataWidth", ""),
    ("port", "root/cimv2", "Win32_PortConnector",
     "ExternalReferenceDesignator,InternalReferenceDesignator,PortType,ConnectorType", ""),
];

/// Extra one-off commands; each must print a single value or object.
pub const PS_EXTRA: &[(&str, &str)] = &[
    ("secureboot", "try { Confirm-SecureBootUEFI } catch { $null }"),
    ("firewall", "Get-NetFirewallProfile | Select-Object Name,Enabled"),
    ("routes", "Get-NetRoute -AddressFamily IPv4 | Select-Object DestinationPrefix,NextHop,RouteMetric,InterfaceAlias,ifIndex"),
    ("powerscheme", "(powercfg /getactivescheme) -join ''"),
    ("defender", "Get-MpComputerStatus | Select-Object AMServiceEnabled,AntivirusEnabled,RealTimeProtectionEnabled,AntivirusSignatureVersion,AntivirusSignatureLastUpdated,QuickScanEndTime,FullScanEndTime"),
    ("uac", "(Get-ItemProperty HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System).EnableLUA"),
];

/// Without admin rights these classes wait ~5 s for "access denied"; skip them.
const ADMIN_ONLY: &[&str] = &["tpm", "bitlocker", "secureboot"];
/// Queries are split over this many parallel PowerShell runs.
const PS_PROCESSES: usize = 3;

fn ps_script(keys: &[&str]) -> String {
    let mut lines = vec![
        "$ErrorActionPreference='SilentlyContinue'".to_string(),
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8".to_string(),
        "$r=@{}".to_string(),
    ];
    for key in keys {
        if let Some((_, ns, cls, props, flt)) = CIM.iter().find(|c| c.0 == *key) {
            let f = if flt.is_empty() { String::new() } else { format!(" -Filter '{flt}'") };
            lines.push(format!("$r['{key}']=@(Get-CimInstance -Namespace {ns} -ClassName {cls}{f} | Select-Object -Property {props})"));
        } else if let Some((_, cmd)) = PS_EXTRA.iter().find(|c| c.0 == *key) {
            lines.push(format!("$r['{key}']=@({cmd})"));
        }
    }
    lines.push("$r | ConvertTo-Json -Depth 4 -Compress".into());
    lines.join("\n")
}

fn as_list(v: Option<Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Array(vec![]),
        Some(Value::Array(a)) => Value::Array(a),
        Some(other) => Value::Array(vec![other]),
    }
}

/// {key: [row, ...]} for every class in CIM (+ PS_EXTRA). Missing -> [].
pub fn query_cim() -> Map<String, Value> {
    let admin = win::is_admin();
    let keys: Vec<&str> = CIM
        .iter()
        .map(|c| c.0)
        .chain(PS_EXTRA.iter().map(|c| c.0))
        .filter(|k| admin || !ADMIN_ONLY.contains(k))
        .collect();
    let chunks: Vec<Vec<&'static str>> = (0..PS_PROCESSES)
        .map(|i| keys.iter().skip(i).step_by(PS_PROCESSES).map(|k| -> &'static str {
            CIM.iter().map(|c| c.0).chain(PS_EXTRA.iter().map(|c| c.0)).find(|x| x == k).unwrap()
        }).collect())
        .collect();
    let handles: Vec<_> = chunks
        .into_iter()
        .map(|chunk| {
            std::thread::spawn(move || {
                let out = win::powershell(&ps_script(&chunk), Duration::from_secs(120));
                match out.find('{') {
                    Some(i) => serde_json::from_str::<Map<String, Value>>(&out[i..]).unwrap_or_default(),
                    None => Map::new(),
                }
            })
        })
        .collect();
    let mut data = Map::new();
    for h in handles {
        if let Ok(part) = h.join() {
            data.extend(part);
        }
    }
    let mut out = Map::new();
    for key in CIM.iter().map(|c| c.0).chain(PS_EXTRA.iter().map(|c| c.0)) {
        out.insert(key.to_string(), as_list(data.remove(key)));
    }
    out
}

/// CIM datetime from ConvertTo-Json ("/Date(ms)/" or ISO / DMTF) -> local time.
pub fn cim_date(v: &Value) -> Option<NaiveDateTime> {
    let v = match v {
        Value::Null => return None,
        Value::Object(o) => o.get("value").filter(|x| crate::val::truthy(x)).or_else(|| o.get("DateTime"))?,
        other => other,
    };
    let s = crate::val::py_str(v)?;
    if let Some(i) = s.find("/Date(") {
        let rest = &s[i + 6..];
        let num: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
        let ms: i64 = num.parse().ok()?;
        return Local.timestamp_millis_opt(ms).single().map(|d| d.naive_local());
    }
    if s.len() >= 14 && s[..14].chars().all(|c| c.is_ascii_digit()) {
        return NaiveDateTime::parse_from_str(&s[..14], "%Y%m%d%H%M%S").ok();
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(s.get(..19).unwrap_or(&s), "%Y-%m-%dT%H:%M:%S") {
        return Some(d);
    }
    let day = s.split(' ').next().unwrap_or("");
    for fmt in ["%m/%d/%Y", "%d.%m.%Y", "%Y-%m-%d"] {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(day, fmt) {
            return d.and_hms_opt(0, 0, 0);
        }
    }
    None
}

/// WmiMonitorID strings come as arrays of UTF-16 code units.
pub fn wmi_chars(v: &Value) -> String {
    match v {
        Value::Array(a) => a
            .iter()
            .filter_map(|c| c.as_u64())
            .filter(|&c| c != 0)
            .filter_map(|c| char::from_u32(c as u32))
            .collect::<String>()
            .trim()
            .to_string(),
        Value::Null => String::new(),
        other => crate::val::py_str(other).unwrap_or_default(),
    }
}

// ---------------------------------------------------------------------------
//  Registry, file versions, CPU feature flags
// ---------------------------------------------------------------------------
fn reg_to_json(v: &RegValue) -> Value {
    match v.vtype {
        REG_SZ | REG_EXPAND_SZ => {
            let words: Vec<u16> = v.bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Value::String(from_wide(&words))
        }
        REG_MULTI_SZ => {
            let words: Vec<u16> = v.bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Value::Array(
                String::from_utf16_lossy(&words)
                    .split('\0')
                    .filter(|s| !s.is_empty())
                    .map(|s| Value::String(s.to_string()))
                    .collect(),
            )
        }
        REG_DWORD if v.bytes.len() >= 4 => json!(u32::from_le_bytes(v.bytes[..4].try_into().unwrap())),
        REG_QWORD if v.bytes.len() >= 8 => json!(u64::from_le_bytes(v.bytes[..8].try_into().unwrap())),
        _ => {
            // REG_BINARY: little-endian integer (int.from_bytes(raw, "little"))
            let mut n: u128 = 0;
            for (i, b) in v.bytes.iter().take(16).enumerate() {
                n |= (*b as u128) << (8 * i);
            }
            json!(n as u64)
        }
    }
}

/// A registry value as JSON (None when it can't be read).
pub fn reg_value(root: winreg::HKEY, path: &str, name: &str) -> Option<Value> {
    let key = RegKey::predef(root).open_subkey(path).ok()?;
    key.get_raw_value(name).ok().map(|v| reg_to_json(&v))
}

fn reg_or_null(root: winreg::HKEY, path: &str, name: &str) -> Value {
    reg_value(root, path, name).unwrap_or(Value::Null)
}

pub fn installed_programs() -> Value {
    let roots = [
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall"),
        (HKEY_CURRENT_USER, r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall"),
    ];
    let mut seen = HashSet::new();
    let mut out: Vec<Value> = Vec::new();
    for (root, path) in roots {
        let Ok(key) = RegKey::predef(root).open_subkey(path) else { continue };
        for sub in key.enum_keys().flatten() {
            let Ok(k) = key.open_subkey(&sub) else { continue };
            let g = |n: &str| k.get_raw_value(n).ok().map(|v| reg_to_json(&v)).unwrap_or(Value::Null);
            let name = g("DisplayName");
            if !crate::val::truthy(&name) || g("SystemComponent") == json!(1) || crate::val::truthy(&g("ParentKeyName")) {
                continue;
            }
            let name = crate::val::py_str(&name).unwrap_or_default();
            let ver = crate::val::py_str(&g("DisplayVersion")).unwrap_or_default();
            if !seen.insert((name.clone(), ver.clone())) {
                continue;
            }
            out.push(json!({
                "name": name,
                "version": ver,
                "publisher": crate::val::py_str(&g("Publisher")).unwrap_or_default(),
                "date": crate::val::py_str(&g("InstallDate")).unwrap_or_default(),
                "size": g("EstimatedSize"),
                "location": crate::val::py_str(&g("InstallLocation")).unwrap_or_default(),
            }));
        }
    }
    out.sort_by_key(|p| p.s("name").unwrap_or_default().to_lowercase());
    Value::Array(out)
}

pub fn installed_fonts() -> Value {
    let re = fancy_regex::Regex::new(r"^(.*?)\s*\((\w+)\)\s*$").unwrap();
    let mut fonts: Vec<Value> = Vec::new();
    for root in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let Ok(k) = RegKey::predef(root).open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Fonts") else { continue };
        for (name, value) in k.enum_values().flatten() {
            let file = crate::val::py_str(&reg_to_json(&value)).unwrap_or_default();
            let file = Path::new(&file).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(file);
            let (n, t) = match re.captures(&name).ok().flatten() {
                Some(c) => (c.get(1).map_or("", |m| m.as_str()).to_string(), c.get(2).map_or("", |m| m.as_str()).to_string()),
                None => (name.clone(), String::new()),
            };
            fonts.push(json!({"name": n, "type": t, "file": file}));
        }
    }
    fonts.sort_by_key(|f| f.s("name").unwrap_or_default().to_lowercase());
    Value::Array(fonts)
}

pub const DIRECTX_FILES: &[&str] = &[
    "d3d9.dll", "d3d10.dll", "d3d10_1.dll", "d3d11.dll", "d3d12.dll", "d3d12core.dll", "dxgi.dll", "d2d1.dll",
    "dwrite.dll", "d3dcompiler_47.dll", "dxcore.dll", "ddraw.dll", "dinput8.dll", "xinput1_4.dll", "xaudio2_9.dll",
    "dsound.dll", "opengl32.dll", "vulkan-1.dll", "mfplat.dll", "dxva2.dll",
];

pub fn directx_files() -> Value {
    let sysdir = Path::new(&win::windows_dir()).join("System32");
    let mut out = Vec::new();
    for name in DIRECTX_FILES {
        let path = sysdir.join(name);
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        out.push(json!({"name": name, "version": win::file_version(&path), "size": meta.len(), "date": mtime}));
    }
    Value::Array(out)
}

/// IsProcessorFeaturePresent ids
pub const CPU_FEATURES: &[(&str, u32)] = &[
    ("MMX", 3), ("SSE", 6), ("SSE2", 10), ("SSE3", 13), ("SSSE3", 36), ("SSE4.1", 37), ("SSE4.2", 38),
    ("AVX", 39), ("AVX2", 40), ("AVX-512F", 41), ("NX / DEP", 12), ("RDRAND", 28), ("RDTSCP", 32),
    ("CMPXCHG16B", 30), ("Virtualization (VT-x / AMD-V)", 21), ("SLAT", 20), ("ARM NEON", 19),
];

pub fn cpu_features() -> Value {
    use windows_sys::Win32::System::Threading::IsProcessorFeaturePresent;
    Value::Array(
        CPU_FEATURES
            .iter()
            .map(|(name, id)| json!([name, unsafe { IsProcessorFeaturePresent(*id as _) } != 0]))
            .collect(),
    )
}

pub fn windows_display_version() -> Value {
    let path = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let hk = HKEY_LOCAL_MACHINE;
    let display = reg_value(hk, path, "DisplayVersion")
        .filter(crate::val::truthy)
        .or_else(|| reg_value(hk, path, "ReleaseId"))
        .unwrap_or(Value::Null);
    json!({
        "display": display,
        "edition": reg_or_null(hk, path, "EditionID"),
        "product": reg_or_null(hk, path, "ProductName"),
        "ubr": reg_or_null(hk, path, "UBR"),
        "build": reg_or_null(hk, path, "CurrentBuild"),
        "product_id": reg_or_null(hk, path, "ProductId"),
    })
}

pub fn cpu_registry() -> Value {
    let path = r"HARDWARE\DESCRIPTION\System\CentralProcessor\0";
    let hk = HKEY_LOCAL_MACHINE;
    let name = reg_value(hk, path, "ProcessorNameString").and_then(|v| crate::val::py_str(&v)).unwrap_or_default();
    json!({
        "name": name.trim(),
        "vendor": reg_or_null(hk, path, "VendorIdentifier"),
        "identifier": reg_or_null(hk, path, "Identifier"),
        "mhz": reg_or_null(hk, path, "~MHz"),
    })
}

fn spi(action: u32) -> Option<i64> {
    use windows_sys::Win32::UI::WindowsAndMessaging::SystemParametersInfoW;
    let mut val: i32 = 0;
    let ok = unsafe { SystemParametersInfoW(action, 0, &mut val as *mut i32 as _, 0) };
    if ok != 0 { Some(val as i64) } else { None }
}

pub fn desktop_info() -> Value {
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC};
    use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics;
    let hdc = unsafe { GetDC(null_mut()) };
    let caps = |i: i32| unsafe { GetDeviceCaps(hdc, i) };
    let (width, height, bpp, refresh, mut dpi) = (caps(118), caps(117), caps(12), caps(116), caps(88));
    unsafe { ReleaseDC(null_mut(), hdc) };
    let sys_dpi = unsafe { GetDpiForSystem() };
    if sys_dpi != 0 {
        dpi = sys_dpi as i32;
    }
    let personalize = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    let hk = HKEY_CURRENT_USER;
    json!({
        "width": width,
        "height": height,
        "bpp": bpp,
        "refresh": refresh,
        "dpi": dpi,
        "monitors": unsafe { GetSystemMetrics(80) },
        "virtual": [unsafe { GetSystemMetrics(78) }, unsafe { GetSystemMetrics(79) }],
        "font_smoothing": spi(0x004A),
        "cleartype": spi(0x200A) == Some(2),
        "animations": spi(0x1042),
        "apps_light": reg_or_null(hk, personalize, "AppsUseLightTheme"),
        "system_light": reg_or_null(hk, personalize, "SystemUsesLightTheme"),
        "transparency": reg_or_null(hk, personalize, "EnableTransparency"),
        "wallpaper": reg_or_null(hk, r"Control Panel\Desktop", "WallPaper"),
    })
}

fn locale_info(lctype: u32) -> Value {
    use windows_sys::Win32::Globalization::GetLocaleInfoEx;
    let mut buf = [0u16; 128];
    let n = unsafe { GetLocaleInfoEx(std::ptr::null(), lctype, buf.as_mut_ptr(), 128) };
    if n > 0 { Value::String(from_wide(&buf)) } else { Value::Null }
}

pub fn regional_info() -> Value {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), 85) };
    let days = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
    let first = crate::val::py_str(&locale_info(0x100C)).unwrap_or_default();
    let first_day = first.parse::<usize>().ok().filter(|&i| i < 7).map(|i| Value::String(days[i].into())).unwrap_or(Value::Null);
    let metric = match crate::val::py_str(&locale_info(0x0D)).as_deref() {
        Some("0") => Value::Bool(true),
        Some("1") => Value::Bool(false),
        _ => Value::Null,
    };
    json!({
        "locale": from_wide(&buf),
        "name": locale_info(0x02),
        "language": locale_info(0x1001),
        "country": locale_info(0x1002),
        "short_date": locale_info(0x1F),
        "long_date": locale_info(0x20),
        "time": locale_info(0x1003),
        "decimal": locale_info(0x0E),
        "thousand": locale_info(0x0F),
        "currency": locale_info(0x14),
        "currency_intl": locale_info(0x15),
        "first_day": first_day,
        "metric": metric,
        "keyboard": reg_or_null(HKEY_CURRENT_USER, r"Keyboard Layout\Preload", "1"),
    })
}

pub fn computer_names() -> Value {
    use windows_sys::Win32::System::SystemInformation::GetComputerNameExW;
    let mut names = Map::new();
    for (key, kind) in [("netbios", 0), ("dns_host", 1), ("dns_domain", 2), ("dns_full", 3), ("physical_netbios", 4), ("physical_dns_host", 5)] {
        let mut size = 0u32;
        unsafe { GetComputerNameExW(kind, null_mut(), &mut size) };
        let mut buf = vec![0u16; size as usize + 1];
        let mut size2 = buf.len() as u32;
        if unsafe { GetComputerNameExW(kind, buf.as_mut_ptr(), &mut size2) } != 0 {
            names.insert(key.into(), Value::String(from_wide(&buf)));
        }
    }
    Value::Object(names)
}

pub fn power_info() -> Value {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    let mut st: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let mut info = Map::new();
    if unsafe { GetSystemPowerStatus(&mut st) } != 0 {
        info.insert("ac".into(), match st.ACLineStatus { 0 => json!(false), 1 => json!(true), _ => Value::Null });
        info.insert("no_battery".into(), json!(st.BatteryFlag & 128 != 0));
        info.insert("percent".into(), if st.BatteryLifePercent == 255 { Value::Null } else { json!(st.BatteryLifePercent) });
        info.insert("life".into(), if st.BatteryLifeTime == u32::MAX { Value::Null } else { json!(st.BatteryLifeTime) });
        info.insert("saver".into(), json!(st.SystemStatusFlag != 0));
    }
    let hk = HKEY_LOCAL_MACHINE;
    info.insert("hibernate".into(), reg_or_null(hk, r"SYSTEM\CurrentControlSet\Control\Power", "HibernateEnabled"));
    info.insert("fast_startup".into(), reg_or_null(hk, r"SYSTEM\CurrentControlSet\Control\Session Manager\Power", "HiberbootEnabled"));
    Value::Object(info)
}

const GPU_CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

/// {adapter name: dedicated video memory in bytes} — Win32_VideoController caps at 4 GB.
pub fn gpu_memory() -> Value {
    let mut out = Map::new();
    let Ok(root) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(GPU_CLASS) else { return Value::Object(out) };
    for sub in root.enum_keys().flatten() {
        if !sub.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let Ok(k) = root.open_subkey(&sub) else { continue };
        let Ok(name) = k.get_value::<String, _>("DriverDesc") else { continue };
        let mut size: Option<u64> = None;
        for value in ["HardwareInformation.qwMemorySize", "HardwareInformation.MemorySize"] {
            if let Ok(raw) = k.get_raw_value(value) {
                size = reg_to_json(&raw).as_u64();
                break;
            }
        }
        if let Some(s) = size.filter(|&s| s > 0) {
            out.insert(name, json!(s));
        }
    }
    Value::Object(out)
}

pub fn firmware_info() -> Value {
    use windows_sys::Win32::System::SystemInformation::GetFirmwareType;
    let mut kind = 0;
    let t = if unsafe { GetFirmwareType(&mut kind) } != 0 {
        match kind {
            1 => json!("BIOS (Legacy)"),
            2 => json!("UEFI"),
            _ => Value::Null,
        }
    } else {
        Value::Null
    };
    let sb = reg_value(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\SecureBoot\State", "UEFISecureBootEnabled");
    json!({"type": t, "secure_boot": sb.map(|v| json!(crate::val::truthy(&v))).unwrap_or(Value::Null)})
}

// ---------------------------------------------------------------------------
//  Everything at once (called off the UI thread)
// ---------------------------------------------------------------------------
pub fn collect() -> Map<String, Value> {
    let cim = std::thread::spawn(query_cim);
    let programs = std::thread::spawn(installed_programs);
    let fonts = std::thread::spawn(installed_fonts);
    let dx = std::thread::spawn(directx_files);
    let mut data = cim.join().unwrap_or_default();
    data.insert("programs".into(), programs.join().unwrap_or(Value::Array(vec![])));
    data.insert("fonts".into(), fonts.join().unwrap_or(Value::Array(vec![])));
    data.insert("dxfiles".into(), dx.join().unwrap_or(Value::Array(vec![])));
    data.insert("cpu_features".into(), cpu_features());
    data.insert("winver".into(), windows_display_version());
    data.insert("cpureg".into(), cpu_registry());
    data.insert("desktop".into(), desktop_info());
    data.insert("regional".into(), regional_info());
    data.insert("names".into(), computer_names());
    data.insert("power".into(), power_info());
    data.insert("vram".into(), gpu_memory());
    data.insert("firmware".into(), firmware_info());
    data
}

// ---------------------------------------------------------------------------
//  On-demand readers
// ---------------------------------------------------------------------------
/// [(zone, °C)] from MSAcpi_ThermalZoneTemperature; [] when unavailable.
pub fn thermal() -> Vec<(String, f64)> {
    let script = "$ErrorActionPreference='SilentlyContinue';\
                  [Console]::OutputEncoding=[Text.Encoding]::UTF8;\
                  @(Get-CimInstance -Namespace root/wmi -ClassName MSAcpi_ThermalZoneTemperature \
                  | Select-Object InstanceName,CurrentTemperature) | ConvertTo-Json -Compress";
    let out = win::powershell(script, Duration::from_secs(15));
    let rows = match serde_json::from_str::<Value>(&out) {
        Ok(v) => as_list(Some(v)),
        Err(_) => return Vec::new(),
    };
    let mut zones = Vec::new();
    for r in rows.as_array().unwrap() {
        let Some(t) = r.g("CurrentTemperature").as_f64().filter(|t| *t > 0.0) else { continue };
        let inst = r.s("InstanceName").unwrap_or_default();
        let name = inst.rsplit('\\').next().unwrap_or("").replace("_0", "");
        let c = ((t / 10.0 - 273.15) * 10.0).round() / 10.0;
        zones.push((if name.is_empty() { "ACPI".to_string() } else { name }, c));
    }
    zones
}

/// {DeviceId: reliability counters (SMART)} of the physical disks. Needs Administrator.
pub fn disk_health() -> Map<String, Value> {
    if !win::is_admin() {
        return Map::new();
    }
    let script = "$ErrorActionPreference='SilentlyContinue';\
                  [Console]::OutputEncoding=[Text.Encoding]::UTF8;\
                  @(Get-PhysicalDisk | ForEach-Object { $c = $_ | Get-StorageReliabilityCounter;\
                  New-Object psobject -Property @{DeviceId=$_.DeviceId;Temperature=$c.Temperature;\
                  TemperatureMax=$c.TemperatureMax;Wear=$c.Wear;PowerOnHours=$c.PowerOnHours;\
                  ReadErrorsTotal=$c.ReadErrorsTotal;WriteErrorsTotal=$c.WriteErrorsTotal;\
                  ReadErrorsUncorrected=$c.ReadErrorsUncorrected;\
                  WriteErrorsUncorrected=$c.WriteErrorsUncorrected}}) | ConvertTo-Json -Compress";
    let out = win::powershell(script, Duration::from_secs(30));
    let mut map = Map::new();
    if let Ok(v) = serde_json::from_str::<Value>(&out) {
        for r in as_list(Some(v)).as_array().unwrap() {
            let id = crate::val::py_str(r.g("DeviceId")).unwrap_or_else(|| "None".into());
            map.insert(id, r.clone());
        }
    }
    map
}

/// One running process.
#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: u32,
    pub name: String,
    pub user: String,
    pub mem: u64,
    pub threads: u32,
    pub exe: String,
    /// Unix time it started, 0 when unknown.
    pub started: f64,
}

fn filetime_to_unix(ft: windows_sys::Win32::Foundation::FILETIME) -> f64 {
    let t = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    if t == 0 {
        return 0.0;
    }
    t as f64 / 1e7 - 11_644_473_600.0
}

fn token_user(process: windows_sys::Win32::Foundation::HANDLE, cache: &mut HashMap<Vec<u8>, String>) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Security::{GetLengthSid, GetTokenInformation, LookupAccountSidW, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows_sys::Win32::System::Threading::OpenProcessToken;
    let mut token = null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return String::new();
    }
    let mut need = 0u32;
    unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut need) };
    let mut buf = vec![0u64; (need as usize).div_ceil(8).max(1)];
    let ok = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as _, need, &mut need) };
    unsafe { CloseHandle(token) };
    if ok == 0 {
        return String::new();
    }
    let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
    let len = unsafe { GetLengthSid(sid) } as usize;
    let key = unsafe { std::slice::from_raw_parts(sid as *const u8, len) }.to_vec();
    if let Some(u) = cache.get(&key) {
        return u.clone();
    }
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut nl, mut dl, mut use_) = (256u32, 256u32, 0);
    let user = if unsafe { LookupAccountSidW(std::ptr::null(), sid, name.as_mut_ptr(), &mut nl, domain.as_mut_ptr(), &mut dl, &mut use_) } != 0 {
        format!("{}\\{}", from_wide(&domain), from_wide(&name))
    } else {
        String::new()
    };
    cache.insert(key, user.clone());
    user
}

pub fn processes() -> Vec<Proc> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::{GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cache = HashMap::new();
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &mut e) };
    while ok != 0 {
        let pid = e.th32ProcessID;
        let name = if pid == 0 { "System Idle Process".to_string() } else { from_wide(&e.szExeFile) };
        let mut p = Proc { pid, name, user: String::new(), mem: 0, threads: e.cntThreads, exe: String::new(), started: 0.0 };
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if !h.is_null() {
            let mut pmc: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
            pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            if unsafe { GetProcessMemoryInfo(h, &mut pmc, pmc.cb) } != 0 {
                p.mem = pmc.WorkingSetSize as u64;
            }
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            if unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) } != 0 {
                p.exe = from_wide(&buf[..len as usize]);
            }
            let (mut c, mut x, mut k, mut u): (FILETIME, FILETIME, FILETIME, FILETIME) = unsafe { std::mem::zeroed() };
            if unsafe { GetProcessTimes(h, &mut c, &mut x, &mut k, &mut u) } != 0 {
                p.started = filetime_to_unix(c);
            }
            p.user = token_user(h, &mut cache);
            unsafe { CloseHandle(h) };
        }
        out.push(p);
        ok = unsafe { Process32NextW(snap, &mut e) };
    }
    unsafe { CloseHandle(snap) };
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// Number of processes (the Sensor page, every second).
pub fn process_count() -> usize {
    use windows_sys::Win32::System::ProcessStatus::EnumProcesses;
    let mut pids = vec![0u32; 4096];
    let mut needed = 0u32;
    if unsafe { EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed) } == 0 {
        return 0;
    }
    needed as usize / 4
}

/// One network connection.
#[derive(Clone, Debug)]
pub struct Conn {
    pub proto: String,
    pub local: String,
    pub remote: String,
    pub state: String,
    pub pid: u32,
    pub process: String,
}

fn tcp_state(s: u32) -> &'static str {
    match s {
        1 => "CLOSE",
        2 => "LISTEN",
        3 => "SYN_SENT",
        4 => "SYN_RECV",
        5 => "ESTABLISHED",
        6 => "FIN_WAIT1",
        7 => "FIN_WAIT2",
        8 => "CLOSE_WAIT",
        9 => "CLOSING",
        10 => "LAST_ACK",
        11 => "TIME_WAIT",
        12 => "DELETE_TCB",
        _ => "",
    }
}

fn port(p: u32) -> u16 {
    u16::from_be(p as u16)
}

fn table(f: impl Fn(*mut core::ffi::c_void, &mut u32) -> u32) -> Option<Vec<u64>> {
    let mut size = 0u32;
    f(null_mut(), &mut size);
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u64; (size as usize).div_ceil(8) + 1];
    if f(buf.as_mut_ptr() as _, &mut size) != 0 {
        return None;
    }
    Some(buf)
}

pub fn connections() -> Vec<Conn> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use windows_sys::Win32::NetworkManagement::IpHelper::*;
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    let mut names: HashMap<u32, String> = HashMap::new();
    for p in process_names() {
        names.insert(p.0, p.1);
    }
    let mut out = Vec::new();
    let mut push = |proto: &str, local: String, remote: String, state: &str, pid: u32| {
        out.push(Conn {
            proto: proto.into(),
            local,
            remote,
            state: if state == "NONE" { String::new() } else { state.into() },
            pid,
            process: names.get(&pid).cloned().unwrap_or_default(),
        });
    };
    if let Some(buf) = table(|p, s| unsafe { GetExtendedTcpTable(p, s, 0, AF_INET as u32, TCP_TABLE_OWNER_PID_ALL, 0) }) {
        let t = unsafe { &*(buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID) };
        let rows = unsafe { std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) };
        for r in rows {
            let local = format!("{}:{}", Ipv4Addr::from(u32::from_be(r.dwLocalAddr)), port(r.dwLocalPort));
            let remote = if r.dwRemoteAddr == 0 && port(r.dwRemotePort) == 0 {
                String::new()
            } else {
                format!("{}:{}", Ipv4Addr::from(u32::from_be(r.dwRemoteAddr)), port(r.dwRemotePort))
            };
            push("TCP", local, remote, tcp_state(r.dwState), r.dwOwningPid);
        }
    }
    if let Some(buf) = table(|p, s| unsafe { GetExtendedTcpTable(p, s, 0, AF_INET6 as u32, TCP_TABLE_OWNER_PID_ALL, 0) }) {
        let t = unsafe { &*(buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID) };
        let rows = unsafe { std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) };
        for r in rows {
            let la = Ipv6Addr::from(r.ucLocalAddr);
            let ra = Ipv6Addr::from(r.ucRemoteAddr);
            let local = format!("{}:{}", la, port(r.dwLocalPort));
            let remote = if ra.is_unspecified() && port(r.dwRemotePort) == 0 { String::new() } else { format!("{}:{}", ra, port(r.dwRemotePort)) };
            push("TCP6", local, remote, tcp_state(r.dwState), r.dwOwningPid);
        }
    }
    if let Some(buf) = table(|p, s| unsafe { GetExtendedUdpTable(p, s, 0, AF_INET as u32, UDP_TABLE_OWNER_PID, 0) }) {
        let t = unsafe { &*(buf.as_ptr() as *const MIB_UDPTABLE_OWNER_PID) };
        let rows = unsafe { std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) };
        for r in rows {
            let local = format!("{}:{}", Ipv4Addr::from(u32::from_be(r.dwLocalAddr)), port(r.dwLocalPort));
            push("UDP", local, String::new(), "NONE", r.dwOwningPid);
        }
    }
    if let Some(buf) = table(|p, s| unsafe { GetExtendedUdpTable(p, s, 0, AF_INET6 as u32, UDP_TABLE_OWNER_PID, 0) }) {
        let t = unsafe { &*(buf.as_ptr() as *const MIB_UDP6TABLE_OWNER_PID) };
        let rows = unsafe { std::slice::from_raw_parts(t.table.as_ptr(), t.dwNumEntries as usize) };
        for r in rows {
            let local = format!("{}:{}", Ipv6Addr::from(r.ucLocalAddr), port(r.dwLocalPort));
            push("UDP6", local, String::new(), "NONE", r.dwOwningPid);
        }
    }
    out.sort_by(|a, b| (&a.proto, &a.state, &a.local).cmp(&(&b.proto, &b.state, &b.local)));
    out
}

/// (pid, exe name) of every process.
pub fn process_names() -> Vec<(u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut e: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut ok = unsafe { Process32FirstW(snap, &mut e) };
    while ok != 0 {
        let name = if e.th32ProcessID == 0 { "System Idle Process".into() } else { from_wide(&e.szExeFile) };
        out.push((e.th32ProcessID, name));
        ok = unsafe { Process32NextW(snap, &mut e) };
    }
    unsafe { CloseHandle(snap) };
    out
}

// ---------------------------------------------------------------------------
//  Reports without personal data
// ---------------------------------------------------------------------------
pub const PRIVATE_PAGES: &[&str] = &["environment", "users", "groups", "connections"];
const PRIVATE_KEYS: &[&str] = &[
    "SerialNumber", "SerialNumberID", "IdentifyingNumber", "UUID", "VolumeSerialNumber", "ProcessorId",
    "UserName", "Domain", "RegisteredUser", "CSName", "DNSHostName",
];
pub const HIDDEN: &str = "[hidden]";
const MAC_ADDRESS: &str = r"(?<![0-9A-Fa-f])(?:[0-9A-Fa-f]{2}[:-]){5}[0-9A-Fa-f]{2}(?![0-9A-Fa-f])";
const IP_V4: &str = r"(?<![\d.])(?:(?:25[0-5]|2[0-4]\d|1?\d?\d)\.){3}(?:25[0-5]|2[0-4]\d|1?\d?\d)(?![\d.])";
const IP_V6: &str = r"(?<![\w:])(?:(?:[0-9A-Fa-f]{1,4}:){7}[0-9A-Fa-f]{1,4}|(?:[0-9A-Fa-f]{1,4}:){1,6}:(?:[0-9A-Fa-f]{1,4}:){0,5}[0-9A-Fa-f]{1,4})(?![\w:])";

/// Names and serial numbers of this PC, found in the collected data.
pub fn private_values(data: &Map<String, Value>) -> HashSet<String> {
    let mut found: HashSet<String> = ["COMPUTERNAME", "USERNAME", "USERDOMAIN", "USERDNSDOMAIN"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .filter(|v| !v.is_empty())
        .collect();
    if let Ok(host) = std::env::var("COMPUTERNAME") {
        found.insert(host);
    }

    fn walk(node: &Value, key: Option<&str>, found: &mut HashSet<String>) {
        match node {
            Value::Object(o) => {
                for (k, v) in o {
                    walk(v, Some(k), found);
                }
            }
            Value::Array(a) => {
                if key == Some("SerialNumberID") && a.iter().all(|c| c.is_i64() || c.is_u64()) {
                    found.insert(wmi_chars(node).chars().collect()); // EDID: character codes
                } else {
                    for v in a {
                        walk(v, key, found);
                    }
                }
            }
            Value::String(s) if key.is_some_and(|k| PRIVATE_KEYS.contains(&k)) => {
                found.insert(s.trim().to_string());
            }
            _ => {}
        }
    }
    for (k, v) in data {
        if k != "bench" {
            walk(v, Some(k), &mut found);
        }
    }
    if let Some(Value::Object(names)) = data.get("names") {
        for v in names.values() {
            if let Some(s) = v.as_str() {
                found.insert(s.trim().to_string());
            }
        }
    }
    found.into_iter().filter(|v| v.chars().count() >= 3).collect()
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;")
}

/// Replace known values, MAC and IP addresses. Whole words only, so a user called
/// "user" doesn't eat "username"; longest first, as one value may contain another.
pub fn hide_private(text: &str, values: &HashSet<String>) -> String {
    let mut text = text.to_string();
    let mut sorted: Vec<&String> = values.iter().collect();
    sorted.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then(a.cmp(b)));
    for v in sorted {
        let mut forms = vec![v.clone()];
        let esc = html_escape(v);
        if esc != *v {
            forms.push(esc);
        }
        for form in forms {
            let pattern = format!("(?i)(?<![0-9A-Za-z]){}(?![0-9A-Za-z])", fancy_regex::escape(&form));
            if let Ok(re) = fancy_regex::Regex::new(&pattern) {
                text = re.replace_all(&text, HIDDEN).into_owned();
            }
        }
    }
    for pattern in [MAC_ADDRESS, IP_V6, IP_V4] {
        let re = fancy_regex::Regex::new(pattern).unwrap();
        text = re.replace_all(&text, HIDDEN).into_owned();
    }
    text
}

/// Minutes east of UTC right now.
pub fn utc_offset_minutes() -> i64 {
    let now: DateTime<Local> = Local::now();
    (now.offset().local_minus_utc() / 60) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_ip_and_serial_go_but_versions_and_times_stay() {
        let text = "MAC 00-1A-2B-3C-4D-5E ip 192.168.1.20 v6 fe80::1c2d:3e4f:5a6b:7c8d serial WD-ABC123 driver 31.0.15.3699 at 12:34:56";
        let out = hide_private(text, &["WD-ABC123".to_string()].into());
        for gone in ["00-1A", "192.168", "fe80", "WD-ABC123"] {
            assert!(!out.contains(gone), "{gone} in {out}");
        }
        assert!(out.contains("31.0.15.3699"));
        assert!(out.contains("12:34:56"));
    }

    #[test]
    fn whole_words_only() {
        assert_eq!(hide_private("usernames user", &["user".to_string()].into()), format!("usernames {HIDDEN}"));
    }

    #[test]
    fn a_name_inside_a_path_and_a_device_id_goes() {
        let out = hide_private(r"C:\Users\Ann\x Samsung_SSD_ABC123", &["Ann".to_string(), "ABC123".to_string()].into());
        assert!(!out.contains("Ann"));
        assert!(!out.contains("ABC123"));
    }

    #[test]
    fn html_escaped_form_goes() {
        assert_eq!(hide_private("A&amp;B", &["A&B".to_string()].into()), HIDDEN);
    }

    #[test]
    fn values_come_from_the_collected_data() {
        let data: Map<String, Value> = serde_json::from_value(json!({
            "disk": [{"SerialNumber": " S123 ", "Model": "Samsung"}],
            "monitor": [{"SerialNumberID": [65, 66, 67, 0]}],
            "names": {"netbios": "DESK-1"},
            "bench": {"SerialNumber": "benchmark"}
        }))
        .unwrap();
        let found = private_values(&data);
        for v in ["S123", "ABC", "DESK-1"] {
            assert!(found.contains(v), "{v}");
        }
        assert!(!found.contains("Samsung"));
        assert!(!found.contains("benchmark"));
    }

    #[test]
    fn dates() {
        assert_eq!(cim_date(&json!("20240115123000.000000+180")).unwrap().to_string(), "2024-01-15 12:30:00");
        assert_eq!(cim_date(&json!("1/15/2024")).unwrap().to_string(), "2024-01-15 00:00:00");
        assert!(cim_date(&json!("/Date(1705312200000)/")).is_some());
        assert!(cim_date(&Value::Null).is_none());
    }
}
