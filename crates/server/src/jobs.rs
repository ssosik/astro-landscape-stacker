//! Stacking jobs: one worker runs them in order (a stack uses every core and several GB, so two
//! at once would only compete). Each job's log lines and progress go to a per-project broadcast
//! channel (the WebSocket) and to `stack/log.jsonl` (history for clients that connect later).

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
pub use api::{Event, LAYERS};
use tokio::sync::{broadcast, mpsc};

use crate::store::{Job, JobState, Project, Store, now};

/// Stages by the log line that starts them, with the fraction of a run done when they start
/// (from batch03b timings in Docker: loading and masks ~5%, ground ~7%, stars ~6%, warping ~12%,
/// level matching ~15%, combining ~12%, matte and layers ~33%, saving ~10%).
const STAGES: &[(&str, &str, f32)] = &[
    ("Loading", "Loading frames", 0.0),
    ("Sky mask", "Sky mask", 0.04),
    ("Registering ground", "Aligning the ground", 0.05),
    ("Detecting stars", "Aligning the stars", 0.12),
    ("Warping", "Warping frames", 0.18),
    ("Matching sky", "Matching sky backgrounds", 0.30),
    ("Combining", "Combining frames", 0.45),
    ("Soft matte", "Soft matte", 0.56),
    ("Splitting", "Sky and ground layers", 0.57),
    ("Compositing", "Compositing", 0.89),
    ("Saving", "Saving", 0.90),
    ("Building the viewer tiles", "Building the viewer tiles", 0.95),
    ("Updating the regions", "Updating the regions", 0.98),
];

/// Writes events to the broadcast channel and to `log.jsonl`, and keeps the project's job
/// progress up to date.
struct Emitter<'a> {
    store: &'a Store,
    id: &'a str,
    events: &'a broadcast::Sender<Event>,
    log: std::fs::File,
    t0: f64,
}

impl Emitter<'_> {
    fn line(&mut self, message: String) {
        let stage = stage_of(&message);
        self.send(Event::Log { t: now() - self.t0, message });
        if let Some((stage, fraction)) = stage {
            let _ = self.store.update(self.id, |p| {
                if let Some(j) = &mut p.job {
                    j.stage = stage.into();
                    j.progress = fraction;
                }
                Ok(())
            });
            self.send(Event::Progress { stage: stage.into(), fraction });
        }
    }

    fn send(&mut self, e: Event) {
        if let Ok(line) = serde_json::to_string(&e) {
            let _ = writeln!(self.log, "{line}");
        }
        let _ = self.events.send(e);
    }
}

pub struct Jobs {
    tx: mpsc::UnboundedSender<String>,
    channels: Mutex<HashMap<String, broadcast::Sender<Event>>>,
}

impl Jobs {
    /// The project's event channel (created on first use).
    pub fn channel(&self, id: &str) -> broadcast::Sender<Event> {
        self.channels
            .lock()
            .unwrap()
            .entry(id.to_string())
            .or_insert_with(|| broadcast::channel(1024).0)
            .clone()
    }

    /// Queue a stack of project `id`. Fails if one is already queued or running.
    pub fn enqueue(&self, store: &Store, id: &str) -> Result<Project> {
        let (p, ()) = store.update(id, |p| {
            if p.busy() {
                bail!("a stack of this project is already queued or running");
            }
            if p.raws_deleted_at.is_some() {
                bail!("the raws were deleted after the last stack; upload them again");
            }
            // a new stack: RC Astro's tools (if any ran) start over on it
            p.rc_astro = Default::default();
            p.job = Some(Job {
                state: JobState::Queued,
                queued_at: now(),
                started_at: None,
                finished_at: None,
                progress: 0.0,
                stage: "Queued".into(),
                error: None,
            });
            Ok(())
        })?;
        let _ = self.channel(id).send(Event::Status { state: JobState::Queued, error: None });
        self.tx.send(id.to_string()).context("the job worker has stopped")?;
        Ok(p)
    }
}

