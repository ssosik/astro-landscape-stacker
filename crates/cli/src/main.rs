//! `astro-stack`: the engine without the UI. Used for parity tests against the Python
//! prototype, scripting, and when a browser isn't needed.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use engine::stats::diff_stats;
use imageio::{Encoding16, ReadAs};

#[derive(Parser)]
#[command(name = "astro-stack", version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Decode a raw or DNG to a TIFF in linear sRGB primaries (as the Python stacker loads it).
    Decode {
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Sample encoding of the output.
        #[arg(long, value_enum, default_value_t = OutEncoding::Linear16)]
        encoding: OutEncoding,
    },
    /// Compare two images in linear light and print difference statistics.
    ///
    /// Exits with status 1 if `--max-p99` or `--max-median` is exceeded.
    Compare {
        a: PathBuf,
        b: PathBuf,
        /// Treat integer TIFF samples as linear code values instead of decoding them through
        /// the ICC profile / sRGB (use for rawpy `gamma=(1, 1)` output).
        #[arg(long)]
        linear: bool,
        /// Fail if the 99th-percentile absolute difference exceeds this (full scale = 1).
        #[arg(long)]
        max_p99: Option<f32>,
        /// Fail if the median absolute difference exceeds this.
        #[arg(long)]
        max_median: Option<f32>,
        /// Threshold for the "share of samples over" statistic.
        #[arg(long, default_value_t = 0.01)]
        threshold: f32,
    },
    /// List the frames a stack would use (stage 1), pairing raws with their exports.
    Discover {
        /// Batch folder(s), raw files, or TIFFs to stack as-is.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
    },
    /// Load a batch and run hot-pixel detection (stage 3); print the count and the repaired
    /// pixel indices (y * width + x). For parity checks against scripts/parity/hotpix.py.
    Hotpix {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
        /// Threshold in robust sigmas.
        #[arg(long, default_value_t = 8.0)]
        k: f32,
    },
    /// Automatic sky mask of the reference frame (stage 4). Loads and hot-pixel-repairs the
    /// batch and uses the middle frame, or uses `--frame` as is.
    Skymask {
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
        /// Use this single (already repaired) frame instead of a batch.
        #[arg(long, conflicts_with = "inputs")]
        frame: Option<PathBuf>,
        /// Folder for sky.tif and the intermediate masks (coarse, dark, holes).
        #[arg(short, long)]
        out_dir: PathBuf,
    },
    /// Ground registration (stage 5): align every frame's horizon to the reference frame's,
    /// and print each frame's shift, ECC score and homography.
    Ground {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
    },
    /// Sky alignment (stage 6): detect stars in each frame's sky and fit each frame's sky warp
    /// (homography + cubic residual) to the reference. Runs stages 1-5 first.
    Stars {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
    },
    /// Warp every frame into the sky and ground stacks (stage 7) after stages 1-6, and report
    /// each frame's weight coverage. `--dump DIR` writes each frame's layers as 16-bit TIFFs
    /// (sRGB-encoded, for viewing) and weights as masks.
    Warp {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
        /// Pixels a frame's own ground is grown before its sky is used.
        #[arg(long, default_value_t = 6)]
        edge: usize,
        #[arg(long)]
        dump: Option<PathBuf>,
    },
    /// Stack a batch: a star-aligned sky and a separately aligned ground, joined with a soft
    /// matte. Writes OUT.tif (16-bit, encoded like the input exports, or sRGB) and
    /// OUT-preview.jpg; with --parts also the sky and ground layers, -mask.png (16-bit sky
    /// fraction) and -skycount.png.
    Stack {
        /// Batch folder(s), raw files, or TIFF exports to stack as they are.
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
        /// Output TIFF (default: <folder>/<first>-mwstack.tif, -mwstack-export.tif from exports).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Replace existing output files.
        #[arg(long)]
        overwrite: bool,
        /// Sky mask image (white = sky) to use instead of the automatic one.
        #[arg(long)]
        mask: Option<PathBuf>,
        /// Reference frame (file name or stem); default: the middle frame.
        #[arg(long = "ref")]
        reference: Option<String>,
        /// Rejection threshold in robust sigmas.
        #[arg(long, default_value_t = 3.0)]
        kappa: f32,
        /// Use frames whose ground is at most this much brighter than the darkest; raise to e.g.
        /// 10 to use every frame.
        #[arg(long, default_value_t = 0.20)]
        ground_tol: f64,
        /// Px a frame's own ground is grown before its sky is used.
        #[arg(long, default_value_t = 6)]
        edge: usize,
        /// Composite with the binary sky mask (+ --feather) instead of the soft matte.
        #[arg(long)]
        hard_mask: bool,
        /// Edge feather with --hard-mask, px.
        #[arg(long, default_value_t = 1.5)]
        feather: f64,
        /// Keep satellite, plane and meteor trails (lighten them back in) instead of removing them.
        #[arg(long)]
        keep_streaks: bool,
        /// Shortest trail kept by --keep-streaks, px.
        #[arg(long, default_value_t = 150.0)]
        streak_min_len: f64,
        /// Match each frame's sky background to the per-pixel median at this scale, px (0 = off).
        #[arg(long, default_value_t = 32.0)]
        level_scale: f64,
        /// Take the ground from this one frame (e.g. an untracked exposure with a sharp horizon),
        /// aligned on the horizon to the reference frame. Process it like the stacked frames.
        #[arg(long)]
        ground_frame: Option<PathBuf>,
        /// Write linear instead of tone-encoded TIFFs.
        #[arg(long)]
        linear: bool,
        /// Also write the sky and ground layers, the mask and the sky frame count.
        #[arg(long)]
        parts: bool,
        /// Also write the stage 10 stacks (sky.tif, ground.tif, 32-bit float) into this folder,
        /// for parity checks (scripts/parity/compare_stack.py).
        #[arg(long)]
        stage10: Option<PathBuf>,
        /// Keep the decoded frames and the stacks in memory-mapped temp files in this folder
        /// instead of in memory: the same results, but the OS can page them out, so batches
        /// larger than RAM work. Default: $ASTRO_SCRATCH if set and not empty, else in memory.
        /// Needs room for about 16 bytes per pixel per frame on a local disk.
        #[arg(long)]
        scratch: Option<PathBuf>,
    },
    /// M1 parity check (PLAN.md "Testing"): compare a `stack --parts` result with a reference
    /// set. Matte: mean |diff| and share of pixels off by > 0.1; composite and layers: median and
    /// 99th-percentile |diff| in linear light over the sky and over the ground (reference matte
    /// > 0.5 / < 0.5). Exits 1 if a bar is missed.
    Parity {
        /// Prefix of the result, e.g. out/A7400472_corrected-mwstack
        result: String,
        /// Prefix of the reference, e.g. testdata/batch03b/reference/A7400472_stacked
        reference: String,
        #[arg(long, default_value_t = 1e-3)]
        max_matte_mean: f64,
        /// Largest share (%) of matte pixels off by more than 0.1.
        #[arg(long, default_value_t = 0.01)]
        max_matte_share: f64,
        #[arg(long, default_value_t = 2e-3)]
        max_p99_sky: f32,
        #[arg(long, default_value_t = 2e-3)]
        max_p99_ground: f32,
    },
    /// Compare two masks (8-bit TIFFs, white = set) and print where they differ.
    MaskDiff { a: PathBuf, b: PathBuf },
}

