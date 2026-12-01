//! `astro-stack`: the engine without the UI. Used for parity tests against the Python
//! prototype, scripting, and when a browser isn't needed.

use std::path::PathBuf;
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
    /// Stack a batch through stage 10: sky (clipped mean of the star-aligned frames, levels
    /// matched) and ground (clipped mean of the horizon-aligned frames that are not lit by
    /// headlamps). Writes sky.tif and ground.tif (32-bit float, linear) and skycount.tif
    /// (frames per sky pixel, 255 = all) into OUT_DIR.
    Stack {
        #[arg(required = true)]
        inputs: Vec<PathBuf>,
        #[command(flatten)]
        disc: DiscoverArgs,
        #[arg(short, long)]
        out_dir: PathBuf,
        /// Rejection threshold in robust sigmas.
        #[arg(long, default_value_t = 3.0)]
        kappa: f32,
        /// Use frames whose ground is at most this much brighter than the darkest (0.20); raise
        /// to e.g. 10 to use every frame.
        #[arg(long, default_value_t = 0.20)]
        ground_tol: f64,
        /// Pixels a frame's own ground is grown before its sky is used.
        #[arg(long, default_value_t = 6)]
        edge: usize,
        /// Match each frame's sky background to the per-pixel median at this scale, px (0 = off).
        #[arg(long, default_value_t = 32.0)]
        level_scale: f64,
        /// Keep satellite, plane and meteor trails (lighten them back in) instead of removing them.
        #[arg(long)]
        keep_streaks: bool,
        /// Shortest trail kept by --keep-streaks, px.
        #[arg(long, default_value_t = 150.0)]
        streak_min_len: f64,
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
            let stacks = engine::stack::build_stacks(p.frames, &sky_masks, &warps, &gh, edge);
            eprintln!(
                "warped {} frames in {:.1}s; stacks hold {:.2} GB",
                stacks.len(),
                t.elapsed().as_secs_f32(),
                stacks.bytes() as f64 / 1e9
            );
            for (i, (s, g)) in stacks.sky.iter().zip(&stacks.ground).enumerate() {
                let pct = |m: &engine::Mask| m.count() as f64 / m.len() as f64 * 100.0;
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
                    imageio::write_mask(&dir.join(format!("{i:02}-sky-weight.tif")), &s.weight)?;
                    imageio::write_mask(&dir.join(format!("{i:02}-ground-weight.tif")), &g.weight)?;
                }
                eprintln!("layers written to {}", dir.display());
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Stack {
            inputs,
            disc,
            out_dir,
            kappa,
            ground_tol,
            edge,
            level_scale,
            keep_streaks,
            streak_min_len,
        } => {
            let t0 = Instant::now();
            let d = disc.run(&inputs)?;
            std::fs::create_dir_all(&out_dir)?;
            let p = prepare(&d)?;
            let gh: Vec<_> = p.ground.iter().map(|g| g.h).collect();
            let sky_masks = engine::stack::frame_sky_masks(&p.sky, &gh, p.reference);
            let t = Instant::now();
            let al =
                engine::stars::sky_alignment(&p.frames, p.reference, &sky_masks, &mut |l| eprintln!("{l}"))
                    .map_err(anyhow::Error::msg)?;
            eprintln!("sky alignment {:.1}s", t.elapsed().as_secs_f32());
            let warps: Vec<_> = al.fits.into_iter().map(|f| f.map(|f| f.warp)).collect();
            let t = Instant::now();
            let mut stacks = engine::stack::build_stacks(p.frames, &sky_masks, &warps, &gh, edge);
            eprintln!("warped sky and ground {:.1}s", t.elapsed().as_secs_f32());
            let sel = engine::combine::select_ground_frames(&mut stacks, &p.sky, ground_tol);
            let line: Vec<String> = sel
                .excess
                .iter()
                .zip(&sel.used)
                .zip(&d.frames)
                .map(|((e, u), f)| {
                    format!(
                        "{}{} {:.0}%",
                        imageio::discover::short_id(&f.id),
                        if *u { "*" } else { "" },
                        e * 100.0
                    )
                })
                .collect();
            eprintln!("Ground light excess: {}   (* = used for ground)", line.join("  "));
            if level_scale > 0.0 {
                let t = Instant::now();
                eprintln!("Matching sky backgrounds to the per-pixel median (scale {level_scale}px)...");
                engine::combine::level_match(&mut stacks.sky, p.reference, level_scale, &mut |l| {
                    eprintln!("{l}")
                });
                eprintln!("level matching {:.1}s", t.elapsed().as_secs_f32());
            }
            let t = Instant::now();
            let c = engine::combine::combine(
                &stacks,
                p.reference,
                kappa,
                keep_streaks.then_some(streak_min_len),
                &mut |l| eprintln!("{l}"),
            );
            eprintln!("combined {:.1}s", t.elapsed().as_secs_f32());
            let n = stacks.len() as f32;
            drop(stacks);
            imageio::write_tiff_f32(&out_dir.join("sky.tif"), &c.sky)?;
            imageio::write_tiff_f32(&out_dir.join("ground.tif"), &c.ground)?;
            let cnt: Vec<u8> =
                c.count.data.iter().map(|&v| ((v / n).clamp(0.0, 1.0) * 255.0) as u8).collect();
            imageio::write_gray8(&out_dir.join("skycount.tif"), c.count.width, c.count.height, &cnt)?;
            eprintln!("wrote {} in {:.1}s total", out_dir.display(), t0.elapsed().as_secs_f32());
            Ok(ExitCode::SUCCESS)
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
    use rayon::prelude::*;
    if d.frames.len() < 2 {
        bail!(
            "need at least 2 frames, found {} (a folder is searched for raws and DNGs; name TIFFs \
             individually)",
            d.frames.len()
        );
    }
    let frames: Vec<engine::Image> =
        d.frames.par_iter().map(|f| imageio::load_image(&f.path, ReadAs::Profile)).collect::<Result<_>>()?;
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
