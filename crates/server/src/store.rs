//! The project store: one folder per project under `<data>/projects/<id>/`.
//!
//! ```text
//! project.json   name, stack settings, job state, raw retention
//! frames/        uploaded originals (partial uploads end in .part)
//! cache/         memory-mapped scratch files of the running job (frames, stacks)
//! stack/         the last stack: stack.tif, stack-preview.jpg, -sky.tif, -ground.tif,
//!                -mask.png, -skycount.png, log.jsonl
//! stack-new/     the stack being made; it replaces stack/ only when it succeeds
//! ```
//!
//! `project.json` is rewritten atomically (temp file + rename) under one lock.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
pub use api::{FrameFile, Job, JobState, Project, Settings};

/// File extensions accepted as frames.
pub const FRAME_EXTS: &[&str] =
    &["arw", "cr2", "cr3", "nef", "raf", "orf", "rw2", "dng", "pef", "srw", "tif", "tiff"];

pub struct Store {
    root: PathBuf,
    lock: Mutex<()>,
}

impl Store {
    pub fn cache_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("cache"))
    }

    pub fn create(&self, name: &str) -> Result<Project> {
        let _g = self.lock.lock().unwrap();
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = self.dir(&id)?;
        for sub in ["frames", "cache", "stack"] {
            std::fs::create_dir_all(dir.join(sub))?;
        }
        let p = Project {
            id,
            name: name.trim().chars().take(200).collect(),
            created: now(),
            settings: Settings::default(),
            job: None,
            previous: None,
            raws_delete_after: None,
            raws_deleted_at: None,
            frame_meta: Default::default(),
            regions: Vec::new(),
            adjust: Vec::new(),
            tone: Default::default(),
            stars: Default::default(),
            framing: Default::default(),
            source: None,
            rc_astro: Default::default(),
            checks: Default::default(),
        };
        self.write(&p)?;
        Ok(p)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let _g = self.lock.lock().unwrap();
        let dir = self.dir(id)?;
        if !dir.join("project.json").is_file() {
            bail!("no project {id}");
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    /// Delete every uploaded frame (and partial upload), and the scratch files.
    pub fn delete_raws(&self, id: &str) -> Result<()> {
        for dir in [self.frames_dir(id)?, self.cache_dir(id)?] {
            if dir.is_dir() {
                for e in std::fs::read_dir(&dir)?.filter_map(|e| e.ok()) {
                    let p = e.path();
                    if p.is_file() {
                        std::fs::remove_file(p)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub fn dir(&self, id: &str) -> Result<PathBuf> {
        if !valid_id(id) {
            bail!("no project {id}");
        }
        Ok(self.root.join(id))
    }

    /// The project's frames, by name: its uploads (and partial uploads), or the frames of its
    /// source folder.
    pub fn frames(&self, id: &str) -> Result<Vec<FrameFile>> {
        let meta = self.get(id).map(|p| p.frame_meta).unwrap_or_default();
        let mut v: Vec<FrameFile> = std::fs::read_dir(self.frames_src(id)?)?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let size = e.metadata().ok()?.len();
                match name.strip_suffix(".part") {
                    Some(n) if valid_frame_name(n) => {
                        Some(FrameFile { name: n.to_string(), size, complete: false, meta: None })
                    }
                    None if valid_frame_name(&name) => {
                        let meta = meta.get(&name).cloned();
                        Some(FrameFile { name, size, complete: true, meta })
                    }
                    _ => None,
                }
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(v)
    }

    /// Bytes held by a project's frames (complete and partial).
    pub fn frames_bytes(&self, id: &str) -> Result<u64> {
        Ok(self.frames(id)?.iter().map(|f| f.size).sum())
    }

    /// Where uploads go.
    pub fn frames_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("frames"))
    }

    /// Where the frames are read from: the project's source folder, or its uploads.
    pub fn frames_src(&self, id: &str) -> Result<PathBuf> {
        Ok(match self.get(id)?.source {
            Some(s) => PathBuf::from(s),
            None => self.frames_dir(id)?,
        })
    }

    pub fn get(&self, id: &str) -> Result<Project> {
        let path = self.dir(id)?.join("project.json");
        let bytes = std::fs::read(&path).with_context(|| format!("no project {id}"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// All projects, newest first.
    pub fn list(&self) -> Result<Vec<Project>> {
        let mut v: Vec<Project> = std::fs::read_dir(&self.root)?
            .filter_map(|e| e.ok())
            .filter_map(|e| self.get(&e.file_name().to_string_lossy()).ok())
            .collect();
        v.sort_by(|a, b| b.created.total_cmp(&a.created));
        Ok(v)
    }

    pub fn new(data_dir: &Path) -> Result<Self> {
        let root = data_dir.join("projects");
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        Ok(Self { root, lock: Mutex::new(()) })
    }

    /// Where a running stack writes; it replaces `stack_dir` once it succeeds.
    pub fn new_stack_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("stack-new"))
    }

    pub fn stack_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("stack"))
    }

    /// Read, modify and write a project atomically with respect to other updates.
    pub fn update<T>(&self, id: &str, f: impl FnOnce(&mut Project) -> Result<T>) -> Result<(Project, T)> {
        let _g = self.lock.lock().unwrap();
        let mut p = self.get(id)?;
        let r = f(&mut p)?;
        self.write(&p)?;
        Ok((p, r))
    }

    fn write(&self, p: &Project) -> Result<()> {
        let dir = self.dir(&p.id)?;
        let tmp = dir.join(".project.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(p)?)?;
        std::fs::rename(&tmp, dir.join("project.json"))?;
        Ok(())
    }
}

/// Seconds since the Unix epoch.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// A frame file name is a plain name: letters, digits, `._-`, a known extension, no path.
pub fn valid_frame_name(name: &str) -> bool {
    let ok_chars = name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    let ext = Path::new(name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    ok_chars && !name.starts_with('.') && name.len() <= 200 && FRAME_EXTS.contains(&ext.as_str())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_update_list_delete() {
        let t = tempfile::tempdir().unwrap();
        let s = Store::new(t.path()).unwrap();
        let p = s.create("  Lake  ").unwrap();
        assert_eq!(p.name, "Lake");
        let (q, ()) = s
            .update(&p.id, |p| {
                p.settings.kappa = 2.5;
                Ok(())
            })
            .unwrap();
        assert_eq!(q.settings.kappa, 2.5);
        assert_eq!(s.get(&p.id).unwrap().settings.kappa, 2.5);
        assert_eq!(s.list().unwrap().len(), 1);
        std::fs::write(s.frames_dir(&p.id).unwrap().join("A1.dng"), b"x").unwrap();
        std::fs::write(s.frames_dir(&p.id).unwrap().join("A2.dng.part"), b"xy").unwrap();
        let f = s.frames(&p.id).unwrap();
        assert_eq!(f.len(), 2);
        assert!(f[0].complete && !f[1].complete);
        assert_eq!(s.frames_bytes(&p.id).unwrap(), 3);
        assert!(s.get("../x").is_err());
        s.delete(&p.id).unwrap();
        assert!(s.list().unwrap().is_empty());
    }

    #[test]
    fn frame_names() {
        assert!(valid_frame_name("A7400472_corrected.dng"));
        assert!(valid_frame_name("IMG-001.CR3"));
        assert!(!valid_frame_name("../etc/passwd.dng"));
        assert!(!valid_frame_name("a/b.dng"));
        assert!(!valid_frame_name(".hidden.dng"));
        assert!(!valid_frame_name("notes.txt"));
    }
}
