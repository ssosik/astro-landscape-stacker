//! The project store: one folder per project under `<data>/projects/<id>/`.
//!
//! ```text
//! project.json   name, stack settings, job state, raw retention
//! frames/        uploaded originals (partial uploads end in .part)
//! cache/         memory-mapped scratch files of the running job (frames, stacks)
//! stack/         the last stack: stack.tif, stack-preview.jpg, -sky.tif, -ground.tif,
//!                -mask.png, -skycount.png, log.jsonl
//! ```
//!
//! `project.json` is rewritten atomically (temp file + rename) under one lock.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// File extensions accepted as frames.
pub const FRAME_EXTS: &[&str] =
    &["arw", "cr2", "cr3", "nef", "raf", "orf", "rw2", "dng", "pef", "srw", "tif", "tiff"];

/// An uploaded frame (or a partial upload).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FrameFile {
    pub name: String,
    pub size: u64,
    pub complete: bool,
    /// Exposure, ISO, capture time, ... (read when the upload completed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<imageio::meta::FrameMeta>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Job {
    pub state: JobState,
    pub queued_at: f64,
    pub started_at: Option<f64>,
    pub finished_at: Option<f64>,
    /// 0..1, from the stage the pipeline is in.
    pub progress: f32,
    pub stage: String,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    /// The server stopped while the job was queued or running.
    Interrupted,
}

impl JobState {
    pub fn active(self) -> bool {
        matches!(self, JobState::Queued | JobState::Running)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created: f64,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub job: Option<Job>,
    /// When the uploaded raws will be deleted (2 hours after a stack finishes).
    #[serde(default)]
    pub raws_delete_after: Option<f64>,
    /// When they were deleted (a new stack then needs a new upload).
    #[serde(default)]
    pub raws_deleted_at: Option<f64>,
    /// Metadata of each uploaded frame, by file name.
    #[serde(default)]
    pub frame_meta: std::collections::BTreeMap<String, imageio::meta::FrameMeta>,
}

impl Project {
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.state.active())
    }
}

/// Stack settings: the options of `astro-stack stack`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub kappa: f32,
    pub ground_tol: f64,
    pub edge: usize,
    pub level_scale: f64,
    /// Restore trails at least this long (px); None removes them.
    pub keep_streaks: Option<f64>,
    /// Composite with the binary mask blurred by this many px instead of the soft matte.
    pub hard_mask: Option<f64>,
    /// Reference frame (file name or stem); default the middle frame.
    pub reference: Option<String>,
    /// File name of a single frame for the ground (an untracked exposure); left out of the stack.
    pub ground_frame: Option<String>,
    /// File names left out of the stack.
    pub excluded: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            kappa: 3.0,
            ground_tol: 0.20,
            edge: 6,
            level_scale: 32.0,
            keep_streaks: None,
            hard_mask: None,
            reference: None,
            ground_frame: None,
            excluded: Vec::new(),
        }
    }
}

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
            raws_delete_after: None,
            raws_deleted_at: None,
            frame_meta: Default::default(),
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

    /// Uploaded frames and partial uploads, by name.
    pub fn frames(&self, id: &str) -> Result<Vec<FrameFile>> {
        let meta = self.get(id).map(|p| p.frame_meta).unwrap_or_default();
        let mut v: Vec<FrameFile> = std::fs::read_dir(self.frames_dir(id)?)?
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

    pub fn frames_dir(&self, id: &str) -> Result<PathBuf> {
        Ok(self.dir(id)?.join("frames"))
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
