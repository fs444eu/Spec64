//! Value formatting for the pages (pages.py helpers).

use chrono::NaiveDateTime;
use scope_common::palette::py_round;
use scope_common::tr;
use serde_json::Value;

use crate::val::{as_f64, py_str, truthy};

const JUNK: &[&str] = &[
    "", "to be filled by o.e.m.", "default string", "none", "not applicable", "system serial number", "o.e.m.",
    "not specified", "system product name", "system manufacturer", "system version", "base board serial number", "n/a",
];

/// Whitespace collapsed; placeholder strings from firmware ("To be filled by O.E.M.") dropped.
pub fn clean(v: &Value) -> Option<String> {
    let s = match v {
        Value::Null => return None,
        Value::Array(a) => a.iter().filter(|x| !matches!(x, Value::Null) && x.as_str() != Some("")).filter_map(py_str).collect::<Vec<_>>().join(", "),
        other => py_str(other)?,
    };
    clean_str(&s)
}

pub fn clean_str(s: &str) -> Option<String> {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if JUNK.contains(&s.to_lowercase().as_str()) { None } else { Some(s) }
}

/// "1.5 GB" (bytes; `digits` after the point above bytes).
pub fn fsize(n: f64, digits: usize) -> String {
    let mut n = n;
    for unit in ["B", "KB", "MB", "GB", "TB", "PB"] {
        if n.abs() < 1024.0 || unit == "PB" {
            return if unit == "B" { format!("{:.0} {}", n, tr!(unit)) } else { format!("{:.*} {}", digits, n, tr!(unit)) };
        }
        n /= 1024.0;
    }
    unreachable!()
}

/// fsize of a JSON value: None for null / "".
pub fn fsize_v(v: &Value, digits: usize) -> Option<String> {
    if matches!(v, Value::Null) || v.as_str() == Some("") {
        return None;
    }
    as_f64(v).or_else(|| v.as_str().and_then(|s| s.parse().ok())).map(|n| fsize(n, digits))
}

/// AIDA-style whole megabytes: "16384 MB".
pub fn fmb(n: Option<f64>) -> Option<String> {
    match n {
        Some(n) if n != 0.0 => Some(format!("{} {}", py_round(n / 1048576.0) as i64, tr!("MB"))),
        _ => None,
    }
}

pub fn fmb_v(v: &Value) -> Option<String> {
    if !truthy(v) {
        return None;
    }
    fmb(as_f64(v).or_else(|| v.as_str().and_then(|s| s.parse().ok())))
}

pub fn frate(bps: Option<f64>) -> Option<String> {
    bps.map(|b| format!("{}/{}", fsize(b, 1), tr!("s")))
}

pub fn fmhz(v: Option<f64>) -> Option<String> {
    match v {
        Some(v) if v != 0.0 => Some(format!("{:.0} {}", v, tr!("MHz"))),
        _ => None,
    }
}

pub fn fmhz_v(v: &Value) -> Option<String> {
    if !truthy(v) {
        return None;
    }
    fmhz(as_f64(v).or_else(|| v.as_str().and_then(|s| s.parse().ok())))
}

pub fn fdate(dt: Option<NaiveDateTime>) -> Option<String> {
    dt.map(|d| d.format("%d.%m.%Y").to_string())
}

pub fn fdatetime(dt: Option<NaiveDateTime>) -> Option<String> {
    dt.map(|d| d.format("%d.%m.%Y %H:%M:%S").to_string())
}

/// "2 d 03:04:05" / "03:04:05"
pub fn fdur(sec: Option<f64>) -> Option<String> {
    let sec = sec?;
    let total = sec as i64;
    let (d, r) = (total.div_euclid(86400), total.rem_euclid(86400));
    let (h, r) = (r / 3600, r % 3600);
    let (m, s) = (r / 60, r % 60);
    let clock = format!("{h:02}:{m:02}:{s:02}");
    Some(if d != 0 { format!("{} {} {}", d, tr!("d"), clock) } else { clock })
}

pub fn yesno(b: Option<bool>) -> Option<String> {
    b.map(|b| if b { tr!("Yes") } else { tr!("No") })
}

pub fn onoff(b: Option<bool>) -> Option<String> {
    b.map(|b| if b { tr!("Enabled") } else { tr!("Disabled") })
}

pub fn supported(b: Option<bool>) -> Option<String> {
    b.map(|b| if b { tr!("Supported") } else { tr!("Not supported") })
}

/// Python bool() of a value when it isn't None.
pub fn opt_bool(v: &Value) -> Option<bool> {
    if matches!(v, Value::Null) { None } else { Some(truthy(v)) }
}

/// A number table lookup: the translated name, or the raw value.
pub fn lookup(table: &[(i64, &str)], key: &Value) -> Option<String> {
    if let Some(i) = crate::val::as_i64(key) {
        if let Some((_, name)) = table.iter().find(|(k, _)| *k == i) {
            return Some(tr!(name));
        }
    }
    match key {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        other => py_str(other),
    }
}

/// The untranslated name of a table entry.
pub fn name_of(table: &[(i64, &'static str)], key: &Value) -> Option<&'static str> {
    let i = crate::val::as_i64(key)?;
    table.iter().find(|(k, _)| *k == i).map(|(_, n)| *n)
}

/// `str(x)` of an optional value, "None" when missing (f-strings in the Python pages).
pub fn or_none(v: Option<String>) -> String {
    v.unwrap_or_else(|| "None".into())
}
