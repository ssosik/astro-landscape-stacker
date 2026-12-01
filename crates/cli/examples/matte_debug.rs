//! Stages 12-13 parity on identical inputs: take the Python stage 10 results dumped by
//! `scripts/parity/combine_dump.py` (sky_img, ground_img, count, sky_ref), run the soft matte
//! and layer split, and compare with the Python reference outputs (`-mask.png`, `-sky.tif`,
//! `-ground.tif`, the composite).
//!   cargo run --release -p cli --example matte_debug -- DUMP_DIR REFERENCE_PREFIX
//! e.g. REFERENCE_PREFIX = testdata/batch03b/reference/A7400472_stacked

use std::path::{Path, PathBuf};

use engine::stats::diff_stats;
use engine::{Image, Mask, Plane};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let d = Path::new(&a[1]);
    let prefix = &a[2];
    let dims: Vec<usize> = std::fs::read_to_string(d.join("dims.txt"))
        .unwrap()
        .split_whitespace()
        .map(|v| v.parse().unwrap())
        .collect();
    let (h, w) = (dims[1], dims[2]);
    let read_f32 = |name: &str| -> Vec<f32> {
        std::fs::read(d.join(name))
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect()
    };
    let mut sky_img = Image::from_interleaved(w, h, 3, &read_f32("sky_img.f32"), |v| v);
    let mut ground_img = Image::from_interleaved(w, h, 3, &read_f32("ground_img.f32"), |v| v);
    let count = Plane::from_vec(w, h, read_f32("count.f32"));
    let sky =
        Mask::from_vec(w, h, std::fs::read(d.join("sky_ref.u8")).unwrap().iter().map(|&v| v != 0).collect());
    for v in sky_img.data.iter_mut().chain(ground_img.data.iter_mut()) {
        *v = v.max(0.0);
    }

    let t = std::time::Instant::now();
    let alpha = engine::matte::soft_matte(&ground_img, &sky, &engine::matte::MatteParams::default());
    let partly = alpha.data.iter().filter(|&&v| v > 0.02 && v < 0.98).count();
    println!(
        "soft matte {:.1}s: {:.2}% of pixels partly sky",
        t.elapsed().as_secs_f32(),
        partly as f64 / alpha.len() as f64 * 100.0
    );
    let t = std::time::Instant::now();
    let (s, g) =
        engine::layers::decompose_layers(sky_img, &ground_img, &count, &alpha, &mut |l| println!("{l}"));
    println!("layers {:.1}s", t.elapsed().as_secs_f32());
    let comp = engine::layers::composite(&s, &g, &alpha);

    let pm = imageio::out::read_png_gray(&PathBuf::from(format!("{prefix}-mask.png"))).unwrap();
    let alpha16 = alpha.map(|v| ((v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16) as f32 / 65535.0);
    let da: Vec<f32> = alpha16.data.iter().zip(&pm.data).map(|(x, y)| (x - y).abs()).collect();
    let over = da.iter().filter(|&&v| v > 0.1).count();
    println!(
        "alpha: mean |diff| {:.2e}, max {:.2e}, > 0.1 at {:.4}% of pixels (Python-vs-Python bar: < 1e-3 and < 0.01%)",
        da.iter().map(|&v| v as f64).sum::<f64>() / da.len() as f64,
        da.iter().copied().fold(0f32, f32::max),
        over as f64 / da.len() as f64 * 100.0
    );
    // reference TIFFs are 16-bit sRGB: compare in linear light, and with ours quantised the same way
    let srgb16 = |img: &Image| {
        Image::from_planar(
            img.width,
            img.height,
            3,
            img.data
                .iter()
                .map(|&v| {
                    let e = ((imageio::icc::srgb_encode(v) * 65535.0 + 0.5) as u16) as f64 / 65535.0;
                    imageio::icc::srgb_decode(e) as f32
                })
                .collect(),
        )
    };
    for (name, mine, file) in [
        ("sky layer", &s, format!("{prefix}-sky.tif")),
        ("ground layer", &g, format!("{prefix}-ground.tif")),
        ("composite", &comp, format!("{prefix}.tif")),
    ] {
        let Ok(r) = imageio::read_tiff(Path::new(&file), imageio::ReadAs::Profile) else {
            println!("{name}: no {file}");
            continue;
        };
        let mine = srgb16(mine);
        for (region, m) in [("sky", &sky), ("ground", &sky.not())] {
            let pick = |img: &Image| {
                let idx: Vec<usize> = (0..w * h).filter(|&i| m.data[i]).collect();
                let data = (0..3).flat_map(|c| idx.iter().map(move |&i| img.data[c * w * h + i])).collect();
                Image::from_planar(idx.len(), 1, 3, data)
            };
            let st = diff_stats(&pick(&mine), &pick(&r.image), None, 1e-3);
            println!(
                "{name:12} over the {region:6}: |diff| median {:.2e}  p99 {:.2e}  max {:.2e};  > 1e-3: {:.4}%",
                st.median,
                st.p99,
                st.max,
                st.frac_over * 100.0
            );
        }
    }
}
