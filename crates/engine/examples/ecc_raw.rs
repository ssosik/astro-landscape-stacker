//! Debug helper: run ECC on raw little-endian f32 images (and an optional u8 mask) written by
//! a script, to compare against `cv2.findTransformECC` on identical inputs.
//!   ecc_raw W H template.f32 input.f32 affine|homography [mask.u8]

use engine::ecc::{Criteria, Motion, find_transform_ecc};
use engine::{Mask, Plane};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (w, h): (usize, usize) = (a[1].parse().unwrap(), a[2].parse().unwrap());
    let t = read_f32(&a[3], w, h);
    let i = read_f32(&a[4], w, h);
    let motion = if a[5] == "affine" { Motion::Affine } else { Motion::Homography };
    let mask =
        a.get(6).map(|p| Mask::from_vec(w, h, std::fs::read(p).unwrap().iter().map(|&v| v != 0).collect()));
    let r = find_transform_ecc(
        &t,
        &i,
        &engine::linalg::IDENTITY,
        motion,
        Criteria { max_iter: 100, eps: 1e-7 },
        mask.as_ref(),
    );
    match r {
        Ok(r) => {
            println!("cc {:.8} after {} iterations", r.rho, r.iterations);
            for row in r.map {
                println!("[{:.7} {:.7} {:.7}]", row[0], row[1], row[2]);
            }
        }
        Err(e) => println!("error: {e}"),
    }
}

fn read_f32(p: &str, w: usize, h: usize) -> Plane<f32> {
    let b = std::fs::read(p).unwrap();
    Plane::from_vec(w, h, b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect())
}
