//! Resumable chunked upload of frame files (`PUT …/frames/<name>?offset=N&complete=true`).

use crate::api::{self, Res};

/// Upload chunk size.
pub const CHUNK: f64 = 16.0 * 1024.0 * 1024.0;

/// File extensions the server accepts as frames.
pub const FRAME_EXTS: &[&str] =
    &["arw", "cr2", "cr3", "nef", "raf", "orf", "rw2", "dng", "pef", "srw", "tif", "tiff"];

/// Whether a file name is one the server accepts (plain name, known extension).
pub fn is_frame(name: &str) -> bool {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    FRAME_EXTS.contains(&ext.as_str())
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Upload `file` from byte `from` (what the server already has), calling `sent` with the bytes
/// of each chunk as it completes.
pub async fn upload_file(pid: &str, file: &web_sys::File, from: f64, sent: impl Fn(f64)) -> Res<()> {
    let name = file.name();
    let size = file.size();
    let mut off = from.min(size);
    loop {
        let end = (off + CHUNK).min(size);
        let blob = file.slice_with_f64_and_f64(off, end).map_err(|e| format!("{e:?}"))?;
        let complete = end >= size;
        let url = format!("/api/projects/{pid}/frames/{name}?offset={off}&complete={complete}");
        api::put_blob(&url, blob).await?;
        sent(end - off);
        off = end;
        if complete {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_names() {
        assert!(is_frame("A7400472.ARW"));
        assert!(is_frame("A7400472_DxO.dng"));
        assert!(!is_frame("notes.txt"));
        assert!(!is_frame("my photo.dng"));
    }
}
