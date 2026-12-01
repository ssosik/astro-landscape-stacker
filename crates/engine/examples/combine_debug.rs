//! Stages 8-10 parity on identical inputs: load the stage 7 stacks dumped by
//! `scripts/parity/combine_dump.py`, run ground selection, level matching and the clipped mean,
//! and compare with the Python results dumped from the same run.
//!   cargo run --release -p engine --example combine_debug -- DUMP_DIR

use std::path::Path;

use engine::combine::{combine, level_match, select_ground_frames};
use engine::stack::{HalfImage, Layer, Stacks};
use engine::stats::diff_stats;
use engine::{Image, Mask, Plane};
use half::f16;

fn main() {
    let d = std::env::args().nth(1).expect("dump dir");
    let d = Path::new(&d);
    let dims: Vec<usize> = std::fs::read_to_string(d.join("dims.txt"))
        .unwrap()
        .split_whitespace()
        .map(|v| v.parse().unwrap())
        .collect();
    let (n, h, w, reference) = (dims[0], dims[1], dims[2], dims[3]);
    let px = w * h;
    let layers = |img: &str, wt: &str| -> Vec<Layer> {
        let raw = std::fs::read(d.join(img)).unwrap();
        let vals: Vec<f16> = raw.as_chunks::<2>().0.iter().map(|c| f16::from_le_bytes(*c)).collect();
        let wts = std::fs::read(d.join(wt)).unwrap();
        (0..n)
            .map(|k| {
                let fr = &vals[k * px * 3..(k + 1) * px * 3];
                let mut data = Vec::with_capacity(px * 3);
                for c in 0..3 {
                    data.extend((0..px).map(|i| fr[i * 3 + c]));
                }
                Layer {
                    image: HalfImage { width: w, height: h, data: data.into() },
                    weight: (&Mask::from_vec(
                        w,
                        h,
                        wts[k * px..(k + 1) * px].iter().map(|&v| v != 0).collect(),
                    ))
                        .into(),
                }
            })
            .collect()
    };
    let mut stacks = Stacks {
        sky: layers("sky_stack.f16", "sky_w.u8"),
        ground: layers("ground_stack.f16", "ground_w.u8"),
    };
    let sky_ref =
        Mask::from_vec(w, h, std::fs::read(d.join("sky_ref.u8")).unwrap().iter().map(|&v| v != 0).collect());
    println!("{n} frames {w}x{h}, reference {reference}");

    let t = std::time::Instant::now();
    let sel = select_ground_frames(&mut stacks, &sky_ref, 0.20);
    let line: Vec<String> = sel
        .excess
        .iter()
        .zip(&sel.used)
        .enumerate()
        .map(|(i, (e, u))| format!("{i}{} {:.0}%", if *u { "*" } else { "" }, e * 100.0))
        .collect();
    println!(
        "Ground light excess: {}   (* = used for ground)  [{:.2}s]",
        line.join("  "),
        t.elapsed().as_secs_f32()
    );
    let t = std::time::Instant::now();
    level_match(&mut stacks.sky, reference, 32.0, &mut |l| println!("{l}"));
    println!("level matching {:.2}s", t.elapsed().as_secs_f32());
    let t = std::time::Instant::now();
    let c = combine(&stacks, reference, 3.0, None, &mut |l| println!("{l}"));
    println!("combine {:.2}s", t.elapsed().as_secs_f32());

    let read_f32 = |name: &str| -> Vec<f32> {
        std::fs::read(d.join(name))
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    };
    let img = |name: &str| Image::from_interleaved(w, h, 3, &read_f32(name), |v| v);
    let count = Plane::from_vec(w, h, read_f32("count.f32"));
    let cdiff = c.count.zip_map(&count, |a, b| a != b).count();
    println!("count: differs at {cdiff} px ({:.4}%)", cdiff as f64 / px as f64 * 100.0);
    for (name, mine, theirs) in
        [("sky", &c.sky, img("sky_img.f32")), ("ground", &c.ground, img("ground_img.f32"))]
    {
        let s = diff_stats(mine, &theirs, None, 1e-3);
        println!(
            "{name}: |diff| median {:.2e}  p99 {:.2e}  max {:.2e}  mean {:.2e};  > 1e-3: {:.4}% of samples",
            s.median,
            s.p99,
            s.max,
            s.mean,
            s.frac_over * 100.0
        );
    }
    println!(
        "Python log:\n{}",
        std::fs::read_to_string(d.join("log.txt"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("excess") || l.contains("background differs"))
            .collect::<Vec<_>>()
            .join("\n")
    );
}
