//! How well a snapping brush stroke along the treeline matches the stack's soft matte.
//!
//!     cargo run --release --example snap_eval -- <stack dir> [radius] [tolerance] [crop.png]
//!
//! `<stack dir>` holds `guide.rgb` (+ `.json`, the server's brush guide) and `stack-mask.png`.
//! Strokes run along the top of the ground (the first non-sky pixel of each column), their
//! centre line a fraction of the radius into the sky, as someone painting the sky down to the
//! trees would. Each stroke is applied to an empty mask; inside the strokes' footprint the mask
//! is compared with the matte: mean error, error in the soft band (matte 0.05..0.95), sky taken
//! on solid ground (mask > 0.5 where matte < 0.05) and sky missed (mask < 0.5 where matte > 0.95).

use std::path::PathBuf;

use anyhow::{Context, Result};
use engine::edits::{Guide, Stroke, apply};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir =
        PathBuf::from(args.first().context("usage: snap_eval <stack dir> [radius] [tolerance] [crop.png]")?);
    let radius: f32 = args.get(1).map_or(Ok(60.0), |s| s.parse())?;
    let tol: f32 = args.get(2).map_or(Ok(0.10), |s| s.parse())?;
    let matte = imageio::out::read_png_gray(&dir.join("stack-mask.png"))?;
    let (w, h) = (matte.width, matte.height);
    let (gw, gh, rgb) = imageio::tiles::read_guide_rows(&dir.join("guide.rgb"), 0, h)?;
    anyhow::ensure!((gw, gh) == (w, h), "guide {gw}x{gh} vs matte {w}x{h}");
    let guide = Guide { width: w, y0: 0, rgb: &rgb };

    // the top of the ground per column, lightly smoothed
    let top: Vec<f32> =
        (0..w).map(|x| (0..h).find(|&y| matte.data[y * w + x] < 0.5).unwrap_or(h) as f32).collect();
    let smooth: Vec<f32> = (0..w)
        .map(|x| {
            let (a, b) = (x.saturating_sub(15), (x + 16).min(w));
            top[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect();
    // ground with no sky within 4 px: errors there aren't just the edge's placement
    let deep: Vec<bool> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            (-4..=4).all(|dy| {
                (-4..=4).all(|dx| {
                    let (xx, yy) = ((x + dx).clamp(0, w as isize - 1), (y + dy).clamp(0, h as isize - 1));
                    matte.data[yy as usize * w + xx as usize] < 0.05
                })
            })
        })
        .collect();
    // a region already holding the sky down to 1.5 brush radii above the edge
    let prior: Vec<u8> = (0..w * h)
        .map(|i| if matte.data[i] > 0.5 && ((i / w) as f32) < smooth[i % w] - 1.5 * radius { 255 } else { 0 })
        .collect();
    for (label, offset, sample_start, start) in [
        ("empty, centre 0.4 r in the sky", 0.4, false, None),
        ("empty, centre on the edge", 0.0, false, None),
        ("sky above, centre on the edge", 0.0, false, Some(&prior)),
        ("sky above, centre 0.4 r in sky", 0.4, false, Some(&prior)),
    ] {
        let mut mask = start.cloned().unwrap_or_else(|| vec![0u8; w * h]);
        let mut foot = vec![false; w * h];
        let seg = 600usize;
        let mut strokes = 0;
        for x0 in (40..w.saturating_sub(seg + 40)).step_by(seg + 200) {
            let pts: Vec<[f32; 2]> = (x0..x0 + seg)
                .step_by(10)
                .filter(|&x| smooth[x] < h as f32 * 0.95)
                .map(|x| [x as f32 + 0.5, smooth[x] - offset * radius])
                .collect();
            if pts.len() < 10 {
                continue;
            }
            let s =
                Stroke { add: true, radius, snap: true, tolerance: tol, sample_start, points: pts.clone() };
            apply(&mut mask, w, h, &s, Some(&guide));
            for p in &pts {
                let (px, py) = (p[0] as isize, p[1] as isize);
                let r = radius as isize;
                for y in (py - r).max(0)..(py + r + 1).min(h as isize) {
                    for x in (px - r).max(0)..(px + r + 1).min(w as isize) {
                        let (dx, dy) = (x as f32 + 0.5 - p[0], y as f32 + 0.5 - p[1]);
                        if dx * dx + dy * dy <= radius * radius * 0.81 {
                            foot[y as usize * w + x as usize] = true;
                        }
                    }
                }
            }
            strokes += 1;
        }
        let (mut n, mut err, mut nb, mut errb, mut ns, mut fs, mut nt, mut ft) =
            (0f64, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
        let (mut nd, mut fd) = (0f64, 0f64);
        let mut deep_x = [0usize; 10];
        for i in 0..w * h {
            if !foot[i] {
                continue;
            }
            let (m, t) = (mask[i] as f64 / 255.0, matte.data[i] as f64);
            n += 1.0;
            err += (m - t).abs();
            if (0.05..0.95).contains(&t) {
                nb += 1.0;
                errb += (m - t).abs();
            }
            if t < 0.05 {
                nt += 1.0;
                ft += (m > 0.5) as u8 as f64;
            }
            if deep[i] {
                nd += 1.0;
                fd += (m > 0.5) as u8 as f64;
                if m > 0.5 {
                    deep_x[(i % w) * 10 / w] += 1;
                }
            }
            if t > 0.95 {
                ns += 1.0;
                fs += (m < 0.5) as u8 as f64;
            }
        }
        println!(
            "{label:30} {strokes} strokes: error {:.3}, soft band {:.3} ({:.1}% of px), sky on ground {:.2}% (deep {:.2}%), sky missed {:.2}%",
            err / n,
            errb / nb.max(1.0),
            100.0 * nb / n,
            100.0 * ft / nt.max(1.0),
            100.0 * fd / nd.max(1.0),
            100.0 * fs / ns.max(1.0)
        );
        println!("    deep errors by tenth of the width: {deep_x:?}");
        if let (Some(out), true) = (args.get(3), offset == 0.0 && start.is_some()) {
            // a crop around the third stroke: guide | mask | matte
            let (cx, cw, ch) = (40 + 2 * (seg + 200), seg + 100, 360usize);
            let cy = (smooth[cx + seg / 2] as usize).saturating_sub(ch / 2).min(h - ch);
            let mut img = vec![0u8; cw * 3 * ch];
            for y in 0..ch {
                for x in 0..cw {
                    let i = (cy + y) * w + cx + x;
                    let g = (rgb[i * 3] as u16 + rgb[i * 3 + 1] as u16 + rgb[i * 3 + 2] as u16) / 3;
                    img[y * cw * 3 + x] = g as u8;
                    img[y * cw * 3 + cw + x] = mask[i];
                    img[y * cw * 3 + 2 * cw + x] = (matte.data[i] * 255.0) as u8;
                }
            }
            imageio::out::save_png8(&PathBuf::from(out), cw * 3, ch, &img)?;
        }
    }
    Ok(())
}
