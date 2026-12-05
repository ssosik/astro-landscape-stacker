//! Frame checks: each frame compared with the rest of the batch, as a hint for which to leave
//! out of the stack (`Project::checks`). Ported from the `night-sky-batches` tool:
//!
//! - **light**: a headlamp, car or flashlight. Per frame, the share of a small colour thumbnail
//!   at least 1.5× brighter (log ratio > 0.4, any channel) than a reference made of up to 6
//!   neighbours each side (their 30th percentile, so lit neighbours don't hide it), after a 3×3
//!   opening; minus the batch's median share. Over 0.05: Light; over 0.02: MaybeLight.
//! - **twilight**: the sky per unit of exposure (median ÷ exposure·ISO/f²) over 3× the night's
//!   (the 10th percentile of the batch).
//! - **dark**: the median under a quarter of the batch's and almost nothing bright.
//! - **bumped**: the foreground outline (an edge map of a 300×200 thumbnail) shifted over 2 px
//!   against its neighbours (phase correlation).
//! - **few stars**: under 80 % of the batch's median star count (clouds, dew, haze, focus).
//!
//! What each frame gives (thumbnails and counts) is decoded once and kept in `checks/` in the
//! project folder, keyed by the file's size and modification time; the comparisons are redone
//! over the whole batch on every run. `POST /api/projects/{id}/frames/check` starts a run in the
//! background (one per project; it goes again if the frames changed meanwhile); progress and
//! results are in the project's `checks`.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read as _, Write as _};
use std::path::{Path as FsPath, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex};

use anyhow::{Context, Result};
use api::{FrameCheck, FrameFlag, FrameMeta, Project};
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use engine::blur::{gaussian, gradients};
use engine::filters::{median_inplace, median5, percentile_inplace};
use engine::phasecorr::phase_correlate;
use engine::resize::area;
use engine::{Image, Plane};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::api::{ApiResult, conflict, not_found};
use crate::store::{Store, valid_frame_name};

static AGAIN: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
const BUMP_PX: f32 = 2.0;
const COL_H: usize = 97;

const COL_W: usize = 146;
const FEW_STARS: f32 = 0.8;

const LIGHT: f32 = 0.05;
const MAYBE_LIGHT: f32 = 0.02;

// ---------------------------------------------------------------- the run

/// Projects with a run in progress; one asked for meanwhile runs again after it.
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
const SIG_H: usize = 200;
const SIG_W: usize = 300;
const TWILIGHT: f32 = 3.0;
/// Frames decoded at once (each full-size frame is a few hundred MB as floats).
const WORKERS: usize = 3;

/// What one frame gives the checks.
#[derive(Clone, Debug, PartialEq)]
pub struct Extract {
    /// Median and 99.9th percentile of the frame's luminance (linear, 0..1).
    pub sky: f32,
    pub p999: f32,
    pub stars: u32,
    /// Linear RGB thumbnail (`COL_W` × `COL_H`), stars filtered out.
    pub col: [Plane<f32>; 3],
    /// Edge map of the scene (`SIG_W` × `SIG_H`): mostly the foreground's outline.
    pub sig: Plane<f32>,
}

/// A frame for `assess`: its extract and metadata, in capture order.
pub struct Frame<'a> {
    pub extract: &'a Extract,
    pub meta: Option<&'a FrameMeta>,
}

#[derive(Serialize, Deserialize)]
struct Header {
    key: String,
    sky: f32,
    p999: f32,
    stars: u32,
}

