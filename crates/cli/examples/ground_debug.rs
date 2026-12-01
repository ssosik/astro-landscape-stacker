//! Debug helper for stage 5 parity: recompute the ground pyramid level and horizon band of a
//! batch at one scale and compare them with raw dumps from the Python reference
//! (`t{s}.f32`, `m{s}.f32`, `band{s}.u8`), then run one affine ECC on the Python inputs.
//!   ground_debug DUMP_DIR SCALE FRAME_INDEX frames...

use std::path::PathBuf;

use engine::ecc::{Criteria, Motion, find_transform_ecc};
use engine::{Mask, Plane};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let dir = PathBuf::from(&a[1]);
    let s: usize = a[2].parse().unwrap();
    let j: usize = a[3].parse().unwrap();
    let mut frames: Vec<_> =
        a[4..].iter().map(|p| imageio::load_image(p.as_ref(), imageio::ReadAs::Profile).unwrap()).collect();
    engine::hotpix::fix_hot_pixels(&mut frames, 8.0);
    let r = frames.len() / 2;
    let sky = engine::mask::auto_sky_mask(&frames[r]).sky;
    let t = engine::ground::ground_prep(&engine::mask::grey(&frames[r]), s);
    let m = engine::ground::ground_prep(&engine::mask::grey(&frames[j]), s);
    let band = engine::ground::horizon_band(&sky, s);
    let (w, h) = (t.width, t.height);
    let pt = read_f32(&dir.join(format!("t{s}.f32")), w, h);
    let pm = read_f32(&dir.join(format!("m{s}.f32")), w, h);
    let pb = Mask::from_vec(
        w,
        h,
        std::fs::read(dir.join(format!("band{s}.u8"))).unwrap().iter().map(|&v| v != 0).collect(),
    );
    let maxdiff = |a: &Plane<f32>, b: &Plane<f32>| {
        a.data.iter().zip(&b.data).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max)
    };
    println!("scale {s}: {w}x{h}");
    println!("  ground_prep ref: max |rust - python| = {:e}", maxdiff(&t, &pt));
    println!("  ground_prep frame {j}: max |rust - python| = {:e}", maxdiff(&m, &pm));
    println!(
        "  band: rust {} px, python {} px, differ {}",
        band.count(),
        pb.count(),
        band.zip_map(&pb, |x, y| x != y).count()
    );
    let crit = Criteria { max_iter: 100, eps: 1e-6 };
    let e = find_transform_ecc(&pt, &pm, &engine::linalg::IDENTITY, Motion::Affine, crit, Some(&pb)).unwrap();
    println!("  rust affine ECC on the python inputs: cc {:.8} after {} iterations", e.rho, e.iterations);
    for row in &e.map[..2] {
        println!("  [{:.7} {:.7} {:.7}]", row[0], row[1], row[2]);
    }
}

fn read_f32(p: &PathBuf, w: usize, h: usize) -> Plane<f32> {
    let b = std::fs::read(p).unwrap();
    Plane::from_vec(w, h, b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
}
