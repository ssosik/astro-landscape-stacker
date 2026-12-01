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