/// Each frame compared with the batch (`frames` in capture order). Keys are left empty.
pub fn assess(frames: &[Frame]) -> Vec<FrameCheck> {
    let n = frames.len();
    if n == 0 {
        return Vec::new();
    }
    let median = |v: &[f32]| median_inplace(&mut v.to_vec());

    // light: thumbnails in a display-like encoding, one scale for the batch
    let mut all: Vec<f32> =
        frames.iter().flat_map(|f| f.extract.col.iter().flat_map(|p| p.data.iter().copied())).collect();
    let top = (percentile_inplace(&mut all, 99.5) as f32).max(1e-6);
    drop(all);
    let enc: Vec<[Vec<f32>; 3]> = frames
        .iter()
        .map(|f| {
            std::array::from_fn(|c| {
                f.extract.col[c].data.iter().map(|x| (x / top).clamp(0.0, 1.0).powf(1.0 / 2.2)).collect()
            })
        })
        .collect();
    let shares: Vec<f32> = (0..n).map(|k| light_share(&enc, k)).collect();
    let base = median(&shares);

    // sky per unit of exposure, against the night's darkest
    let per_exposure: Vec<f32> = frames
        .iter()
        .map(|f| {
            let e = f.meta.and_then(|m| Some(m.exposure_s? * m.iso? as f64 / m.aperture?.max(0.1).powi(2)));
            match e {
                Some(e) if e > 0.0 => (f.extract.sky as f64 / e * 1e3) as f32,
                _ => f.extract.sky,
            }
        })
        .collect();
    let night = (percentile_inplace(&mut per_exposure.clone(), 10.0) as f32).max(1e-9);
    let skies: Vec<f32> = frames.iter().map(|f| f.extract.sky).collect();
    let mid_sky = median(&skies);
    let stars: Vec<f32> = frames.iter().map(|f| f.extract.stars as f32).collect();
    let mid_stars = median(&stars).max(1.0);

    (0..n)
        .map(|k| {
            let x = frames[k].extract;
            let shift = bump(frames, k);
            let light = (shares[k] - base).max(0.0);
            let mut flags = Vec::new();
            let dark = x.sky < 0.25 * mid_sky && x.p999 < 0.01;
            if dark {
                flags.push(FrameFlag::Dark);
            } else if light > LIGHT {
                flags.push(FrameFlag::Light);
            } else if light > MAYBE_LIGHT {
                flags.push(FrameFlag::MaybeLight);
            }
            if per_exposure[k] > TWILIGHT * night {
                flags.push(FrameFlag::Twilight);
            }
            if !dark && shift > BUMP_PX {
                flags.push(FrameFlag::Bumped);
            }
            let star_ratio = x.stars as f32 / mid_stars;
            if !dark && star_ratio < FEW_STARS {
                flags.push(FrameFlag::FewStars);
            }
            FrameCheck {
                key: String::new(),
                flags,
                light,
                sky: per_exposure[k] / night,
                stars: star_ratio,
                shift,
            }
        })
        .collect()
}

/// Framing shift of frame `k` against the median outline of the frames either side.
fn bump(frames: &[Frame], k: usize) -> f32 {
    let nb: Vec<&Plane<f32>> = [k.checked_sub(1), Some(k + 1)]
        .into_iter()
        .flatten()
        .filter(|&j| j < frames.len())
        .map(|j| &frames[j].extract.sig)
        .collect();
    let reference = match nb.as_slice() {
        [] => return 0.0,
        [a] => (*a).clone(),
        [a, b] => a.zip_map(b, |x, y| 0.5 * (x + y)),
        _ => unreachable!(),
    };
    let (dx, dy) = phase_correlate(&reference, &frames[k].extract.sig);
    dx.hypot(dy) as f32
}

/// `POST /api/projects/{id}/frames/check`: check the frames (refused while a stack runs: both
/// decode every frame).
async fn check(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let p = s.store.get(&id).map_err(not_found)?;
    if p.stacking() {
        return Err(conflict("a stack of this project is queued or running"));
    }
    start(s.store.clone(), id);
    Ok(StatusCode::ACCEPTED)
}

/// Local maxima well above the local background (5×5 median) and the noise.
fn count_stars(lum: &Plane<f32>) -> u32 {
    let (w, h) = (lum.width, lum.height);
    let bg = median5(&lum.data, w, h);
    let res: Vec<f32> = lum.data.iter().zip(&bg).map(|(v, b)| v - b).collect();
    let mut a: Vec<f32> = res.iter().map(|v| v.abs()).collect();
    let noise = 1.4826 * median_inplace(&mut a);
    let t = 8.0 * noise.max(1e-7);
    let mut n = 0;
    for y in 1..h.saturating_sub(1) {
        for x in 1..w - 1 {
            let v = res[y * w + x];
            if v <= t {
                continue;
            }
            let peak = (-1..=1).all(|dy: isize| {
                (-1..=1).all(|dx: isize| {
                    let j = ((y as isize + dy) as usize) * w + (x as isize + dx) as usize;
                    res[j] <= v
                })
            });
            n += peak as u32;
        }
    }
    n
}