/// Mark jobs left queued or running by a previous server run as interrupted.
pub fn mark_interrupted(store: &Store) -> Result<usize> {
    let mut n = 0;
    for p in store.list()? {
        if p.job.as_ref().is_some_and(|j| j.state.active()) {
            store.update(&p.id, |p| {
                if let Some(j) = &mut p.job {
                    j.state = JobState::Interrupted;
                    j.error = Some("the server stopped while this job was queued or running".into());
                    j.finished_at = Some(now());
                }
                Ok(())
            })?;
            n += 1;
        }
    }
    Ok(n)
}

/// Run one stack: the same steps as `astro-stack stack --parts`, writing into `stack/`.
fn run(store: &Store, id: &str, events: &broadcast::Sender<Event>) -> Result<()> {
    let (p, ()) = store.update(id, |p| {
        if let Some(j) = &mut p.job {
            j.state = JobState::Running;
            j.started_at = Some(now());
            j.stage = "Starting".into();
        }
        Ok(())
    })?;
    let _ = events.send(Event::Status { state: JobState::Running, error: None });
    // the uploads, or the source folder (read only)
    let (frames_dir, cache, stack) = (store.frames_src(id)?, store.cache_dir(id)?, store.stack_dir(id)?);
    // a fresh start: the last stack's outputs and any stale scratch files go
    for dir in [&cache, &stack] {
        if dir.exists() {
            std::fs::remove_dir_all(dir)?;
        }
        std::fs::create_dir_all(dir)?;
    }
    let mut em =
        Emitter { store, id, events, log: std::fs::File::create(stack.join("log.jsonl"))?, t0: now() };

    let inputs = stack_inputs(&frames_dir, &p)?;
    let d = imageio::discover::discover(&inputs, &imageio::discover::DiscoverOptions::default())?;
    if d.frames.len() < 2 {
        bail!("need at least 2 frames to stack, have {}", d.frames.len());
    }
    let ids: Vec<String> = d.frames.iter().map(|f| f.id.clone()).collect();
    em.line(format!("Loading {} frames", d.frames.len()));
    let frames = imageio::batch::load_frames(&d, Some(&cache))?;
    let space = imageio::batch::output_space(&d, false);
    let gf = match &p.settings.ground_frame {
        None => None,
        Some(name) => {
            let path = frames_dir.join(name);
            if !path.is_file() {
                bail!("the ground frame {name} has not been uploaded");
            }
            let img = imageio::load_image(&path, imageio::ReadAs::Profile)?.into_scratch(Some(&cache))?;
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            em.line(format!("  ground frame {name}"));
            Some((img, imageio::batch::shot_when(&stem, &ids)))
        }
    };
    let reference =
        p.settings.reference.as_deref().map(|r| imageio::batch::reference_index(&d, r)).transpose()?;
    let s = &p.settings;
    let opts = engine::pipeline::Options {
        reference,
        sky_mask: None,
        kappa: s.kappa,
        ground_tol: s.ground_tol,
        edge: s.edge,
        level_scale: s.level_scale,
        keep_streaks: s.keep_streaks,
        hard_mask: s.hard_mask,
        scratch: Some(cache.clone()),
        keep_stacked: false,
    };
    let o =
        engine::pipeline::run(frames, &ids, gf, &opts, &mut |m| em.line(m)).map_err(anyhow::Error::msg)?;
    em.line("Saving the results".into());
    imageio::batch::OutputPaths::new(&stack.join("stack.tif")).save(&o, &space, true, ids.len())?;
    em.line("Building the viewer tiles".into());
    write_tiles(&stack.join("tiles"), &o, ids.len())?;
    if !store.get(id)?.regions.is_empty() {
        em.line("Updating the regions".into());
        crate::regions::after_stack(store, id, &o.result, &o.alpha, &mut |m| em.line(m))?;
    }
    drop(o);
    let _ = std::fs::remove_dir_all(&cache).and_then(|_| std::fs::create_dir_all(&cache));
    em.line("Done".into());
    Ok(())
}

