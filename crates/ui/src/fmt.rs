//! Display formatting.

use api::FrameMeta;

pub fn aperture(m: &FrameMeta) -> String {
    m.aperture.map_or("–".into(), |a| format!("f/{a:.1}").replace(".0", ""))
}

pub fn bytes(n: u64) -> String {
    let n = n as f64;
    if n >= 1e9 {
        format!("{:.2} GB", n / 1e9)
    } else if n >= 1e6 {
        format!("{:.1} MB", n / 1e6)
    } else if n >= 1e3 {
        format!("{:.0} kB", n / 1e3)
    } else {
        format!("{n} B")
    }
}

pub fn exposure(m: &FrameMeta) -> String {
    match m.exposure_s {
        Some(s) if s >= 1.0 => format!("{s:.0} s"),
        Some(s) if s > 0.0 => format!("1/{:.0} s", 1.0 / s),
        _ => "–".into(),
    }
}

pub fn focal(m: &FrameMeta) -> String {
    m.focal_mm.map_or("–".into(), |f| format!("{f:.0} mm"))
}

pub fn iso(m: &FrameMeta) -> String {
    m.iso.map_or("–".into(), |i| format!("ISO {i}"))
}

/// The time of day of the capture (HH:MM:SS), as the camera recorded it.
pub fn taken(m: &FrameMeta) -> String {
    m.taken.as_deref().and_then(|t| t.get(11..19)).map_or("–".into(), String::from)
}

/// A Unix time in seconds as a local time of day.
pub fn time_of_day(secs: f64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs * 1000.0));
    String::from(d.to_locale_time_string("default"))
}

/// A Unix time in seconds as a local date and time.
pub fn when(secs: f64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(secs * 1000.0));
    String::from(d.to_locale_string("default", &wasm_bindgen::JsValue::UNDEFINED))
}