/// The checks' view of a decoded frame.
pub fn extract(img: &Image) -> Extract {
    // 1/8 size, but never under the outline's size (`area` only reduces)
    let (w, h) = ((img.width / 8).max(SIG_W).min(img.width), (img.height / 8).max(SIG_H).min(img.height));
    let planes: [Plane<f32>; 3] =
        std::array::from_fn(|c| area(&Plane::from_vec(img.width, img.height, img.plane(c).to_vec()), w, h));
    let lum = Plane::from_vec(
        w,
        h,
        (0..w * h).map(|i| (planes[0].data[i] + planes[1].data[i] + planes[2].data[i]) / 3.0).collect(),
    );
    let mut v = lum.data.clone();
    let sky = median_inplace(&mut v);
    let p999 = percentile_inplace(&mut v, 99.9) as f32;
    let stars = count_stars(&lum);
    let col = std::array::from_fn(|c| {
        let p = &planes[c];
        area(&Plane::from_vec(w, h, median5(&p.data, w, h)), COL_W, COL_H)
    });
    Extract { sky, p999, stars, col, sig: signature(&lum) }
}

// ---------------------------------------------------------------- the cache

fn file_key(path: &FsPath) -> Result<String> {
    let m = std::fs::metadata(path)?;
    let t = m.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    Ok(format!("{}-{}", m.len(), t.as_nanos()))
}

/// The frames to check: all complete frames but the ground frame (a different exposure).
fn frame_files(store: &Store, p: &Project) -> Result<Vec<(String, PathBuf)>> {
    let dir = store.frames_src(&p.id)?;
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| valid_frame_name(n) && p.settings.ground_frame.as_deref() != Some(n.as_str()))
        .map(|n| {
            let path = dir.join(&n);
            (n, path)
        })
        .filter(|(_, p)| p.is_file())
        .collect();
    // capture order (the metadata's time), else by name
    let taken = |n: &str| p.frame_meta.get(n).and_then(|m| m.taken.clone()).unwrap_or_default();
    v.sort_by(|a, b| taken(&a.0).cmp(&taken(&b.0)).then_with(|| a.0.cmp(&b.0)));
    Ok(v)
}

/// Share of frame `k` brightened against its neighbours (see the module notes).
fn light_share(enc: &[[Vec<f32>; 3]], k: usize) -> f32 {
    const WINDOW: usize = 6;
    let n = enc.len();
    let nb: Vec<usize> = (k.saturating_sub(WINDOW)..(k + WINDOW + 1).min(n)).filter(|&j| j != k).collect();
    if nb.len() < 2 {
        return 0.0;
    }
    let np = COL_W * COL_H;
    let mut mask = vec![false; np];
    let refs: [Vec<f32>; 3] = std::array::from_fn(|c| {
        let mut v = vec![0f32; nb.len()];
        (0..np)
            .map(|i| {
                for (t, &j) in nb.iter().enumerate() {
                    v[t] = enc[j][c][i];
                }
                percentile_inplace(&mut v, 30.0) as f32
            })
            .collect()
    });
    let cur = &enc[k];
    let scale: [f32; 3] = std::array::from_fn(|c| {
        let r = median_inplace(&mut refs[c].clone());
        let m = median_inplace(&mut cur[c].clone());
        r / m.max(1e-4)
    });
    for (i, m) in mask.iter_mut().enumerate() {
        *m = (0..3).any(|c| ((cur[c][i] * scale[c] + 0.015) / (refs[c][i] + 0.015)).ln() > 0.4);
    }
    let opened = open3(&mask, COL_W, COL_H);
    opened.iter().filter(|&&b| b).count() as f32 / np as f32
}

/// The cached extract, if it was made from the file as it is now.
fn load(path: &FsPath, key: &str) -> Option<Extract> {
    let mut b = Vec::new();
    std::fs::File::open(path).ok()?.read_to_end(&mut b).ok()?;
    let nl = b.iter().position(|&c| c == b'\n')?;
    let head: Header = serde_json::from_slice(&b[..nl]).ok()?;
    let body = &b[nl + 1..];
    let (nc, ns) = (COL_W * COL_H, SIG_W * SIG_H);
    if head.key != key || body.len() != 4 * (3 * nc + ns) {
        return None;
    }
    let f: Vec<f32> = body.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    Some(Extract {
        sky: head.sky,
        p999: head.p999,
        stars: head.stars,
        col: std::array::from_fn(|c| Plane::from_vec(COL_W, COL_H, f[c * nc..(c + 1) * nc].to_vec())),
        sig: Plane::from_vec(SIG_W, SIG_H, f[3 * nc..].to_vec()),
    })
}

