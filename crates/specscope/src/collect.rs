//! System information for SpecScope — everything the pages show comes from here.
//!
//! The data is a map of WMI / CIM-shaped tables ("cpu" -> [Win32_Processor rows], ...)
//! so the pages read the same keys on every OS:
//! * Windows (collect_win.rs): PowerShell runs that read all WMI / CIM classes at once,
//!   plus the registry and Win32 APIs.
//! * Linux (collect_linux.rs): /proc, /sys, udev, lsblk, ip, pacman and friends, mapped
//!   onto the same classes and property names.
//!
//! Both provide [`collect`], [`thermal`], [`disk_health`], [`processes`],
//! [`connections`] and [`process_count`]; [`private_values`] / [`hide_private`] (reports
//! without personal data) are shared. No UI code here; values are raw (bytes, MHz, ...).

use std::collections::HashSet;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde_json::{Map, Value};

#[cfg(windows)]
#[path = "collect_win.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "collect_linux.rs"]
mod imp;

pub use imp::*;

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

#[derive(Clone, Debug)]
pub struct Proc {
    pub pid: u32,
    pub name: String,
    pub user: String,
    /// Working set, bytes; 0 when unknown (no access without administrator).
    pub mem: u64,
    pub threads: u32,
    pub exe: String,
    /// Unix time it started, 0 when unknown.
    pub started: f64,
}

#[derive(Clone, Debug)]
pub struct Conn {
    pub proto: String,
    pub local: String,
    pub remote: String,
    pub state: String,
    pub pid: u32,
    pub process: String,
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
/// Look-arounds on a long report can exceed fancy-regex's default backtrack limit.
fn regex(pattern: &str) -> Option<fancy_regex::Regex> {
    fancy_regex::RegexBuilder::new(pattern).backtrack_limit(100_000_000).build().ok()
}

/// Replace every match with [`HIDDEN`], line by line (short haystacks keep the
/// backtracking small); a line the regex gives up on is hidden whole rather than
/// left as it is.
fn replace_all(re: &fancy_regex::Regex, text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| match re.try_replacen(line, 0, HIDDEN) {
            Ok(out) => out.into_owned(),
            Err(_) => if line.ends_with('\n') { format!("{HIDDEN}\n") } else { HIDDEN.to_string() },
        })
        .collect()
}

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
            if let Some(re) = regex(&pattern) {
                text = replace_all(&re, &text);
            }
        }
    }
    for pattern in [MAC_ADDRESS, IP_V6, IP_V4] {
        if let Some(re) = regex(pattern) {
            text = replace_all(&re, &text);
        }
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
    use serde_json::json;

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

