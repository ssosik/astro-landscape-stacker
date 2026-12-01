//! Stage 7 parity on identical inputs: read the dump written by
//! `scripts/parity/stack_dump.py`, run `engine::stack::warp_frame` on the same frame, warps and
//! mask, and compare with the Python layers and weights.
//!   cargo run --release -p engine --example stack_debug -- DUMP_DIR

use std::path::Path;

use engine::stack::warp_frame;
use engine::stars::SkyWarp;
use engine::{Image, Mask};
use half::f16;

fn main() {
    let d = std::env::args().nth(1).expect("dump dir");
    let d = Path::new(&d);
    let params = std::fs::read_to_string(d.join("params.txt")).unwrap();
    let lines: Vec<Vec<f64>> =
        params.lines().map(|l| l.split_whitespace().map(|v| v.parse().unwrap()).collect()).collect();
    let (w, h) = (lines[0][0] as usize, lines[0][1] as usize);
    let m3 = |v: &[f64]| -> engine::linalg::Mat3 {
        std::array::from_fn(|i| std::array::from_fn(|j| v[i * 3 + j]))
    };
    let mut wp = SkyWarp::new(m3(&lines[1]), w, h);
    wp.cx.copy_from_slice(&lines[2]);
    wp.cy.copy_from_slice(&lines[3]);
    let gh = m3(&lines[4]);

    let raw = std::fs::read(d.join("frame.f32")).unwrap();
    let inter: Vec<f32> = raw.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    let frame = Image::from_interleaved(w, h, 3, &inter, |v| v);
    let mask = |name: &str| {
        Mask::from_vec(w, h, std::fs::read(d.join(name)).unwrap().iter().map(|&v| v != 0).collect())
    };
    let half = |name: &str| -> Vec<f16> {
        std::fs::read(d.join(name))
            .unwrap()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| f16::from_le_bytes(*c))
            .collect()
    };

    let t = std::time::Instant::now();
    let out = warp_frame(&frame, &mask("skymask.u8"), Some(&wp), &gh, 6, None).unwrap();
    println!("warp_frame {:.2}s", t.elapsed().as_secs_f32());

    for (name, layer, img_file, w_file) in
        [("sky", &out.sky, "sky.f16", "sky_w.u8"), ("ground", &out.ground, "ground.f16", "ground_w.u8")]
    {
        let py = half(img_file); // interleaved HxWx3
        let n = w * h;
        let (mut exact, mut max_d, mut over) = (0usize, 0f32, 0usize);
        for i in 0..n {
            for c in 0..3 {
                let a = layer.image.plane(c)[i];
                let b = py[i * 3 + c];
                if a == b {
                    exact += 1;
                }
                let dd = (a.to_f32() - b.to_f32()).abs();
                max_d = max_d.max(dd);
                if dd > 1e-3 {
                    over += 1;
                }
            }
        }
        let pw = mask(w_file);
        let wdiff = layer.weight.to_mask().zip_map(&pw, |a, b| a != b).count();
        println!(
            "{name}: {:.4}% of samples bit-identical, max |diff| {max_d:e}, {over} samples > 1e-3; weights differ at {wdiff} px (of {} set)",
            exact as f64 / (3 * n) as f64 * 100.0,
            pw.count()
        );
    }
}