/// After a restart: no run is in progress.
pub fn mark_interrupted(store: &Store) -> Result<()> {
    for p in store.list()? {
        if p.checks.running {
            store.update(&p.id, |p| {
                p.checks.running = false;
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// Morphological opening with a 3×3 square (outside the image counts as set for the erosion,
/// as OpenCV's default border does).
fn open3(m: &[bool], w: usize, h: usize) -> Vec<bool> {
    let at = |m: &[bool], x: isize, y: isize, out: bool| {
        if x < 0 || y < 0 || x >= w as isize || y >= h as isize {
            out
        } else {
            m[y as usize * w + x as usize]
        }
    };
    let pass = |src: &[bool], all: bool| -> Vec<bool> {
        (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as isize, (i / w) as isize);
                let mut it = (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy)));
                if all {
                    it.all(|(dx, dy)| at(src, x + dx, y + dy, true))
                } else {
                    it.any(|(dx, dy)| at(src, x + dx, y + dy, false))
                }
            })
            .collect()
    };
    pass(&pass(m, true), false)
}

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/projects/{id}/frames/check", axum::routing::post(check))
}

/// One run: extract what isn't cached (a few frames at a time), then compare.
fn run(store: &Store, id: &str) -> Result<()> {
    let p = store.get(id)?;
    let files = frame_files(store, &p)?;
    let cache = store.dir(id)?.join("checks");
    std::fs::create_dir_all(&cache)?;
    let keys: Vec<String> = files.iter().map(|(_, path)| file_key(path)).collect::<Result<_>>()?;
    store.update(id, |p| {
        p.checks.running = true;
        p.checks.done = 0;
        p.checks.total = files.len() as u32;
        p.checks.error = None;
        Ok(())
    })?;
    let slots: Vec<Mutex<Option<Extract>>> = (0..files.len()).map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= files.len() || failed.lock().unwrap().is_some() {
                        break;
                    }
                    let (name, path) = &files[i];
                    let cached = cache.join(format!("{name}.bin"));
                    let x = match load(&cached, &keys[i]) {
                        Some(x) => x,
                        None => {
                            let r = imageio::load_image(path, imageio::ReadAs::Profile)
                                .with_context(|| format!("reading {name}"))
                                .map(|img| extract(&img))
                                .and_then(|x| save(&cached, &keys[i], &x).map(|()| x));
                            match r {
                                Ok(x) => x,
                                Err(e) => {
                                    *failed.lock().unwrap() = Some(e);
                                    break;
                                }
                            }
                        }
                    };
                    *slots[i].lock().unwrap() = Some(x);
                    let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = store.update(id, |p| {
                        p.checks.done = p.checks.done.max(d as u32);
                        Ok(())
                    });
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().unwrap() {
        return Err(e);
    }
    let extracts: Vec<Extract> = slots.into_iter().map(|m| m.into_inner().unwrap().unwrap()).collect();
    let p = store.get(id)?;
    let frames: Vec<Frame> = files
        .iter()
        .zip(&extracts)
        .map(|((n, _), x)| Frame { extract: x, meta: p.frame_meta.get(n) })
        .collect();
    let checks = assess(&frames);
    let results: BTreeMap<String, FrameCheck> = files
        .iter()
        .zip(keys)
        .zip(checks)
        .map(|(((n, _), key), c)| (n.clone(), FrameCheck { key, ..c }))
        .collect();
    // cached extracts of frames no longer there go
    if let Ok(rd) = std::fs::read_dir(&cache) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.strip_suffix(".bin").is_none_or(|n| !results.contains_key(n)) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    store.update(id, |p| {
        p.checks.frames = results;
        Ok(())
    })?;
    Ok(())
}

