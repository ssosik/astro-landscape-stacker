//! The whole stacking pipeline (stages 3-13), in the order of `main()` in
//! `reference/python/milky_way_stack.py`. Takes decoded frames, returns the stacked layers,
//! matte and composite; all messages go to `log` (the same lines the Python prints).

use crate::blur::gaussian;
use crate::combine::{apply_ground_frame, combine, level_match, select_ground_frames};
use crate::ground::{GroundFit, Pyramid, align_ground_frame, ground_homographies};
use crate::hotpix::fix_hot_pixels;
use crate::image::Image;
use crate::layers::{composite, decompose_layers};
use crate::linalg::apply;
use crate::mask::auto_sky_mask;
use crate::matte::{MatteParams, soft_matte};
use crate::plane::{Mask, Plane};
use crate::stack::{build_stacks, frame_sky_masks};
use crate::stars::sky_alignment;
use crate::warp::{warp_linear, warp_perspective_lanczos4};

#[derive(Clone, Debug)]
pub struct Options {
    /// Reference frame index; default the middle frame.
    pub reference: Option<usize>,
    /// A sky mask to use instead of the automatic one (must match the reference frame).
    pub sky_mask: Option<Mask>,
    /// Rejection threshold in robust sigmas (3.0).
    pub kappa: f32,
    /// Ground frames at most this much brighter than the darkest are used (0.20).
    pub ground_tol: f64,
    /// Px a frame's own ground is grown before its sky is used (6).
    pub edge: usize,
    /// Sky background matching scale, px; 0 = off (32).
    pub level_scale: f64,
    /// Restore trails at least this long, px (`--keep-streaks`); None = remove them.
    pub keep_streaks: Option<f64>,
    /// Composite with the binary sky mask blurred by this many px instead of the soft matte.
    pub hard_mask: Option<f64>,
    /// Keep the sky and ground stacks in memory-mapped temp files in this folder instead of in
    /// memory (same results; the OS can page them out, and stacks can exceed RAM).
    pub scratch: Option<std::path::PathBuf>,
    /// Return the stage 10 stacks too (`Output::stacked_*`), for parity checks.
    pub keep_stacked: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            reference: None,
            sky_mask: None,
            kappa: 3.0,
            ground_tol: 0.20,
            edge: 6,
            level_scale: 32.0,
            keep_streaks: None,
            hard_mask: None,
            scratch: None,
            keep_stacked: false,
        }
    }
}

pub struct Output {
    /// alpha * sky + (1 - alpha) * ground.
    pub result: Image,
    /// Sky and ground layers (decomposed with the soft matte; the plain stacks with a hard mask).
    pub sky: Image,
    pub ground: Image,
    pub alpha: Plane<f32>,
    /// Frames per sky pixel.
    pub count: Plane<f32>,
    /// The stage 10 stacks, before the layer split, with `Options::keep_stacked`.
    pub stacked_sky: Option<Image>,
    pub stacked_ground: Option<Image>,
    pub reference: usize,
    pub sky_ref: Mask,
    pub ground_fits: Vec<GroundFit>,
    /// ECC score of the single ground frame, if one was given.
    pub ground_frame_ecc: Option<f64>,
}

/// Where a single ground frame was shot relative to the batch (by file name, as the Python
/// compares them): it decides which end frame's drift seeds its alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShotWhen {
    Before,
    During,
    After,
}