#[derive(clap::Args)]
struct DiscoverArgs {
    /// auto: use TIFF/DNG exports when every frame has one, else raws.
    #[arg(long, value_enum, default_value_t = SourceArg::Auto)]
    source: SourceArg,
    /// Extra folder to look for exports in (exports/ next to the raws is automatic).
    #[arg(long = "exports")]
    export_dirs: Vec<PathBuf>,
    /// Regex after the raw stem that marks an export.
    #[arg(long, default_value = imageio::discover::DEFAULT_EXPORT_SUFFIX)]
    export_suffix: String,
}

impl DiscoverArgs {
    fn run(&self, inputs: &[PathBuf]) -> Result<imageio::discover::Discovery> {
        use imageio::discover::{DiscoverOptions, Source};
        let opts = DiscoverOptions {
            export_dirs: self.export_dirs.clone(),
            suffix_re: self.export_suffix.clone(),
            source: match self.source {
                SourceArg::Auto => Source::Auto,
                SourceArg::Raw => Source::Raw,
                SourceArg::Export => Source::Export,
            },
        };
        let d = imageio::discover::discover(inputs, &opts)?;
        for n in &d.notes {
            eprintln!("{n}");
        }
        Ok(d)
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum SourceArg {
    Auto,
    Raw,
    Export,
}

#[derive(Clone, Copy, ValueEnum)]
enum OutEncoding {
    /// 16-bit linear code values, no profile (matches rawpy `gamma=(1, 1)`).
    Linear16,
    /// 16-bit sRGB-encoded, for viewing.
    Srgb16,
    /// 32-bit float, linear.
    Float32,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    match cli.cmd {
        Cmd::Decode { input, output, encoding } => {
            let t = Instant::now();
            let (img, info) = imageio::decode_raw(&input)?;
            eprintln!(
                "{} {}: {}x{}, WB {:.4?}, orientation {}, decoded in {:.2}s",
                info.make,
                info.model,
                img.width,
                img.height,
                info.wb,
                info.orientation,
                t.elapsed().as_secs_f32()
            );
            match encoding {
                OutEncoding::Linear16 => imageio::write_tiff16(&output, &img, Encoding16::Linear, None)?,
                OutEncoding::Srgb16 => imageio::write_tiff16(&output, &img, Encoding16::Srgb, None)?,
                OutEncoding::Float32 => imageio::write_tiff_f32(&output, &img)?,
            }
            eprintln!("wrote {} in {:.2}s total", output.display(), t.elapsed().as_secs_f32());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Discover { inputs, disc } => {
            let d = disc.run(&inputs)?;
            println!("{} frames from {:?}", d.frames.len(), d.kind);
            for f in &d.frames {
                println!("{}\t{}", f.id, f.path.display());
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Hotpix { inputs, disc, k } => {
            let d = disc.run(&inputs)?;
            let t = Instant::now();
            let mut frames = load_frames(&d)?;
            eprintln!("loaded {} frames in {:.1}s", frames.len(), t.elapsed().as_secs_f32());
            let t = Instant::now();
            let r = engine::hotpix::fix_hot_pixels(&mut frames, k);
            eprintln!("hot-pixel pass in {:.2}s", t.elapsed().as_secs_f32());
            println!("frames {} kind {:?}", frames.len(), d.kind);
            println!("noise {:.8} threshold {:.8}", r.noise, r.threshold);
            println!("hot {}", r.pixels.len());
            for i in r.pixels {
                println!("{i}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Skymask { inputs, disc, frame, out_dir } => {
            let t = Instant::now();
            let img = match frame {
                Some(f) => imageio::load_image(&f, ReadAs::Profile)?,
                None => {
                    let d = disc.run(&inputs)?;
                    let mut frames = load_frames(&d)?;
                    engine::hotpix::fix_hot_pixels(&mut frames, 8.0);
                    let r = frames.len() / 2;
                    eprintln!("reference frame {}", d.frames[r].id);
                    frames.swap_remove(r)
                }
            };
            eprintln!("loaded in {:.1}s", t.elapsed().as_secs_f32());
            let t = Instant::now();
            let m = engine::mask::auto_sky_mask(&img);
            eprintln!(
                "sky mask in {:.2}s (otsu {}, threshold {:.6})",
                t.elapsed().as_secs_f32(),
                m.otsu,
                m.threshold
            );
            std::fs::create_dir_all(&out_dir)?;
            for (name, mask) in
                [("sky", &m.sky), ("coarse", &m.coarse), ("dark", &m.dark), ("holes", &m.holes)]
            {
                imageio::write_mask(&out_dir.join(format!("{name}.tif")), mask)?;
            }
            let pct = |m: &engine::Mask| m.count() as f64 / m.len() as f64 * 100.0;
            println!("sky {:.3}%  coarse {:.3}%", pct(&m.sky), pct(&m.coarse));
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ground { inputs, disc } => {
            let d = disc.run(&inputs)?;
            let p = prepare(&d)?;
            for (j, f) in p.ground.iter().enumerate() {
                let cc = if j == p.reference { "ref".to_string() } else { format!("{:.3}", f.cc) };
                println!("{j:2} shift {:7.3} ecc {cc} H {}", f.shift, fmt_h(&f.h));
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Stars { inputs, disc } => {
            let d = disc.run(&inputs)?;
            let p = prepare(&d)?;
            let gh: Vec<_> = p.ground.iter().map(|g| g.h).collect();
            let sky_masks = engine::stack::frame_sky_masks(&p.sky, &gh, p.reference);
            let t = Instant::now();
            let engine::stars::SkyAlignment { stars, fits } =
                engine::stars::sky_alignment(&p.frames, p.reference, &sky_masks, &mut |l| eprintln!("{l}"))
                    .map_err(anyhow::Error::msg)?;
            eprintln!("stars stage {:.1}s", t.elapsed().as_secs_f32());
            for (i, f) in fits.iter().enumerate() {
                match f {
                    None => println!("{i:2} stars {} ref", stars[i].len()),
                    Some(f) => {
                        let wp = &f.warp;
                        let coefs: Vec<String> =
                            wp.cx.iter().chain(&wp.cy).map(|v| format!("{v:.9e}")).collect();
                        println!(
                            "{i:2} stars {} kept {} rms {:.4} shift {:.3} W {} {}",
                            stars[i].len(),
                            f.n_stars,
                            f.rms,
                            f.shift,
                            fmt_h(&wp.h),
                            coefs.join(" ")
                        );
                    }
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Warp { inputs, disc, edge, dump } => {
            let d = disc.run(&inputs)?;
            let p = prepare(&d)?;
            let gh: Vec<_> = p.ground.iter().map(|g| g.h).collect();
            let sky_masks = engine::stack::frame_sky_masks(&p.sky, &gh, p.reference);
            let al =
                engine::stars::sky_alignment(&p.frames, p.reference, &sky_masks, &mut |l| eprintln!("{l}"))
                    .map_err(anyhow::Error::msg)?;
            let warps: Vec<_> = al.fits.into_iter().map(|f| f.map(|f| f.warp)).collect();
            let t = Instant::now();
            let stacks = engine::stack::build_stacks(p.frames, &sky_masks, &warps, &gh, edge, None)?;
            eprintln!(
                "warped {} frames in {:.1}s; stacks hold {:.2} GB",
                stacks.len(),
                t.elapsed().as_secs_f32(),
                stacks.bytes() as f64 / 1e9
            );
            for (i, (s, g)) in stacks.sky.iter().zip(&stacks.ground).enumerate() {
                let pct = |m: &engine::stack::BitMask| m.count() as f64 / m.len() as f64 * 100.0;
                println!("{i:2} sky weight {:6.2}%  ground weight {:6.2}%", pct(&s.weight), pct(&g.weight));
            }
            if let Some(dir) = dump {
                std::fs::create_dir_all(&dir)?;
                for (i, (s, g)) in stacks.sky.iter().zip(&stacks.ground).enumerate() {
                    imageio::write_tiff16(
                        &dir.join(format!("{i:02}-sky.tif")),
                        &s.image.to_image(),
                        Encoding16::Srgb,
                        None,
                    )?;
                    imageio::write_tiff16(
                        &dir.join(format!("{i:02}-ground.tif")),
                        &g.image.to_image(),
                        Encoding16::Srgb,
                        None,
                    )?;
                    imageio::write_mask(&dir.join(format!("{i:02}-sky-weight.tif")), &s.weight.to_mask())?;
                    imageio::write_mask(&dir.join(format!("{i:02}-ground-weight.tif")), &g.weight.to_mask())?;
                }
                eprintln!("layers written to {}", dir.display());
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Stack {
            inputs,
            disc,
            output,
            overwrite,
            mask,
            reference,
            kappa,
            ground_tol,
            edge,
            hard_mask,
            feather,
            keep_streaks,
            streak_min_len,
            level_scale,
            ground_frame,
            linear,
            parts,
            stage10,
            scratch,
        } => {
            use imageio::discover::Kind;
            use imageio::out;
            let t0 = Instant::now();
            let d = disc.run(&inputs)?;
            if d.frames.len() < 2 {
                bail!("need at least 2 frames");
            }
            let ids: Vec<String> = d.frames.iter().map(|f| f.id.clone()).collect();
            let base = if inputs[0].is_dir() {
                inputs[0].clone()
            } else {
                d.frames[0].path.parent().map(Path::to_path_buf).unwrap_or_default()
            };
            let suffix = if d.kind == Kind::Export { "-mwstack-export" } else { "-mwstack" };
            let out_path = output.unwrap_or_else(|| base.join(format!("{}{suffix}.tif", ids[0])));
            let with = |s: &str| {
                let stem = out_path.file_stem().unwrap_or_default().to_string_lossy();
                out_path.with_file_name(format!("{stem}{s}"))
            };
            let mut targets = vec![out_path.clone(), with("-preview.jpg")];
            if parts {
                targets.extend(["-sky.tif", "-ground.tif", "-mask.png", "-skycount.png"].map(with));
            }
            let existing: Vec<String> = targets
                .iter()
                .filter(|t| t.exists())
                .map(|t| t.file_name().unwrap_or_default().to_string_lossy().into_owned())
                .collect();
            if !existing.is_empty() && !overwrite {
                bail!("refusing to overwrite {} (use -o NEW.tif or --overwrite)", existing.join(", "));
            }
            if let Some(dir) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)?; // before the long run, not at the end
            }

            let mem = MemWatch::start();
            let log = |m: String| {
                let (now, peak) = mem.take();
                eprintln!("[{:6.1}s {:5.1}/{:5.1} GB] {m}", t0.elapsed().as_secs_f32(), now, peak)
            };
            log(format!(
                "Loading {} frames from {}s: {} .. {}",
                d.frames.len(),
                if d.kind == Kind::Export { "export" } else { "raw" },
                d.frames[0].path.file_name().unwrap_or_default().to_string_lossy(),
                d.frames[d.frames.len() - 1].path.file_name().unwrap_or_default().to_string_lossy()
            ));
            let scratch = scratch
                .or_else(|| std::env::var_os("ASTRO_SCRATCH").filter(|v| !v.is_empty()).map(PathBuf::from));
            if let Some(dir) = &scratch {
                std::fs::create_dir_all(dir)?;
                log(format!("  frames and stacks in memory-mapped scratch files in {}", dir.display()));
            }
            let frames = load_frames_to(&d, scratch.as_deref())?;
            // output encoding: the first export's ICC profile, if any
            let icc = d.frames[0]
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("tif") || e.eq_ignore_ascii_case("tiff"))
                .then(|| imageio::read_tiff(&d.frames[0].path, ReadAs::Profile).ok().and_then(|t| t.icc))
                .flatten();
            let space = out::OutSpace::new(linear, icc);
            let gf = match &ground_frame {
                None => None,
                Some(p) => {
                    if !p.is_file() {
                        bail!("--ground-frame {} not found", p.display());
                    }
                    let img = imageio::load_image(p, ReadAs::Profile)?.into_scratch(scratch.as_deref())?;
                    let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    use engine::pipeline::ShotWhen;
                    let when = if stem < ids[0] {
                        ShotWhen::Before
                    } else if stem > ids[ids.len() - 1] {
                        ShotWhen::After
                    } else {
                        ShotWhen::During
                    };
                    log(format!("  ground frame {}", p.display()));
                    Some((img, when))
                }
            };
            let reference_idx = match &reference {
                None => None,
                Some(r) => {
                    let key = Path::new(r).file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let i = d.frames.iter().position(|f| {
                        f.id == key || f.path.file_stem().is_some_and(|s| s.to_string_lossy() == key)
                    });
                    Some(i.ok_or_else(|| anyhow::anyhow!("--ref {r} is not among the frames"))?)
                }
            };
            let (w, h) = (frames[0].width, frames[0].height);
            let sky_mask = match &mask {
                None => None,
                Some(p) => Some(load_mask(p, w, h)?),
            };
            let opts = engine::pipeline::Options {
                reference: reference_idx,
                sky_mask,
                kappa,
                ground_tol,
                edge,
                level_scale,
                keep_streaks: keep_streaks.then_some(streak_min_len),
                hard_mask: hard_mask.then_some(feather),
                keep_stacked: stage10.is_some(),
                scratch,
            };
            log(format!("  output encoding: {}", space.name()));
            let o = engine::pipeline::run(frames, &ids, gf, &opts, &mut |m| log(m))
                .map_err(anyhow::Error::msg)?;

            out::save_tiff(&out_path, &o.result, &space)?;
            out::save_preview(&with("-preview.jpg"), &o.result, 2400)?;
            if parts {
                out::save_tiff(&with("-sky.tif"), &o.sky, &space)?;
                out::save_tiff(&with("-ground.tif"), &o.ground, &space)?;
                out::save_png16(&with("-mask.png"), &o.alpha)?;
                let n = ids.len() as f32;
                let cnt: Vec<u8> =
                    o.count.data.iter().map(|&v| ((v / n).clamp(0.0, 1.0) * 255.0) as u8).collect();
                out::save_png8(&with("-skycount.png"), w, h, &cnt)?;
            }
            if let Some(dir) = stage10 {
                std::fs::create_dir_all(&dir)?;
                if let (Some(s), Some(g)) = (&o.stacked_sky, &o.stacked_ground) {
                    imageio::write_tiff_f32(&dir.join("sky.tif"), s)?;
                    imageio::write_tiff_f32(&dir.join("ground.tif"), g)?;
                }
            }
            log(format!("Wrote {}", out_path.display()));
            eprintln!("peak resident memory {:.2} GB", mem.overall_peak());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Parity { result, reference, max_matte_mean, max_matte_share, max_p99_sky, max_p99_ground } => {
            let p = |prefix: &str, suffix: &str| PathBuf::from(format!("{prefix}{suffix}"));
            let ma = imageio::out::read_png_gray(&p(&result, "-mask.png"))?;
            let mb = imageio::out::read_png_gray(&p(&reference, "-mask.png"))?;
            if !ma.same_shape(&mb) {
                bail!("matte sizes differ");
            }
            let n = ma.len();
            let d: Vec<f64> = ma.data.iter().zip(&mb.data).map(|(a, b)| (a - b).abs() as f64).collect();
            let mean = d.iter().sum::<f64>() / n as f64;
            let share = d.iter().filter(|&&v| v > 0.1).count() as f64 / n as f64 * 100.0;
            let mut ok = mean < max_matte_mean && share < max_matte_share;
            println!(
                "matte: mean |diff| {mean:.2e}, > 0.1 at {share:.4}% of pixels  (bars < {max_matte_mean:e}, < {max_matte_share}%)"
            );
            let sky = mb.map(|v| v > 0.5);
            for (name, suffix) in
                [("composite", ".tif"), ("sky layer", "-sky.tif"), ("ground layer", "-ground.tif")]
            {
                let ia = imageio::read_tiff(&p(&result, suffix), ReadAs::Profile)?.image;
                let ib = imageio::read_tiff(&p(&reference, suffix), ReadAs::Profile)?.image;
                for (region, m, bar) in
                    [("sky", sky.clone(), max_p99_sky), ("ground", sky.not(), max_p99_ground)]
                {
                    let pick = |img: &engine::Image| {
                        let idx: Vec<usize> = (0..n).filter(|&i| m.data[i]).collect();
                        let data =
                            (0..3).flat_map(|c| idx.iter().map(move |&i| img.data[c * n + i])).collect();
                        engine::Image::from_planar(idx.len(), 1, 3, data)
                    };
                    let st = diff_stats(&pick(&ia), &pick(&ib), None, 1e-3);
                    let check = name == "composite";
                    if check && st.p99 > bar {
                        ok = false;
                    }
                    println!(
                        "{name:12} over the {region:6}: |diff| median {:.2e}  p99 {:.2e}  max {:.2e}{}",
                        st.median,
                        st.p99,
                        st.max,
                        if check { format!("  (bar p99 <= {bar:e})") } else { String::new() }
                    );
                }
            }
            println!("{}", if ok { "PASS" } else { "FAIL" });
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
        Cmd::MaskDiff { a, b } => {
            let (ma, mb) = (imageio::read_mask(&a)?, imageio::read_mask(&b)?);
            if !ma.same_shape(&mb) {
                bail!("sizes differ: {}x{} vs {}x{}", ma.width, ma.height, mb.width, mb.height);
            }
            let (mut only_a, mut only_b) = (0usize, 0usize);
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
            for (i, (&va, &vb)) in ma.data.iter().zip(&mb.data).enumerate() {
                if va != vb {
                    if va {
                        only_a += 1
                    } else {
                        only_b += 1
                    }
                    let (x, y) = (i % ma.width, i / ma.width);
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                }
            }
            let n = ma.len() as f64;
            println!(
                "set: a {:.4}%  b {:.4}%;  differ {} px ({:.4}%): only a {}, only b {}",
                ma.count() as f64 / n * 100.0,
                mb.count() as f64 / n * 100.0,
                only_a + only_b,
                (only_a + only_b) as f64 / n * 100.0,
                only_a,
                only_b
            );
            if only_a + only_b > 0 {
                println!("differences within x {x0}..={x1}, y {y0}..={y1}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Compare { a, b, linear, max_p99, max_median, threshold } => {
            let read_as = if linear { ReadAs::Linear } else { ReadAs::Profile };
            let ia = imageio::load_image(&a, read_as)?;
            let ib = imageio::load_image(&b, read_as)?;
            if (ia.width, ia.height) != (ib.width, ib.height) {
                bail!("sizes differ: {}x{} vs {}x{}", ia.width, ia.height, ib.width, ib.height);
            }
            println!(
                "{:>6} {:>10} {:>10} {:>10} {:>10} {:>10}",
                "",
                "median",
                "p99",
                "max",
                "mean",
                format!(">{threshold}")
            );
            let all = diff_stats(&ia, &ib, None, threshold);
            for (name, s) in [("R", Some(0)), ("G", Some(1)), ("B", Some(2))]
                .into_iter()
                .map(|(n, c)| (n, diff_stats(&ia, &ib, c, threshold)))
                .chain([("all", all.clone())])
            {
                println!(
                    "{name:>6} {:>10.6} {:>10.6} {:>10.6} {:>10.6} {:>9.4}%",
                    s.median,
                    s.p99,
                    s.max,
                    s.mean,
                    s.frac_over * 100.0
                );
            }
            let mut ok = true;
            if let Some(lim) = max_p99.filter(|&l| all.p99 > l) {
                println!("FAIL: p99 {} > {lim}", all.p99);
                ok = false;
            }
            if let Some(lim) = max_median.filter(|&l| all.median > l) {
                println!("FAIL: median {} > {lim}", all.median);
                ok = false;
            }
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE })
        }
    }
}

/// Decode every discovered frame in parallel, checking they share one size.
fn load_frames(d: &imageio::discover::Discovery) -> Result<Vec<engine::Image>> {
    load_frames_to(d, None)
}

/// `load_frames`, each frame moved into a memory-mapped temp file in `scratch` (if given) as
/// soon as it is decoded.
fn load_frames_to(d: &imageio::discover::Discovery, scratch: Option<&Path>) -> Result<Vec<engine::Image>> {
    use rayon::prelude::*;
    if d.frames.len() < 2 {
        bail!(
            "need at least 2 frames, found {} (a folder is searched for raws and DNGs; name TIFFs \
             individually)",
            d.frames.len()
        );
    }
    // a few frames at a time: each decode holds the raw data and its developed copy until done
    let mut frames: Vec<engine::Image> = Vec::with_capacity(d.frames.len());
    for group in d.frames.chunks(3) {
        let loaded: Vec<engine::Image> = group
            .par_iter()
            .map(|f| Ok(imageio::load_image(&f.path, ReadAs::Profile)?.into_scratch(scratch)?))
            .collect::<Result<_>>()?;
        frames.extend(loaded);
    }
    if let Some(first) = frames.first() {
        for (f, img) in d.frames.iter().zip(&frames) {
            if (img.width, img.height) != (first.width, first.height) {
                bail!(
                    "{} is {}x{}, the first frame is {}x{}",
                    f.id,
                    img.width,
                    img.height,
                    first.width,
                    first.height
                );
            }
        }
    }
    Ok(frames)
}

/// Stages 1-5 of a batch: frames (hot pixels repaired), reference index, sky mask of the
/// reference, ground fits.
struct Prepared {
    frames: Vec<engine::Image>,
    reference: usize,
    sky: engine::Mask,
    ground: Vec<engine::ground::GroundFit>,
}

fn prepare(d: &imageio::discover::Discovery) -> Result<Prepared> {
    use rayon::prelude::*;
    let t = Instant::now();
    let mut frames = load_frames(d)?;
    engine::hotpix::fix_hot_pixels(&mut frames, 8.0);
    let reference = frames.len() / 2;
    let sky = engine::mask::auto_sky_mask(&frames[reference]).sky;
    eprintln!(
        "loaded, repaired and masked in {:.1}s; reference {}",
        t.elapsed().as_secs_f32(),
        d.frames[reference].id
    );
    let t = Instant::now();
    let pyramids: Vec<_> = frames.par_iter().map(engine::ground::Pyramid::new).collect();
    let ground = engine::ground::ground_homographies(&pyramids, reference, &sky, &mut |l| eprintln!("{l}"));
    eprintln!("ground registration {:.1}s", t.elapsed().as_secs_f32());
    Ok(Prepared { frames, reference, sky, ground })
}

/// A homography normalised to h22 = 1, 9 values with 7 significant digits.
fn fmt_h(h: &engine::linalg::Mat3) -> String {
    h.iter().flatten().map(|v| format!("{:.7e}", v / h[2][2])).collect::<Vec<_>>().join(" ")
}

/// A sky mask image (white = sky), as the Python `load_mask` reads it: the alpha channel if it
/// varies, else the mean of the colour channels; normalised to its maximum, resized (linear)
/// to the frame size if needed, and thresholded at 0.5.
fn load_mask(path: &Path, w: usize, h: usize) -> Result<engine::Mask> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let grey: engine::Plane<f32> = if ext == "png" {
        imageio::out::read_png_gray(path)?
    } else {
        let t = imageio::read_tiff(path, ReadAs::Linear)?;
        let n = t.image.pixels();
        engine::Plane::from_vec(
            t.image.width,
            t.image.height,
            (0..n).map(|i| (t.image.data[i] + t.image.data[n + i] + t.image.data[2 * n + i]) / 3.0).collect(),
        )
    };
    let max = grey.data.iter().copied().fold(0f32, f32::max).max(1e-12);
    let grey = grey.map(|v| v / max);
    let grey = if (grey.width, grey.height) != (w, h) { engine::resize::linear(&grey, w, h) } else { grey };
    Ok(grey.map(|v| v > 0.5))
}

/// Samples resident memory every 20 ms: the current value and the peaks since the last `take`
/// and overall, in GB. For the log lines of `stack`.
struct MemWatch {
    since: std::sync::Arc<std::sync::atomic::AtomicU64>,
    overall: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl MemWatch {
    fn rss() -> u64 {
        memory_stats::memory_stats().map_or(0, |m| m.physical_mem as u64)
    }

    fn start() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        let since = std::sync::Arc::new(AtomicU64::new(Self::rss()));
        let overall = std::sync::Arc::new(AtomicU64::new(Self::rss()));
        let (s, o) = (since.clone(), overall.clone());
        std::thread::spawn(move || {
            loop {
                let r = Self::rss();
                s.fetch_max(r, Ordering::Relaxed);
                o.fetch_max(r, Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        Self { since, overall }
    }

    /// (current, peak since the last call) in GB.
    fn take(&self) -> (f64, f64) {
        let now = Self::rss();
        let peak = self.since.swap(now, std::sync::atomic::Ordering::Relaxed).max(now);
        (now as f64 / 1e9, peak as f64 / 1e9)
    }

    fn overall_peak(&self) -> f64 {
        self.overall.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1e9
    }
}