fn save(path: &FsPath, key: &str, x: &Extract) -> Result<()> {
    let head = serde_json::to_string(&Header { key: key.into(), sky: x.sky, p999: x.p999, stars: x.stars })?;
    let mut b = Vec::with_capacity(head.len() + 1 + 4 * (3 * COL_W * COL_H + SIG_W * SIG_H));
    b.extend_from_slice(head.as_bytes());
    b.push(b'\n');
    for v in x.col.iter().flat_map(|p| p.data.iter()).chain(&x.sig.data) {
        b.extend_from_slice(&v.to_le_bytes());
    }
    let tmp = path.with_extension("part");
    std::fs::File::create(&tmp)?.write_all(&b)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

/// The scene's edges with the stars filtered out: dominated by the foreground's outline.
fn signature(lum: &Plane<f32>) -> Plane<f32> {
    let mut v = lum.data.clone();
    let top = (percentile_inplace(&mut v, 99.5) as f32).max(1e-6);
    let g = lum.map(|x| (x / top).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0);
    let g = area(&g, SIG_W, SIG_H);
    let g = Plane::from_vec(SIG_W, SIG_H, median5(&g.data, SIG_W, SIG_H)).map(|x| x.ln_1p());
    let mut v = g.data.clone();
    let lo = percentile_inplace(&mut v, 1.0) as f32;
    let hi = percentile_inplace(&mut v, 99.0) as f32;
    let g = g.map(|x| ((x - lo) / (hi - lo).max(1e-3)).clamp(0.0, 1.0));
    let (gx, gy) = gradients(&gaussian(&g, 1.5));
    gaussian(&gx.zip_map(&gy, |a, b| a.hypot(b)), 2.0)
}

/// Run the checks in the background (again after a run in progress, if one is).
pub fn start(store: std::sync::Arc<Store>, id: String) {
    if !RUNNING.lock().unwrap().insert(id.clone()) {
        AGAIN.lock().unwrap().insert(id);
        return;
    }
    std::thread::spawn(move || {
        loop {
            let res = run(&store, &id);
            let again = AGAIN.lock().unwrap().remove(&id);
            if let Err(e) = &res {
                tracing::warn!("checking the frames of {id}: {e:#}");
            }
            let _ = store.update(&id, |p| {
                p.checks.error = res.as_ref().err().map(|e| format!("{e:#}"));
                p.checks.running = again && res.is_ok();
                Ok(())
            });
            if !again || res.is_err() {
                break;
            }
        }
        RUNNING.lock().unwrap().remove(&id);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_round_trip_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let x = extract(&frame(3, false, 0, 200));
        let p = dir.path().join("a.bin");
        save(&p, "k1", &x).unwrap();
        assert_eq!(load(&p, "k1").as_ref(), Some(&x));
        assert!(load(&p, "k2").is_none(), "a changed file is extracted again");
    }

    #[test]
    fn flags_a_lit_frame_a_bumped_one_and_one_with_few_stars() {
        let xs: Vec<Extract> = (0..9)
            .map(|k| extract(&frame(7, k == 3, if k == 6 { 48 } else { 0 }, if k == 8 { 300 } else { 900 })))
            .collect();
        let frames: Vec<Frame> = xs.iter().map(|x| Frame { extract: x, meta: None }).collect();
        let c = assess(&frames);
        for (k, c) in c.iter().enumerate() {
            let want: &[FrameFlag] = match k {
                3 => &[FrameFlag::Light],
                6 => &[FrameFlag::Bumped],
                8 => &[FrameFlag::FewStars],
                _ => &[],
            };
            assert_eq!(c.flags, want, "frame {k}: {c:?}");
        }
        assert!(
            c[3].light > 0.05 && c[0].light < 0.01,
            "{:?}",
            c.iter().map(|c| c.light).collect::<Vec<_>>()
        );
    }

    /// A synthetic frame: a dark sky with stars over a ground with a skyline, optionally lit.
    fn frame(seed: u64, lit: bool, shift: usize, stars: usize) -> Image {
        let (w, h) = (1600usize, 1200usize);
        let mut img = Image::new(w, h, 3);
        let mut rng = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let mut rnd = move || {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (rng >> 33) as f32 / (1u64 << 31) as f32
        };
        let star_xy: Vec<(usize, usize)> = (0..stars)
            .map(|_| ((rnd() * (w - 4) as f32) as usize + 2, (rnd() * 700.0) as usize + 2))
            .collect();
        for c in 0..3 {
            let p = img.plane_mut(c);
            for y in 0..h {
                for x in 0..w {
                    // a skyline: hills, moved right by `shift`
                    let xs = x.saturating_sub(shift) as f32;
                    // hills with trees of random heights (not repeating: a repeating pattern would
                    // alias the shift)
                    let tree = (((xs / 13.0) as u64).wrapping_mul(2654435761) % 97) as f32;
                    let ridge = 800.0 + 120.0 * (xs / 210.0).sin() - tree;
                    let ground = y as f32 > ridge;
                    let mut v = if ground { 0.003 } else { 0.02 };
                    if lit && ground && x < 600 {
                        v += 0.05 * (c == 0) as u8 as f32 + 0.02;
                    }
                    p[y * w + x] = v + 0.0005 * rnd();
                }
            }
            for &(x, y) in &star_xy {
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    p[(y + dy) * w + x + dx] += 0.4;
                }
            }
        }
        img
    }

    #[test]
    fn opening_drops_specks() {
        let (w, h) = (8, 6);
        let mut m = vec![false; w * h];
        m[2 * w + 2] = true; // a lone pixel
        for y in 2..5 {
            for x in 4..7 {
                m[y * w + x] = true; // a 3×3 block
            }
        }
        let o = open3(&m, w, h);
        assert!(!o[2 * w + 2]);
        assert_eq!(o.iter().filter(|&&b| b).count(), 9);
    }
}
