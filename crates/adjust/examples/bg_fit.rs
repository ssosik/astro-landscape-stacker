//! The Sky background fit on raw data, for comparing it with other tools (a development aid):
//! `bg_fit <rgb.f32> <w> <h> <mask.u8 | -> <degree> <model.f32>` reads interleaved normalised
//! linear RGB (little-endian f32) and a mask (one byte per pixel, 255 = in), fits
//! (`adjust::background::fit`) and writes the model minus its target per pixel (what the
//! correction takes away), interleaved f32.

fn main() {
    let a: Vec<String> = std::env::args().collect();
    assert!(a.len() == 7, "usage: bg_fit <rgb.f32> <w> <h> <mask.u8|-> <degree> <model.f32>");
    let (w, h): (usize, usize) = (a[2].parse().unwrap(), a[3].parse().unwrap());
    let rgb: Vec<f32> =
        std::fs::read(&a[1]).unwrap().as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!(rgb.len(), w * h * 3);
    let mask = (a[4] != "-").then(|| std::fs::read(&a[4]).unwrap());
    let degree: u8 = a[5].parse().unwrap();
    let bg = adjust::background::fit(&rgb, w, h, mask.as_deref(), degree).expect("too few usable cells");
    let mut out = Vec::with_capacity(w * h * 12);
    for y in 0..h {
        for x in 0..w {
            let (u, v) = ((x as f32 + 0.5) / w as f32, (y as f32 + 0.5) / h as f32);
            for ch in 0..3 {
                out.extend_from_slice(&(bg.model(ch, u, v) - bg.target[ch]).to_le_bytes());
            }
        }
    }
    std::fs::write(&a[6], out).unwrap();
}
