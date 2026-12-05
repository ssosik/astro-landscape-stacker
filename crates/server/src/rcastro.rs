//! RC Astro's tools (BlurXTerminator, NoiseXTerminator, StarXTerminator) on a project's stack,
//! through RC Astro's command-line tool `rc-astro` (its integration guide: `README-DEVS.md` beside
//! the tool). Only a copy the user installed and licensed is called, never bundled (`Config::
//! rc_astro`).
//!
//! The tools run on the stack's linear data in RC Astro's order: BlurXTerminator (deconvolution:
//! sharper stars and detail), then NoiseXTerminator; their result becomes the image every edit
//! works from (`adjust::rewrite_working`). StarXTerminator runs last, on that result, for the
//! star layer only: its stars image (original minus starless), kept to the sky by the matte,
//! replaces the app's own separation under the Stars controls. Going back rewrites the same
//! files from `stack.tif`, which is never changed; a new stack clears it all.
//!
//! What the tools take comes from the tools themselves (`rc-astro <tool> --json`): the page
//! shows those controls, and the server checks each value against them and builds the command
//! line itself, so nothing the page sends reaches the command line as text.
//!
//! - `GET /api/rc-astro` — whether the tool is there, and each product's licence and controls
//!   (`?refresh=true` asks the tool again)
//! - `POST /api/projects/{id}/rc-astro` — run tools (`api::RcAstroRun`); progress in the
//!   project's `rc_astro`
//! - `POST /api/projects/{id}/rc-astro/cancel` — stop a run (the tool running is killed; the
//!   image stays as it was), unless it is already rewriting the image
//! - `DELETE /api/projects/{id}/rc-astro` — back to the stack as made

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write as _};
use std::path::{Path as FsPath, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::{Context, Result, bail, ensure};
use api::{RcAstroInfo, RcAstroProduct, RcAstroRun, RcAstroStep, rc_astro_condition, rc_astro_truthy};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::api::{ApiError, ApiResult, conflict, internal, not_found};
use crate::store::{Store, now};

/// Who calls the tool, as RC Astro asks integrators to say (`--host`, schema 6 and later).
const HOST: &str = concat!("astro-landscape-stacker-", env!("CARGO_PKG_VERSION"));

/// The tool's answer, kept until asked to refresh: (tool, schema version, info).
static INFO: Mutex<Option<(PathBuf, u64, RcAstroInfo)>> = Mutex::new(None);

/// The products the app runs, in the order it runs them.
const ORDER: [&str; 3] = ["bxt", "nxt", "sxt"];

/// The runs in progress, by project.
static RUNS: LazyLock<Mutex<HashMap<String, Arc<Ctl>>>> = LazyLock::new(Default::default);

/// A run in progress, for `cancel`: once it rewrites the image it can't be stopped.
#[derive(Default)]
struct Ctl {
    /// (cancelled, committed)
    phase: Mutex<(bool, bool)>,
    /// The tool running, killed on cancel.
    child: Mutex<Option<std::process::Child>>,
}

impl Ctl {
    fn check(&self) -> Result<()> {
        if self.phase.lock().unwrap().0 {
            bail!(RunCancelled);
        }
        Ok(())
    }

    /// From here the run goes to the end: fails if it was cancelled first.
    fn commit(&self) -> Result<()> {
        let mut ph = self.phase.lock().unwrap();
        if ph.0 {
            bail!(RunCancelled);
        }
        ph.1 = true;
        Ok(())
    }
}

#[derive(Deserialize)]
struct InfoQuery {
    #[serde(default)]
    refresh: bool,
}

/// The error a cancelled run ends with.
#[derive(Debug)]
struct RunCancelled;

impl std::fmt::Display for RunCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

/// A run's lines in the stack's log (`stack/log.jsonl`, under Frames → Stack → Log) and to the
/// pages watching the project's events, as the stack's own lines are.
struct RunLog {
    file: Option<std::fs::File>,
    events: tokio::sync::broadcast::Sender<api::Event>,
    t0: f64,
    said: std::collections::HashSet<String>,
}

impl RunLog {
    fn elapsed(&self) -> f64 {
        now() - self.t0
    }

    fn line(&mut self, message: impl std::fmt::Display) {
        let e = api::Event::Log { t: now() - self.t0, message: format!("RC Astro: {message}") };
        if let (Some(f), Ok(text)) = (&mut self.file, serde_json::to_string(&e)) {
            let _ = writeln!(f, "{text}");
        }
        let _ = self.events.send(e);
    }

    /// A line said once per run (the same notice from each tool).
    fn once(&mut self, message: String) {
        if self.said.insert(message.clone()) {
            self.line(message);
        }
    }

    fn open(store: &Store, id: &str, events: tokio::sync::broadcast::Sender<api::Event>) -> Self {
        let file = store.stack_dir(id).ok().and_then(|d| {
            std::fs::OpenOptions::new().create(true).append(true).open(d.join("log.jsonl")).ok()
        });
        Self { file, events, t0: now(), said: Default::default() }
    }
}

/// Marks the project as running RC Astro's tools (refused while it is busy or has no stack).
fn begin(store: &Store, id: &str, stage: &str) -> ApiResult<()> {
    store
        .update(id, |p| {
            ensure!(p.stack_job().is_some(), "this project has no finished stack");
            ensure!(!p.busy(), "this project is busy (a stack or RC Astro's tools are running)");
            p.rc_astro.running = true;
            p.rc_astro.progress = 0.0;
            p.rc_astro.stage = stage.to_string();
            p.rc_astro.error = None;
            Ok(())
        })
        .map_err(|e| if store.get(id).is_err() { not_found(e) } else { conflict(format!("{e:#}")) })?;
    Ok(())
}

/// `POST …/rc-astro/cancel`: stop the project's run (its image stays as it was).
async fn cancel(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    let ctl = RUNS
        .lock()
        .unwrap()
        .get(&id)
        .cloned()
        .ok_or_else(|| conflict("RC Astro isn't running on this project"))?;
    {
        let mut ph = ctl.phase.lock().unwrap();
        if ph.1 {
            return Err(conflict("too late to cancel: RC Astro's result is being written"));
        }
        ph.0 = true;
    }
    if let Some(c) = ctl.child.lock().unwrap().as_mut() {
        let _ = c.kill();
    }
    progress_stage(&s.store, &id, "Cancelling");
    Ok(StatusCode::ACCEPTED)
}

/// The tool's products and controls (from the cache unless `refresh`), and its schema version.
fn describe(cli: &FsPath, refresh: bool) -> Result<(u64, RcAstroInfo)> {
    let mut cache = INFO.lock().unwrap_or_else(|e| e.into_inner());
    if !refresh
        && let Some((p, schema, i)) = cache.as_ref()
        && p == cli
    {
        return Ok((*schema, i.clone()));
    }
    ensure!(cli.is_file(), "RC Astro's command-line tool isn't at {}", cli.display());
    let products = query(cli, &["--json"])?;
    let schema = products["schemaVersion"].as_u64().unwrap_or(0);
    ensure!(
        schema >= 3,
        "this rc-astro is too old (format {schema}); update it with `rc-astro update --install`"
    );
    let host: Vec<&str> = if schema >= 6 { vec!["--host", HOST] } else { vec![] };
    let mut info = RcAstroInfo {
        available: true,
        cli_version: products["cliVersion"].as_str().map(str::to_string),
        ..Default::default()
    };
    for entry in products["products"].as_array().into_iter().flatten() {
        let Some(key) = entry["key"].as_str().filter(|k| ORDER.contains(k)) else { continue };
        let mut args = vec![key, "--json"];
        args.extend(&host);
        let doc = query(cli, &args)?;
        let mut p: RcAstroProduct =
            serde_json::from_value(doc).with_context(|| format!("reading {key}'s description"))?;
        p.key = key.to_string();
        p.licensed = entry["license"]["valid"].as_bool().unwrap_or(false);
        // the tool names the computer and account after "on": not needed here
        let message = entry["license"]["message"].as_str().unwrap_or_default();
        p.license_message = message.split(" on ").next().unwrap_or_default().trim().to_string();
        info.products.push(p);
    }
    info.products.sort_by_key(|p| ORDER.iter().position(|k| *k == p.key));
    *cache = Some((cli.to_path_buf(), schema, info.clone()));
    Ok((schema, info))
}

/// Records the end of a run: the tools now applied (empty: the stack as made) or the error.
fn finish(store: &Store, id: &str, res: Result<Vec<RcAstroStep>>, log: &mut RunLog) {
    let cancelled = res.as_ref().is_err_and(|e| e.downcast_ref::<RunCancelled>().is_some());
    match &res {
        Ok(_) => log.line(format_args!("done in {:.0} s", log.elapsed())),
        Err(_) if cancelled => log.line(format_args!("cancelled after {:.0} s", log.elapsed())),
        Err(e) => log.line(format_args!("failed after {:.0} s: {e:#}", log.elapsed())),
    }
    let r = store.update(id, |p| {
        let st = &mut p.rc_astro;
        st.running = false;
        st.progress = 1.0;
        match &res {
            Ok(applied) => {
                st.applied = applied.clone();
                st.version = now();
                st.stage = "Done".into();
                st.error = None;
            }
            // the image is as it was before the run
            Err(_) if cancelled => {
                st.stage = "Cancelled".into();
                st.error = None;
            }
            Err(e) => {
                st.stage = "Failed".into();
                st.error = Some(format!("{e:#}"));
            }
        }
        Ok(())
    });
    if !cancelled && let Err(e) = &res {
        tracing::warn!("RC Astro on {id}: {e:#}");
    }
    if let Err(e) = r {
        tracing::warn!("recording RC Astro's end on {id}: {e:#}");
    }
}

async fn info(State(s): State<AppState>, Query(q): Query<InfoQuery>) -> ApiResult<Json<RcAstroInfo>> {
    let Some(cli) = s.cfg.rc_astro.clone() else { return Ok(Json(RcAstroInfo::default())) };
    let info = tokio::task::spawn_blocking(move || describe(&cli, q.refresh).map(|(_, i)| i))
        .await
        .map_err(internal)?;
    Ok(Json(info.unwrap_or_else(|e| RcAstroInfo { error: Some(format!("{e:#}")), ..Default::default() })))
}

/// After a restart: a run the server was in the middle of has stopped (its files may be part
/// old, part new, so the person is told to run it again or go back).
pub fn mark_interrupted(store: &Arc<Store>) -> Result<usize> {
    let mut n = 0;
    for p in store.list()? {
        if p.rc_astro.running {
            store.update(&p.id, |p| {
                p.rc_astro.running = false;
                p.rc_astro.stage = "Stopped".into();
                p.rc_astro.error = Some(
                    "the app stopped while RC Astro's tools ran; run them again, or go back to the stack as made"
                        .into(),
                );
                Ok(())
            })?;
            n += 1;
        }
    }
    Ok(n)
}

/// The command-line options for one step, from the tool's own description: each value checked
/// against its parameter (type, range, choices), defaults and parameters a mode or condition
/// fixes left out.
pub fn options(p: &RcAstroProduct, step: &RcAstroStep) -> Result<Vec<String>> {
    let name = &p.display_name;
    let mode = match &step.mode {
        Some(m) => {
            Some(p.modes.iter().find(|x| &x.name == m).with_context(|| format!("{name} has no mode {m}"))?)
        }
        None => None,
    };
    for k in step.values.keys() {
        ensure!(p.parameters.iter().any(|q| &q.name == k), "{name} has no setting {k}");
    }
    let value = |n: &str| -> Value {
        mode.and_then(|m| m.pins.get(n))
            .or_else(|| step.values.get(n))
            .or_else(|| p.parameters.iter().find(|q| q.name == n).map(|q| &q.default))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let truthy = |n: &str| rc_astro_truthy(&value(n));
    // the flags are the tool's own; still, only options go before the file names
    let option = |f: &str| -> Result<String> {
        ensure!(f.starts_with("--") && f.len() > 2, "{name}: unexpected option {f} in its description");
        Ok(f.to_string())
    };
    let mut out = Vec::new();
    if let Some(m) = mode {
        out.push(option(&m.flag)?);
    }
    for q in &p.parameters {
        let (Some(flag), Some(v)) = (&q.flag, step.values.get(&q.name)) else { continue };
        if mode.is_some_and(|m| m.pins.contains_key(&q.name))
            || q.disabled_if.as_deref().is_some_and(|e| rc_astro_condition(e, &truthy))
        {
            continue;
        }
        let label = &q.label;
        let flag = &option(flag)?;
        match q.kind.as_str() {
            "float" | "int" => {
                let x = v.as_f64().with_context(|| format!("{name}: {label} takes a number"))?;
                let (lo, hi) = (q.min.unwrap_or(f64::MIN), q.max.unwrap_or(f64::MAX));
                ensure!(x.is_finite() && (lo..=hi).contains(&x), "{name}: {label} is {lo} to {hi}");
                if q.default.as_f64().is_some_and(|d| d == x) {
                    continue;
                }
                let text = if q.kind == "int" {
                    ensure!(x.fract() == 0.0, "{name}: {label} takes a whole number");
                    format!("{}", x as i64)
                } else {
                    format!("{x:.*}", q.precision.unwrap_or(3) as usize)
                };
                out.extend([flag.clone(), text]);
            }
            "bool" => {
                let b = v.as_bool().with_context(|| format!("{name}: {label} is on or off"))?;
                if q.default.as_bool() == Some(b) {
                    continue;
                }
                out.push(if b { flag.clone() } else { format!("{flag}=false") });
            }
            "enum" => {
                ensure!(q.options.iter().any(|o| &o.value == v), "{name}: {label} has no choice {v}");
                if *v == q.default {
                    continue;
                }
                let text = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                out.extend([flag.clone(), text]);
            }
            other => bail!("{name}: {label} is of a kind this app doesn't know ({other})"),
        }
    }
    Ok(out)
}

/// The steps to run, in the app's order, each with its options; refused before anything runs
/// if a product is unknown, unlicensed, repeated or a value is wrong.
fn plan(info: &RcAstroInfo, run: &RcAstroRun) -> Result<Vec<(RcAstroProduct, RcAstroStep, Vec<String>)>> {
    ensure!(!run.steps.is_empty(), "choose a tool to run");
    let mut steps = Vec::new();
    for key in ORDER {
        let mut chosen = run.steps.iter().filter(|s| s.product == key);
        let Some(step) = chosen.next() else { continue };
        ensure!(chosen.next().is_none(), "{key} is chosen twice");
        let p = info
            .products
            .iter()
            .find(|p| p.key == key)
            .with_context(|| format!("RC Astro has no {key} here"))?;
        ensure!(p.licensed, "{} isn't licensed on this computer ({})", p.display_name, p.license_message);
        let mut step = step.clone();
        if key == "sxt" {
            // the star layer needs StarXTerminator's stars image as a difference (not screened)
            step.values.retain(|k, _| k != "stars" && k != "unscreen");
        }
        let mut opts = options(p, &step)?;
        if key == "sxt" {
            opts.push("--stars".into());
        }
        steps.push((p.clone(), step, opts));
    }
    for s in &run.steps {
        ensure!(ORDER.contains(&s.product.as_str()), "this app doesn't run {}", s.product);
    }
    Ok(steps)
}

/// The run: the stack's linear data out to a float TIFF, each tool on the last one's result,
/// then the edits' files rewritten from the final image (and StarXTerminator's stars).
fn process(
    store: &Store,
    id: &str,
    cli: &FsPath,
    schema: u64,
    steps: &[(RcAstroProduct, RcAstroStep, Vec<String>)],
    log: &mut RunLog,
    ctl: &Ctl,
) -> Result<()> {
    let stack = store.stack_dir(id)?;
    let what: Vec<String> = steps
        .iter()
        .map(|(p, _, o)| {
            if o.is_empty() {
                p.display_name.clone()
            } else {
                format!("{} ({})", p.display_name, o.join(" "))
            }
        })
        .collect();
    log.line(format_args!("running {}", what.join(", then ")));
    let dir = stack.join("rc-astro");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let res = (|| -> Result<()> {
        progress(store, id, "Preparing the stack", 0.0);
        let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
            .context("reading the stacked image")?;
        let (w, h) = (img.width, img.height);
        let input = dir.join("in.tif");
        imageio::tiff::write_tiff_f32(&input, &img)?;
        // each tool's share of the bar; the last share is for rewriting the files
        let n = steps.len() as f32 + 1.0;
        let mut current = input.clone();
        let mut stars = None;
        for (i, (p, _, opts)) in steps.iter().enumerate() {
            let out = dir.join(format!("{}.tif", p.key));
            let stage = p.display_name.clone();
            let t = log.elapsed();
            ctl.check()?;
            tool(cli, schema, &p.key, &p.display_name, &current, &out, opts, log, ctl, &mut |f| {
                progress(store, id, &stage, (i as f32 + f) / n)
            })?;
            log.line(format_args!("{} done in {:.0} s", p.display_name, log.elapsed() - t));
            if p.key == "sxt" {
                stars = Some(dir.join("sxt-stars.tif"));
            } else {
                current = out;
            }
        }
        ctl.commit()?;
        progress(store, id, "Updating the image", (n - 1.0) / n);
        log.line("updating the image the edits work from");
        let result = if current == input {
            img
        } else {
            drop(img);
            imageio::load_image(&current, imageio::ReadAs::Profile).context("reading RC Astro's result")?
        };
        ensure!(
            (result.width, result.height, result.channels) == (w, h, 3),
            "RC Astro's result isn't the stack's size"
        );
        let matte =
            imageio::out::read_png_gray(&stack.join("stack-mask.png")).context("reading the matte")?;
        let stars = match stars {
            Some(path) => {
                let mut s = imageio::load_image(&path, imageio::ReadAs::Profile)
                    .context("reading StarXTerminator's stars")?;
                ensure!(
                    (s.width, s.height, s.channels) == (w, h, 3),
                    "StarXTerminator's stars aren't the stack's size"
                );
                // the sky's stars only (as the app's own separation)
                for c in 0..3 {
                    for (v, &m) in s.plane_mut(c).iter_mut().zip(&matte.data) {
                        *v = v.max(0.0) * m.clamp(0.0, 1.0);
                    }
                }
                Some(s)
            }
            None => None,
        };
        crate::adjust::rewrite_working(&stack, &result, &matte, stars.as_ref())
    })();
    let _ = std::fs::remove_dir_all(&dir);
    res
}

fn progress(store: &Store, id: &str, stage: &str, f: f32) {
    let _ = store.update(id, |p| {
        p.rc_astro.stage = stage.to_string();
        p.rc_astro.progress = f.clamp(0.0, 1.0);
        Ok(())
    });
}

fn progress_stage(store: &Store, id: &str, stage: &str) {
    let _ = store.update(id, |p| {
        if p.rc_astro.running {
            p.rc_astro.stage = stage.to_string();
        }
        Ok(())
    });
}

/// Runs the tool for a JSON document on stdout (its exit status aside: an unlicensed product's
/// description still comes).
fn query(cli: &FsPath, args: &[&str]) -> Result<Value> {
    let out = Command::new(cli)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {}", cli.display()))?;
    serde_json::from_slice(&out.stdout).with_context(|| {
        let err = String::from_utf8_lossy(&out.stderr);
        format!("rc-astro {} gave no description ({})", args.join(" "), err.trim())
    })
}

async fn revert(State(s): State<AppState>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    begin(&s.store, &id, "Going back to the stack as made")?;
    let store = s.store.clone();
    let events = s.jobs.channel(&id);
    std::thread::spawn(move || {
        let mut log = RunLog::open(&store, &id, events);
        log.line("going back to the stack as made");
        let res = (|| -> Result<()> {
            let stack = store.stack_dir(&id)?;
            let img = imageio::load_image(&stack.join("stack.tif"), imageio::ReadAs::Profile)
                .context("reading the stacked image")?;
            let matte =
                imageio::out::read_png_gray(&stack.join("stack-mask.png")).context("reading the matte")?;
            crate::adjust::rewrite_working(&stack, &img, &matte, None)
        })();
        finish(&store, &id, res.map(|()| Vec::new()), &mut log);
    });
    Ok(StatusCode::ACCEPTED)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/rc-astro", get(info))
        .route("/api/projects/{id}/rc-astro", axum::routing::post(run).delete(revert))
        .route("/api/projects/{id}/rc-astro/cancel", axum::routing::post(cancel))
}

async fn run(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(run): Json<RcAstroRun>,
) -> ApiResult<StatusCode> {
    let cli = s.cfg.rc_astro.clone().ok_or_else(|| not_found("RC Astro isn't set up in this app"))?;
    let (schema, info) = {
        let cli = cli.clone();
        tokio::task::spawn_blocking(move || describe(&cli, false))
            .await
            .map_err(internal)?
            .map_err(|e| ApiError(StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}")))?
    };
    let steps = plan(&info, &run).map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("{e:#}")))?;
    begin(&s.store, &id, "Starting")?;
    let store = s.store.clone();
    let events = s.jobs.channel(&id);
    let ctl = Arc::new(Ctl::default());
    RUNS.lock().unwrap().insert(id.clone(), ctl.clone());
    std::thread::spawn(move || {
        let mut log = RunLog::open(&store, &id, events);
        let res = process(&store, &id, &cli, schema, &steps, &mut log, &ctl);
        RUNS.lock().unwrap().remove(&id);
        finish(&store, &id, res.map(|()| steps.into_iter().map(|(_, s, _)| s).collect()), &mut log);
    });
    Ok(StatusCode::ACCEPTED)
}

/// One tool on `input` into `output` (32-bit float), reporting its progress (0..1).
#[allow(clippy::too_many_arguments)]
fn tool(
    cli: &FsPath,
    schema: u64,
    key: &str,
    name: &str,
    input: &FsPath,
    output: &FsPath,
    opts: &[String],
    log: &mut RunLog,
    ctl: &Ctl,
    on_progress: &mut dyn FnMut(f32),
) -> Result<()> {
    let mut cmd = Command::new(cli);
    cmd.arg(key).args(opts).args(["--depth", "32F", "--overwrite", "--json"]);
    if schema >= 6 {
        cmd.args(["--host", HOST]);
    }
    cmd.arg("-o").arg(output).arg(input);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("running {}", cli.display()))?;
    let mut stderr = child.stderr.take().context("the tool's error output")?;
    let stdout = child.stdout.take().context("the tool's output")?;
    // where cancel can kill it (at once if it already was cancelled)
    {
        let mut slot = ctl.child.lock().unwrap();
        if ctl.phase.lock().unwrap().0 {
            let _ = child.kill();
        }
        *slot = Some(child);
    }
    let errors = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let mut error = None;
    let mut last = -1.0f32;
    let mut quarter = 0;
    let mut version = String::new();
    for line in BufReader::new(stdout).lines() {
        let Ok(v) = serde_json::from_str::<Value>(&line?) else { continue };
        match v["event"].as_str() {
            Some("progress") => {
                let f = v["done"].as_f64().unwrap_or(0.0) as f32 / 100.0;
                // the project file is rewritten for each report: every 2 % is enough
                if f - last >= 0.02 || f >= 1.0 {
                    last = f;
                    on_progress(f);
                }
                // the log every quarter
                let q = (f * 4.0).floor() as i32;
                if (1..4).contains(&q) && q > quarter {
                    quarter = q;
                    log.line(format_args!("{name} {} %", q * 25));
                }
            }
            Some("error") => {
                error = v["message"].as_str().map(str::to_string);
                log.line(format_args!("{name}: {}", error.as_deref().unwrap_or("error")));
            }
            Some("warning") => {
                log.line(format_args!("{name}: {}", v["message"].as_str().unwrap_or("warning")))
            }
            Some("info") => match v["topic"].as_str() {
                Some("version") => version = v["cliVersion"].as_str().unwrap_or_default().to_string(),
                Some("device") => log.line(format_args!(
                    "{name} on the {} ({}), rc-astro {version}",
                    v["device"].as_str().unwrap_or("?").to_uppercase(),
                    v["provider"].as_str().unwrap_or("?")
                )),
                Some("modelDownload") if v["status"].as_str() == Some("downloading") => log.line(
                    format_args!("{name}: downloading its model {}", v["file"].as_str().unwrap_or_default()),
                ),
                Some("license") => {
                    log.line(format_args!("{name}: {}", v["message"].as_str().unwrap_or_default()))
                }
                Some("update") => log.once(format!(
                    "rc-astro {} is available ({})",
                    v["new"].as_str().unwrap_or("?"),
                    v["instruction"].as_str().unwrap_or("rc-astro update --install")
                )),
                _ => {}
            },
            _ => {}
        }
    }
    let mut child = ctl.child.lock().unwrap().take().context("the tool's process")?;
    let status = child.wait()?;
    let stderr = errors.join().unwrap_or_default();
    ctl.check()?;
    if status.code() == Some(77) {
        bail!("{name} isn't licensed on this computer");
    }
    if !status.success() {
        let why = error.or_else(|| stderr.lines().rev().find(|l| !l.trim().is_empty()).map(str::to_string));
        bail!("{name} failed: {}", why.unwrap_or_else(|| status.to_string()));
    }
    ensure!(output.is_file(), "{name} wrote no result");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BlurXTerminator as `rc-astro bxt --json` describes it (abridged).
    fn bxt() -> RcAstroProduct {
        serde_json::from_value(serde_json::json!({
            "key": "bxt", "displayName": "BlurXTerminator",
            "parameters": [
                {"label": "Sharpen Stars", "name": "ss", "flag": "--ss", "type": "float", "precision": 2,
                 "default": 0.5, "min": 0.0, "max": 0.7, "disabledIf": "lp"},
                {"label": "PSF Diameter", "name": "nsd", "flag": "--nsd", "type": "float", "precision": 1,
                 "default": 0.0, "min": 0.0, "max": 8.0, "disabledIf": "ansp && !lp", "disabledValue": 0.0},
                {"label": "Automatic PSF", "name": "ansp", "flag": "--ansp", "type": "bool", "default": true},
                {"label": "Sharpen Nonstellar", "name": "sn", "flag": "--sn", "type": "float", "precision": 2,
                 "default": 0.5, "min": 0.0, "max": 1.0},
                {"label": "Lunar/Planetary Mode", "name": "lp", "flag": "--lp", "type": "bool", "default": false},
                {"label": "Separate", "name": "sep", "type": "bool", "default": false, "guiOnly": true}
            ],
            "modes": [{"flag": "--correct-only", "name": "correctOnlyMode", "label": "Correct Only",
                       "pins": {"ss": 0.0, "sn": 0.0, "ansp": true}}]
        }))
        .unwrap()
    }

    /// A cancelled run kills the tool running and ends as cancelled; one that is already
    /// writing its result can't be cancelled.
    #[cfg(unix)]
    #[test]
    fn cancel_kills_the_tool() {
        let dir = tempfile::tempdir().unwrap();
        // a stand-in for rc-astro: reports progress, then hangs
        let cli = dir.path().join("rc-astro");
        std::fs::write(&cli, "#!/bin/sh\necho '{\"event\":\"progress\",\"done\":10}'\nexec sleep 30\n")
            .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ctl = Arc::new(Ctl::default());
        let c2 = ctl.clone();
        let t = std::time::Instant::now();
        let run = std::thread::spawn(move || {
            let mut log = RunLog {
                file: None,
                events: tokio::sync::broadcast::channel(16).0,
                t0: now(),
                said: Default::default(),
            };
            let (i, o) = (dir.path().join("in.tif"), dir.path().join("out.tif"));
            tool(&cli, 6, "nxt", "NoiseXTerminator", &i, &o, &[], &mut log, &c2, &mut |_| {})
        });
        while ctl.child.lock().unwrap().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        ctl.phase.lock().unwrap().0 = true;
        ctl.child.lock().unwrap().as_mut().unwrap().kill().unwrap();
        let e = run.join().unwrap().unwrap_err();
        assert!(e.downcast_ref::<RunCancelled>().is_some(), "{e:#}");
        assert!(t.elapsed() < std::time::Duration::from_secs(10), "killed, not waited for");
        assert!(ctl.commit().is_err(), "a cancelled run doesn't go on to write its result");
        let late = Ctl::default();
        late.commit().unwrap();
        assert!(late.phase.lock().unwrap().1);
    }

    #[test]
    fn options_from_the_tools_description() {
        let p = bxt();
        // defaults are left out; values formatted to the parameter's precision
        assert_eq!(
            options(&p, &step(serde_json::json!({"ss": 0.5, "sn": 0.25}), None)).unwrap(),
            ["--sn", "0.25"]
        );
        // a bool default-on turned off; a manual PSF only once automatic PSF is off
        assert_eq!(
            options(&p, &step(serde_json::json!({"ansp": false, "nsd": 3.0}), None)).unwrap(),
            ["--nsd", "3.0", "--ansp=false"]
        );
        assert!(options(&p, &step(serde_json::json!({"nsd": 3.0}), None)).unwrap().is_empty());
        // a mode: its flag, and the settings it fixes left out
        assert_eq!(
            options(&p, &step(serde_json::json!({"ss": 0.6, "sn": 0.9}), Some("correctOnlyMode"))).unwrap(),
            ["--correct-only"]
        );
        // a control that only shows others never reaches the command line
        assert!(options(&p, &step(serde_json::json!({"sep": true}), None)).unwrap().is_empty());
        // refused: out of range, wrong type, unknown setting or mode
        for (v, m) in [
            (serde_json::json!({"ss": 0.9}), None),
            (serde_json::json!({"ss": "0.6; rm -rf /"}), None),
            (serde_json::json!({"lp": "yes"}), None),
            (serde_json::json!({"deactivate": true}), None),
            (serde_json::json!({}), Some("deactivateMode")),
        ] {
            assert!(options(&p, &step(v.clone(), m)).is_err(), "{v} {m:?}");
        }
    }

    #[test]
    fn plans_run_in_rc_astros_order() {
        let mut nxt = bxt();
        nxt.key = "nxt".into();
        nxt.display_name = "NoiseXTerminator".into();
        let mut sxt = bxt();
        sxt.key = "sxt".into();
        sxt.display_name = "StarXTerminator".into();
        let mut info = RcAstroInfo { available: true, products: vec![bxt(), nxt, sxt], ..Default::default() };
        for p in &mut info.products {
            p.licensed = true;
        }
        let s = |k: &str| RcAstroStep { product: k.into(), ..Default::default() };
        let order: Vec<_> = plan(&info, &RcAstroRun { steps: vec![s("sxt"), s("nxt"), s("bxt")] })
            .unwrap()
            .into_iter()
            .map(|(p, _, o)| (p.key, o))
            .collect();
        assert_eq!(
            order,
            [
                ("bxt".to_string(), vec![]),
                ("nxt".into(), vec![]),
                ("sxt".into(), vec!["--stars".to_string()])
            ]
        );
        assert!(plan(&info, &RcAstroRun { steps: vec![s("bxt"), s("bxt")] }).is_err());
        assert!(plan(&info, &RcAstroRun { steps: vec![s("gxt")] }).is_err());
        assert!(plan(&info, &RcAstroRun::default()).is_err());
        info.products[0].licensed = false;
        assert!(plan(&info, &RcAstroRun { steps: vec![s("bxt")] }).is_err());
    }

    fn step(values: Value, mode: Option<&str>) -> RcAstroStep {
        RcAstroStep {
            product: "bxt".into(),
            values: serde_json::from_value(values).unwrap(),
            mode: mode.map(str::to_string),
        }
    }
}
