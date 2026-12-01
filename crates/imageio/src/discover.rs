//! Stage 1: find the frames to stack and pair each camera raw with its export. A port of
//! `discover` in `reference/python/milky_way_stack.py`.
//!
//! A frame is a camera raw; its export is a TIFF or DNG named `<raw stem><suffix>` in the raw's
//! folder, an `exports/` (or `export`, `dxo`, `DxO`) subfolder, or an extra folder. With
//! [`Source::Auto`], exports are used when every frame has one and raws when none do; a partial
//! set is an error, because mixing rendered and raw frames would mismatch tone and geometry.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use regex::RegexBuilder;

/// Regex after the raw stem that marks an export: DxO names exports `<stem>_DxO.dng` or
/// `<stem>_DxO-2.dng`; a bare `<stem>.tif` also counts.
pub const DEFAULT_EXPORT_SUFFIX: &str = r"(_DxO(-\d+)?)?";
pub const EXPORT_DIRS: &[&str] = &["exports", "export", "dxo", "DxO"];
pub const EXPORT_EXTS: &[&str] = &["tif", "tiff", "dng"];

pub const RAW_EXTS: &[&str] = &["arw", "cr2", "cr3", "nef", "raf", "orf", "rw2", "dng", "pef", "srw"];
pub const TIFF_EXTS: &[&str] = &["tif", "tiff"];

#[derive(Clone, Debug)]
pub struct DiscoverOptions {
    pub export_dirs: Vec<PathBuf>,
    pub suffix_re: String,
    pub source: Source,
}