/// The frames to stack: complete uploads, minus excluded ones and the ground frame.
fn stack_inputs(frames_dir: &Path, p: &Project) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(frames_dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| crate::store::valid_frame_name(n))
        .filter(|n| {
            !p.settings.excluded.contains(n) && p.settings.ground_frame.as_deref() != Some(n.as_str())
        })
        .map(|n| frames_dir.join(n))
        .collect();
    v.sort();
    Ok(v)
}

/// The stage a log line starts, if any.
pub fn stage_of(message: &str) -> Option<(&'static str, f32)> {
    let m = message.trim_start();
    STAGES.iter().find(|(prefix, _, _)| m.starts_with(prefix)).map(|&(_, name, f)| (name, f))
}

/// Start the worker. `retention_s`: how long raws are kept after a stack finishes.
pub fn start(store: Arc<Store>, retention_s: f64) -> Arc<Jobs> {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let jobs = Arc::new(Jobs { tx, channels: Mutex::new(HashMap::new()) });
    let j = jobs.clone();
    tokio::spawn(async move {
        while let Some(id) = rx.recv().await {
            let (st, events) = (store.clone(), j.channel(&id));
            let id2 = id.clone();
            let outcome = tokio::task::spawn_blocking(move || run(&st, &id2, &events)).await;
            let error = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("{e:#}")),
                Err(e) => Some(format!("the stack crashed: {e}")),
            };
            let state = if error.is_none() { JobState::Done } else { JobState::Failed };
            let res = store.update(&id, |p| {
                if let Some(job) = &mut p.job {
                    job.state = state;
                    job.finished_at = Some(now());
                    job.error = error.clone();
                    if state == JobState::Done {
                        job.progress = 1.0;
                        job.stage = "Done".into();
                    }
                }
                // uploaded raws are deleted a while after; a source folder is never touched
                if p.source.is_none() {
                    p.raws_delete_after = Some(now() + retention_s);
                }
                Ok(())
            });
            if let Err(e) = res {
                tracing::error!("job {id}: recording the result: {e:#}");
            }
            if let Some(e) = &error {
                tracing::warn!("job {id} failed: {e}");
            }
            let _ = j.channel(&id).send(Event::Status { state, error });
        }
    });
    jobs
}

/// Tile pyramids of the result and its layers (one display stretch, measured on the result, for
/// all three colour layers so they compare), the matte and the sky frame count.
fn write_tiles(dir: &Path, o: &engine::pipeline::Output, n_frames: usize) -> Result<()> {
    use imageio::tiles::{write_grey, write_rgb};
    let (stretch, _) = imageio::out::Stretch::measure(&o.result, 2400);
    write_rgb(&dir.join("result"), &o.result, &stretch)?;
    write_rgb(&dir.join("sky"), &o.sky, &stretch)?;
    write_rgb(&dir.join("ground"), &o.ground, &stretch)?;
    write_grey(&dir.join("matte"), &o.alpha, 1.0)?;
    write_grey(&dir.join("skycount"), &o.count, 1.0 / n_frames as f32)?;
    // the brush's guide (stack/guide.rgb, next to the tiles directory)
    if let Some(stack) = dir.parent() {
        imageio::tiles::write_guide(&stack.join("guide.rgb"), &o.result, &stretch)?;
        crate::adjust::write_proxy(stack, &o.result, &stretch)?;
        crate::adjust::write_linear(stack, &o.result)?;
        crate::adjust::write_stars(stack, &o.result, &o.alpha)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_from_log_lines() {
        assert_eq!(
            stage_of("Registering ground (horizon silhouettes)..."),
            Some(("Aligning the ground", 0.05))
        );
        assert_eq!(stage_of("  ground  3: shift 10px"), None);
        let fractions: Vec<f32> = STAGES.iter().map(|s| s.2).collect();
        assert!(fractions.windows(2).all(|w| w[0] < w[1]), "stages in order");
    }
}
