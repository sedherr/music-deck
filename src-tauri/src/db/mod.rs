pub mod catalog;
pub mod indexer;
pub mod playlists;
pub mod projection;
pub mod sidecar_builder;
pub mod smart_crate;
pub mod taste;
pub mod taste_head;
pub mod telemetry;
pub mod vector_sidecar;

use rusqlite::types::ValueRef;
use serde_json::{json, Value};

pub(crate) fn v_str(v: ValueRef<'_>) -> Option<String> {
    match v {
        ValueRef::Null | ValueRef::Blob(_) => None,
        ValueRef::Integer(i) => Some(i.to_string()),
        ValueRef::Real(f) => Some(f.to_string()),
        ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
    }
}

/// A stored number, or `None` when absent, unparseable or non-finite (a corrupt `inf`/`NaN`
/// would otherwise go out as `null` inside a non-null field; ipc-types-plan W4).
pub(crate) fn v_f64(v: ValueRef<'_>) -> Option<f64> {
    v_f64_raw(v).filter(|f| f.is_finite())
}

fn v_f64_raw(v: ValueRef<'_>) -> Option<f64> {
    match v {
        ValueRef::Integer(i) => Some(i as f64),
        ValueRef::Real(f) => Some(f),
        ValueRef::Text(t) => {
            let s = String::from_utf8_lossy(t);
            let s = s.trim();
            let end = s
                .char_indices()
                .find(|(i, c)| !(c.is_ascii_digit() || *c == '.' || (*i == 0 && (*c == '-' || *c == '+'))))
                .map(|(i, _)| i)
                .unwrap_or(s.len());
            s[..end].parse().ok()
        }
        _ => None,
    }
}

pub(crate) fn v_i64(v: ValueRef<'_>) -> Option<i64> {
    match v {
        // exact: going through f64 would round integers past 2^53
        ValueRef::Integer(i) => Some(i),
        _ => v_f64(v).map(|f| f as i64),
    }
}

pub(crate) fn v_json(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => Value::String(format!("<blob {} bytes>", b.len())),
    }
}

pub(crate) fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}
