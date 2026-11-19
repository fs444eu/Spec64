//! Reading the collected data (serde_json values) the way the Python pages read dicts:
//! `d.get(key)`, `str(value)`, truthiness.

use serde_json::{Map, Value};

pub static NULL: Value = Value::Null;

/// `str(v)` for a JSON value: None for null.
pub fn py_str(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.into()),
        Value::Number(n) => Some(num_str(n)),
        Value::Array(a) => Some(format!("[{}]", a.iter().map(|x| py_repr(x)).collect::<Vec<_>>().join(", "))),
        Value::Object(_) => Some(v.to_string()),
    }
}

fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{s}'"),
        Value::Null => "None".into(),
        _ => py_str(v).unwrap_or_default(),
    }
}

/// Python's str() of an int / float.
pub fn num_str(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        return i.to_string();
    }
    if let Some(u) = n.as_u64() {
        return u.to_string();
    }
    let f = n.as_f64().unwrap_or(0.0);
    float_str(f)
}

/// Python's repr of a float: "1.5", "2.0".
pub fn float_str(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e16 {
        format!("{f:.1}")
    } else {
        let s = format!("{f}");
        s
    }
}

/// Python truthiness.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

pub trait Get {
    /// `d.get(key)` (Null when missing).
    fn g(&self, key: &str) -> &Value;
    /// `d.get(key)` as text (None for null / missing).
    fn s(&self, key: &str) -> Option<String> {
        py_str(self.g(key))
    }
    /// `d.get(key)` as an integer (ints, integral floats, digit strings).
    fn i(&self, key: &str) -> Option<i64> {
        as_i64(self.g(key))
    }
    fn f(&self, key: &str) -> Option<f64> {
        as_f64(self.g(key))
    }
    /// `d.get(key)` as a bool when it is one (or an int 0/1 like WMI sometimes sends).
    fn b(&self, key: &str) -> Option<bool> {
        match self.g(key) {
            Value::Bool(b) => Some(*b),
            Value::Number(n) => n.as_i64().map(|i| i != 0),
            _ => None,
        }
    }
    /// The value is truthy.
    fn t(&self, key: &str) -> bool {
        truthy(self.g(key))
    }
    /// A list value (empty when missing or not a list).
    fn list(&self, key: &str) -> &[Value] {
        match self.g(key) {
            Value::Array(a) => a,
            _ => &[],
        }
    }
}

impl Get for Value {
    fn g(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

impl Get for Map<String, Value> {
    fn g(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

pub fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_u64().map(|u| u as i64)).or_else(|| {
            let f = n.as_f64()?;
            if f.fract() == 0.0 { Some(f as i64) } else { None }
        }),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

pub fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(*b as i64 as f64),
        _ => None,
    }
}

/// The first row of a CIM class (an empty object when there is none).
pub fn first<'a>(d: &'a Map<String, Value>, key: &str) -> &'a Value {
    static EMPTY: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    match d.get(key) {
        Some(Value::Array(a)) if !a.is_empty() => &a[0],
        _ => EMPTY.get_or_init(|| Value::Object(Map::new())),
    }
}

/// Every row of a CIM class.
pub fn rows<'a>(d: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    d.list(key)
}