impl Default for DiscoverOptions {
    fn default() -> Self {
        Self { export_dirs: Vec::new(), suffix_re: DEFAULT_EXPORT_SUFFIX.into(), source: Source::Auto }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Discovery {
    /// Sorted by id.
    pub frames: Vec<Frame>,
    pub kind: Kind,
    /// Things worth logging (frames left out, several exports for one frame).
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// The raw's file stem (or the TIFF's, when TIFFs are named directly).
    pub id: String,
    pub path: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Raw,
    Export,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// Exports when every frame has one, raws when none do.
    #[default]
    Auto,
    /// Ignore exports.
    Raw,
    /// Only frames that have an export.
    Export,
}

pub fn discover(inputs: &[PathBuf], opts: &DiscoverOptions) -> Result<Discovery> {
    let mut raws: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut explicit_exports: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut folders: Vec<PathBuf> = Vec::new();
    for p in inputs {
        if p.is_dir() {
            folders.push(p.clone());
            for q in sorted_files(p)? {
                if ext_in(&q, RAW_EXTS) {
                    raws.entry(stem(&q)).or_insert(q);
                }
            }
        } else if ext_in(p, TIFF_EXTS) {
            explicit_exports.insert(stem(p), p.clone());
        } else if p.is_file() {
            raws.insert(stem(p), p.clone());
            folders.push(p.parent().map(Path::to_path_buf).unwrap_or_else(|| ".".into()));
        } else {
            bail!("{} not found", p.display());
        }
    }
    if !explicit_exports.is_empty() {
        if raws.is_empty() {
            // TIFFs named directly: stack exactly those
            let frames = explicit_exports.into_iter().map(|(id, path)| Frame { id, path }).collect();
            return Ok(Discovery { frames, kind: Kind::Export, notes: vec![] });
        }
        // The Python version silently ignored the TIFFs here; say so instead.
        bail!("TIFF files and raws/folders were given together; stack one kind or the other");
    }

    let mut search: Vec<PathBuf> = Vec::new();
    for f in &folders {
        let mut add = |d: PathBuf| {
            if !search.contains(&d) {
                search.push(d);
            }
        };
        add(f.clone());
        for d in EXPORT_DIRS {
            let sub = f.join(d);
            if sub.is_dir() {
                add(sub);
            }
        }
    }
    for d in &opts.export_dirs {
        if !search.contains(d) {
            search.push(d.clone());
        }
    }
    let mut candidates = Vec::new();
    for d in &search {
        for q in sorted_files(d)? {
            let hidden = q.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
            if ext_in(&q, EXPORT_EXTS) && !hidden {
                candidates.push(q);
            }
        }
    }

    let mut exports: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for (s, raw) in &raws {
        let pat = RegexBuilder::new(&format!("^{}{}$", regex::escape(s), opts.suffix_re))
            .case_insensitive(true)
            .build()
            .with_context(|| format!("bad export suffix regex {:?}", opts.suffix_re))?;
        let raw_real = std::fs::canonicalize(raw).unwrap_or_else(|_| raw.clone());
        let mut found: Vec<PathBuf> = candidates
            .iter()
            .filter(|q| {
                let qs = stem(q);
                // a .dng that is itself the frame's raw (camera DNG) is not an export of it
                *q != raw
                    && !qs.to_lowercase().contains("mwstack")
                    && pat.is_match(&qs)
                    && std::fs::canonicalize(q).unwrap_or_else(|_| (*q).clone()) != raw_real
            })
            .cloned()
            .collect();
        // newest first
        found.sort_by_key(|q| std::cmp::Reverse(mtime(q)));
        found.dedup();
        if !found.is_empty() {
            exports.insert(s.clone(), found);
        }
    }

    let have: Vec<&String> = raws.keys().filter(|s| exports.contains_key(*s)).collect();
    let missing: Vec<&String> = raws.keys().filter(|s| !exports.contains_key(*s)).collect();
    let source = match opts.source {
        Source::Auto => {
            if !have.is_empty() && !missing.is_empty() {
                bail!(
                    "exports found for {} of {} frames; missing: {}.\nExport the rest, or choose \
                     source 'raw' (ignore exports) or 'export' (stack only frames that have one).",
                    have.len(),
                    raws.len(),
                    join(&missing)
                );
            }
            if have.is_empty() { Source::Raw } else { Source::Export }
        }
        s => s,
    };

    let mut notes = Vec::new();
    if source == Source::Export {
        if !missing.is_empty() {
            notes.push(format!("No export for {}: left out", join(&missing)));
        }
        let mut frames = Vec::new();
        for s in have {
            let list = &exports[s];
            if list.len() > 1 {
                let name = list[0].file_name().unwrap_or_default().to_string_lossy();
                notes.push(format!("{s}: {} exports, using newest {name}", list.len()));
            }
            frames.push(Frame { id: s.clone(), path: list[0].clone() });
        }
        return Ok(Discovery { frames, kind: Kind::Export, notes });
    }
    let frames = raws.into_iter().map(|(id, path)| Frame { id, path }).collect();
    Ok(Discovery { frames, kind: Kind::Raw, notes })
}

fn ext_in(p: &Path, exts: &[&str]) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

fn join(v: &[&String]) -> String {
    v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
}

fn mtime(p: &Path) -> SystemTime {
    std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Short id for compact logs: the last 3 digits of the frame number (`A7400472_corrected` →
/// `472`). Port of `_short_id`.
pub fn short_id(id: &str) -> String {
    let last_digits = id.split(|c: char| !c.is_ascii_digit()).rfind(|s| !s.is_empty());
    let s = last_digits.unwrap_or(id);
    let n = s.chars().count();
    s.chars().skip(n.saturating_sub(3)).collect()
}

fn sorted_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("listing {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    v.sort();
    Ok(v)
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn dng_next_to_raws_is_a_frame_of_its_own() {
        // .dng is also a raw extension, so an export saved beside the raws is scanned as a raw
        // too (as in the Python version); exports belong in exports/
        let t = tempfile::tempdir().unwrap();
        for n in ["A1.ARW", "A2.ARW", "A1_DxO.dng"] {
            touch(&t.path().join(n));
        }
        let raw = DiscoverOptions { source: Source::Raw, ..Default::default() };
        assert_eq!(ids(&discover(&[t.path().into()], &raw).unwrap()), ["A1", "A1_DxO", "A2"]);
    }

    #[test]
    fn explicit_tiffs() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("b.tif"), t.path().join("a.tiff"));
        touch(&a);
        touch(&b);
        let d = discover(&[a, b], &DiscoverOptions::default()).unwrap();
        assert_eq!(d.kind, Kind::Export);
        assert_eq!(ids(&d), ["a", "b"]);
    }

    #[test]
    fn exports_in_subfolder_newest_wins() {
        let t = tempfile::tempdir().unwrap();
        for n in ["A1.ARW", "A2.ARW", "exports/A1_DxO.dng", "exports/A2.tif"] {
            touch(&t.path().join(n));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        touch(&t.path().join("exports/A1_DxO-2.dng"));
        // a stack output must never count as an export
        touch(&t.path().join("exports/A1-mwstack.tif"));
        let d = discover(&[t.path().into()], &DiscoverOptions::default()).unwrap();
        assert_eq!(d.kind, Kind::Export);
        assert_eq!(ids(&d), ["A1", "A2"]);
        assert!(d.frames[0].path.ends_with("exports/A1_DxO-2.dng"));
        assert!(d.notes.iter().any(|n| n.contains("2 exports")));
    }

    #[test]
    fn folder_of_dngs_is_raw_source() {
        // like testdata/*/dxo-dng: the DNGs are the frames; none is an export of another
        let t = tempfile::tempdir().unwrap();
        for n in ["A1_corrected.dng", "A2_corrected.dng"] {
            touch(&t.path().join(n));
        }
        let d = discover(&[t.path().into()], &DiscoverOptions::default()).unwrap();
        assert_eq!(d.kind, Kind::Raw);
        assert_eq!(ids(&d), ["A1_corrected", "A2_corrected"]);
    }

    fn ids(d: &Discovery) -> Vec<&str> {
        d.frames.iter().map(|f| f.id.as_str()).collect()
    }

    #[test]
    fn partial_exports_are_an_error_in_auto() {
        let t = tempfile::tempdir().unwrap();
        for n in ["A1.ARW", "A2.ARW", "exports/A1_DxO.dng"] {
            touch(&t.path().join(n));
        }
        let err = discover(&[t.path().into()], &DiscoverOptions::default()).unwrap_err();
        assert!(err.to_string().contains("missing: A2"), "{err}");

        let only = DiscoverOptions { source: Source::Export, ..Default::default() };
        let d = discover(&[t.path().into()], &only).unwrap();
        assert_eq!(ids(&d), ["A1"]);
        assert!(d.notes[0].contains("No export for A2"));

        let raw = DiscoverOptions { source: Source::Raw, ..Default::default() };
        assert_eq!(ids(&discover(&[t.path().into()], &raw).unwrap()), ["A1", "A2"]);
    }

    #[test]
    fn raws_only() {
        let t = tempfile::tempdir().unwrap();
        for n in ["A2.ARW", "A1.ARW", "notes.txt", "A1.ARW.dop"] {
            touch(&t.path().join(n));
        }
        let d = discover(&[t.path().into()], &DiscoverOptions::default()).unwrap();
        assert_eq!(d.kind, Kind::Raw);
        assert_eq!(ids(&d), ["A1", "A2"]);
    }

    #[test]
    fn short_ids() {
        assert_eq!(short_id("A7400472_corrected"), "472");
        assert_eq!(short_id("IMG_12"), "12");
        assert_eq!(short_id("abcdef"), "def");
    }

    fn touch(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }
}
