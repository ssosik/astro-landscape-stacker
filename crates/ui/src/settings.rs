//! Small per-browser settings (the Advanced switch, the guide's place), in localStorage under
//! the app's name. A value saved before the rename to astro-landscape-stacker is read under its
//! old key once and moved.

const OLD_PREFIX: &str = "astro-stacker.";

const PREFIX: &str = "astro-landscape-stacker.";

/// The value saved under `name`, if any (none without storage: a private window, say).
pub fn get(name: &str) -> Option<String> {
    let s = storage()?;
    if let Some(v) = s.get_item(&format!("{PREFIX}{name}")).ok().flatten() {
        return Some(v);
    }
    let old = format!("{OLD_PREFIX}{name}");
    let v = s.get_item(&old).ok().flatten()?;
    let _ = s.set_item(&format!("{PREFIX}{name}"), &v);
    let _ = s.remove_item(&old);
    Some(v)
}

/// Saves `value` under `name` (quietly does nothing without storage).
pub fn set(name: &str, value: &str) {
    if let Some(s) = storage() {
        let _ = s.set_item(&format!("{PREFIX}{name}"), value);
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}