/// Run stages 3-13. `ids` are the frames' ids (for log lines); `ground_frame` is an optional
/// single frame for the ground (`--ground-frame`), processed like the stacked frames.
pub fn run(
    mut frames: Vec<Image>,
    ids: &[String],
    ground_frame: Option<(Image, ShotWhen)>,
    opts: &Options,
    log: &mut dyn FnMut(String),
) -> Result<Output, String> {
    let n = frames.len();
    if n < 2 {
        return Err("need at least 2 frames".into());
    }
    let (w, h) = (frames[0].width, frames[0].height);
    if let Some(bad) = frames.iter().zip(ids).find(|(f, _)| (f.width, f.height) != (w, h)) {
        return Err(format!(
            "frames differ in size: {} is {}x{}, the first is {w}x{h}",
            bad.1, bad.0.width, bad.0.height
        ));
    }
    let (mut gframe, when) = match ground_frame {
        Some((g, wh)) => {
            if (g.width, g.height) != (w, h) {
                return Err(format!(
                    "the ground frame is {}x{}, the stack frames are {w}x{h}: export it with the same settings",
                    g.width, g.height
                ));
            }
            (Some(g), Some(wh))
        }
        None => (None, None),
    };

    // stage 3 (the ground frame takes part, as in the Python)
    let hot = if let Some(g) = gframe.take() {
        frames.push(g);
        let r = fix_hot_pixels(&mut frames, 8.0);
        gframe = frames.pop();
        r
    } else {
        fix_hot_pixels(&mut frames, 8.0)
    };
    log(format!("  {w}x{h}; repaired {} hot pixels", hot.pixels.len()));

    let reference = opts.reference.unwrap_or(n / 2);
    if reference >= n {
        return Err(format!("reference {reference} is not among the {n} frames"));
    }
    log(format!("Reference frame: {}", ids[reference]));

    // stage 4
    let sky_ref = match &opts.sky_mask {
        Some(m) => m.clone(),
        None => auto_sky_mask(&frames[reference]).sky,
    };
    log(format!(
        "Sky mask: {:.1}% of reference frame{}",
        sky_ref.count() as f64 / sky_ref.len() as f64 * 100.0,
        if opts.sky_mask.is_some() { " (given; it must match the reference frame)" } else { " (auto)" }
    ));

    // stage 5
    log("Registering ground (horizon silhouettes)...".into());
    // one frame at a time (each is parallel inside), to bound the full-size temporaries
    let pyramids: Vec<Pyramid> = frames.iter().map(Pyramid::new).collect();
    let ground_fits = ground_homographies(&pyramids, reference, &sky_ref, log);

    // stage 11, alignment part
    let mut gwarped: Option<(Image, Plane<f32>)> = None;
    let mut ground_frame_ecc = None;
    if let (Some(g), Some(when)) = (&gframe, when) {
        let near = match when {
            ShotWhen::Before => 0,
            ShotWhen::After => n - 1,
            ShotWhen::During => reference,
        };
        let gp = Pyramid::new(g);
        let (hg, cc) = align_ground_frame(&pyramids, reference, &gp, &sky_ref, &ground_fits, near);
        if cc.is_nan() {
            return Err(format!("could not align the ground frame to {}", ids[reference]));
        }
        let (cx, cy) = (w as f64 / 2.0, h as f64 * 0.75);
        let (px, py) = apply(&hg, cx, cy);
        log(format!(
            "  ground frame: shift {:5.1}px  (ecc {cc:.3}){}",
            (px - cx).hypot(py - cy),
            if cc < 0.9 { "  <- doubtful alignment, check the horizon" } else { "" }
        ));
        let cov = warp_linear(&Plane::filled(w, h, 1f32), &hg, w, h);
        let planes: Vec<f32> = (0..3)
            .flat_map(|c| {
                warp_perspective_lanczos4(&Plane::from_vec(w, h, g.plane(c).to_vec()), &hg, w, h).data
            })
            .collect();
        gwarped = Some((Image::from_planar(w, h, 3, planes), cov));
        ground_frame_ecc = Some(cc);
    }
    drop(gframe);
    drop(pyramids);

    // stage 6
    let gh: Vec<_> = ground_fits.iter().map(|g| g.h).collect();
    let sky_masks = frame_sky_masks(&sky_ref, &gh, reference);
    log("Detecting stars...".into());
    let al = sky_alignment(&frames, reference, &sky_masks, log)?;
    let warps: Vec<_> = al.fits.into_iter().map(|f| f.map(|f| f.warp)).collect();

    // stage 7
    log("Warping sky and ground...".into());
    let mut stacks = build_stacks(frames, &sky_masks, &warps, &gh, opts.edge, opts.scratch.as_deref())
        .map_err(|e| {
            let dir = opts.scratch.as_deref().map_or("memory".into(), |d| d.display().to_string());
            format!("cannot create the stacks' scratch files in {dir}: {e}")
        })?;

    // stage 8
    let sel = select_ground_frames(&mut stacks, &sky_ref, opts.ground_tol);
    let line: Vec<String> = sel
        .excess
        .iter()
        .zip(&sel.used)
        .zip(ids)
        .map(|((e, u), id)| format!("{}{} {:.0}%", short(id), if *u { "*" } else { "" }, e * 100.0))
        .collect();
    log(format!("Ground light excess: {}   (* = used for ground)", line.join("  ")));

    // stage 9
    if opts.level_scale > 0.0 {
        log(format!("Matching sky backgrounds to the per-pixel median (scale {}px)...", opts.level_scale));
        level_match(&mut stacks.sky, reference, opts.level_scale, log);
    }

    // stage 10
    log("Combining sky and ground...".into());
    let c = combine(&stacks, reference, opts.kappa, opts.keep_streaks, log);
    drop(stacks);
    let (mut sky_img, count, coverage, mut ground_img) = (c.sky, c.count, c.coverage, c.ground);

    // stage 11, replacement part
    if let Some((gf, cov)) = gwarped {
        if let Some(ratio) = apply_ground_frame(&mut ground_img, &gf, &cov, &sky_ref) {
            log(format!(
                "  ground frame brightness vs the stacked ground: x{ratio:.2} ({:+.2} EV); not adjusted",
                ratio.max(1e-9).log2()
            ));
        }
        log("Ground: taken from the ground frame".into());
    }

    // background matching can leave tiny negative values at the mask edge
    for v in sky_img.data.iter_mut().chain(ground_img.data.iter_mut()) {
        *v = v.max(0.0);
    }

    // stages 12-13 (the stage 10 stacks are kept only when asked for: each is 4 bytes per sample)
    let stacked_sky = opts.keep_stacked.then(|| sky_img.clone());
    let (alpha, sky_layer, ground_layer) = match opts.hard_mask {
        Some(feather) => {
            let a = sky_ref.to_f32();
            let a = if feather > 0.0 { gaussian(&a, feather) } else { a };
            let g = ground_img.clone();
            (a, sky_img, g)
        }
        None => {
            let a = soft_matte(&ground_img, &sky_ref, &MatteParams::default());
            let partly = a.data.iter().filter(|&&v| v > 0.02 && v < 0.98).count();
            log(format!(
                "Soft matte: {:.2}% of pixels partly sky (skyline edges, gaps in the canopy)",
                partly as f64 / a.len() as f64 * 100.0
            ));
            log("Splitting sky and ground layers...".into());
            let (s, g) = decompose_layers(sky_img, &ground_img, &coverage, &a, log);
            (a, s, g)
        }
    };
    let stacked_ground = opts.keep_stacked.then_some(ground_img);
    log("Compositing...".into());
    let result = composite(&sky_layer, &ground_layer, &alpha);

    let mut in_sky: Vec<f32> =
        (0..count.len()).filter(|&i| sky_ref.data[i] && count.data[i] > 0.0).map(|i| count.data[i]).collect();
    if !in_sky.is_empty() {
        let med = crate::filters::median_inplace(&mut in_sky.clone());
        let p1 = crate::filters::percentile_inplace(&mut in_sky, 1.0);
        log(format!("Sky frames per pixel: median {med:.0}, min near horizon {p1:.0} (of {n})"));
    }
    Ok(Output {
        result,
        sky: sky_layer,
        ground: ground_layer,
        alpha,
        count,
        stacked_sky,
        stacked_ground,
        reference,
        sky_ref,
        ground_fits,
        ground_frame_ecc,
    })
}

fn short(id: &str) -> String {
    let d = id.split(|c: char| !c.is_ascii_digit()).rfind(|s| !s.is_empty()).unwrap_or(id);
    d.chars().skip(d.chars().count().saturating_sub(3)).collect()
}
