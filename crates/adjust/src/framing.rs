//! Straighten and crop, applied last by the export.
//!
//! The straightened image is the stack turned about its centre by `angle` degrees (positive
//! turns it clockwise on screen) on a canvas of the stack's size. The crop is a rectangle of
//! that canvas, in fractions of its width and height; it must stay inside the turned image (no
//! empty corners), and `fit` pulls a crop that doesn't back in. Without a crop, the export is
//! the largest centred rectangle of the stack's aspect that fits (`auto_crop`).

use serde::{Deserialize, Serialize};

/// The largest angle accepted, in degrees (a straighten, not a turn on its side).
pub const MAX_ANGLE: f32 = 45.0;

/// The smallest crop side, as a fraction of the image.
pub const MIN_SIDE: f32 = 0.01;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Framing {
    /// Degrees; positive turns the image clockwise.
    pub angle: f32,
    /// `[left, top, right, bottom]` of the straightened canvas, in fractions of its size.
    pub crop: Option<[f32; 4]>,
}

impl Framing {
    /// The crop's corners in the stack's pixels (clockwise from the top left), for drawing it
    /// over the unturned image.
    pub fn corners(&self, w: usize, h: usize) -> [[f32; 2]; 4] {
        let c = self.crop_for(w, h);
        let (fw, fh) = (w as f32, h as f32);
        [[c[0], c[1]], [c[2], c[1]], [c[2], c[3]], [c[0], c[3]]]
            .map(|[x, y]| to_source(w, h, self.angle, [x * fw, y * fh]))
    }

    /// The crop to use for a `w x h` image: the given one pulled inside the turned image, or the
    /// largest centred one of the image's aspect.
    pub fn crop_for(&self, w: usize, h: usize) -> [f32; 4] {
        match self.crop {
            Some(c) => fit(w, h, self.angle, c),
            None => auto_crop(w, h, self.angle),
        }
    }

    /// Neither turned nor cropped.
    pub fn is_identity(&self) -> bool {
        self.angle == 0.0 && self.crop.is_none_or(|c| c == [0.0, 0.0, 1.0, 1.0])
    }

    /// The output's pixel rectangle `(x0, y0, width, height)` on the straightened canvas.
    pub fn output_rect(&self, w: usize, h: usize) -> (usize, usize, usize, usize) {
        let c = self.crop_for(w, h);
        let x0 = (c[0] * w as f32).round() as usize;
        let y0 = (c[1] * h as f32).round() as usize;
        let x1 = ((c[2] * w as f32).round() as usize).clamp(x0 + 1, w);
        let y1 = ((c[3] * h as f32).round() as usize).clamp(y0 + 1, h);
        (x0, y0, x1 - x0, y1 - y0)
    }

    /// Finite values in range, the crop's sides in order and not too small.
    pub fn valid(&self) -> bool {
        self.angle.is_finite()
            && self.angle.abs() <= MAX_ANGLE
            && self.crop.is_none_or(|c| {
                c.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v))
                    && c[2] - c[0] >= MIN_SIDE
                    && c[3] - c[1] >= MIN_SIDE
            })
    }
}

/// The largest centred crop of the image's aspect inside the image turned by `angle`.
pub fn auto_crop(w: usize, h: usize, angle: f32) -> [f32; 4] {
    let (fw, fh) = (w as f32, h as f32);
    let a = angle.to_radians();
    let (c, s) = (a.cos().abs(), a.sin().abs());
    let k = (fw / (fw * c + fh * s)).min(fh / (fw * s + fh * c)).min(1.0);
    let m = (1.0 - k) / 2.0;
    [m, m, 1.0 - m, 1.0 - m]
}

/// `crop` pulled inside the image turned by `angle`: moved toward `auto_crop` (the largest
/// centred crop, which fits) just as far as needed.
pub fn fit(w: usize, h: usize, angle: f32, crop: [f32; 4]) -> [f32; 4] {
    let crop =
        [crop[0].clamp(0.0, 1.0), crop[1].clamp(0.0, 1.0), crop[2].clamp(0.0, 1.0), crop[3].clamp(0.0, 1.0)];
    if fits(w, h, angle, crop) {
        return crop;
    }
    let auto = auto_crop(w, h, angle);
    let at = |t: f32| std::array::from_fn(|i| crop[i] + t * (auto[i] - crop[i]));
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let mid = 0.5 * (lo + hi);
        if fits(w, h, angle, at(mid)) { hi = mid } else { lo = mid }
    }
    at(hi)
}

/// Whether every corner of `crop` lands inside the image turned by `angle`.
pub fn fits(w: usize, h: usize, angle: f32, crop: [f32; 4]) -> bool {
    let (fw, fh) = (w as f32, h as f32);
    // half a pixel of slack: rounding of the corners
    let ok = |p: [f32; 2]| p[0] >= -0.5 && p[1] >= -0.5 && p[0] <= fw + 0.5 && p[1] <= fh + 0.5;
    [[crop[0], crop[1]], [crop[2], crop[1]], [crop[2], crop[3]], [crop[0], crop[3]]]
        .iter()
        .all(|&[x, y]| ok(to_source(w, h, angle, [x * fw, y * fh])))
}

/// The angle that makes the line from `a` to `b` (stack pixels) level, or plumb when it is
/// closer to vertical.
pub fn level(a: [f32; 2], b: [f32; 2]) -> f32 {
    let mut phi = (b[1] - a[1]).atan2(b[0] - a[0]).to_degrees(); // y down
    // the direction it was drawn in doesn't matter
    if phi > 90.0 {
        phi -= 180.0;
    } else if phi <= -90.0 {
        phi += 180.0;
    }
    let target = if phi.abs() <= 45.0 { 0.0 } else { 90.0f32.copysign(phi) };
    target - phi
}

/// `p` turned by `angle` degrees (clockwise on screen: y points down) about the image centre.
fn rotate(w: usize, h: usize, angle: f32, p: [f32; 2]) -> [f32; 2] {
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let (s, c) = angle.to_radians().sin_cos();
    let (dx, dy) = (p[0] - cx, p[1] - cy);
    [cx + c * dx - s * dy, cy + s * dx + c * dy]
}

/// A point of the stack to the straightened canvas.
pub fn to_frame(w: usize, h: usize, angle: f32, p: [f32; 2]) -> [f32; 2] {
    rotate(w, h, angle, p)
}

/// A point of the straightened canvas to the stack's pixels.
pub fn to_source(w: usize, h: usize, angle: f32, p: [f32; 2]) -> [f32; 2] {
    rotate(w, h, -angle, p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_crop_fits_and_keeps_the_aspect() {
        let (w, h) = (6000, 4000);
        assert_eq!(auto_crop(w, h, 0.0), [0.0, 0.0, 1.0, 1.0]);
        for a in [-10.0f32, -3.2, 0.5, 7.0, 30.0] {
            let c = auto_crop(w, h, a);
            assert!(fits(w, h, a, c), "{a}");
            // a little larger no longer fits
            let m = 0.002;
            assert!(!fits(w, h, a, [c[0] - m, c[1] - m, c[2] + m, c[3] + m]), "{a}");
            assert!(((c[2] - c[0]) - (c[3] - c[1])).abs() < 1e-6, "same fractions: same aspect");
        }
        // 3.2 degrees on 3:2 keeps about 92% of each side (the height limits it)
        let c = auto_crop(w, h, 3.2);
        assert!((c[2] - c[0] - 0.924).abs() < 0.002, "{c:?}");
    }

    #[test]
    fn fit_pulls_a_crop_inside() {
        let (w, h) = (6000, 4000);
        let full = [0.0, 0.0, 1.0, 1.0];
        assert_eq!(fit(w, h, 0.0, full), full);
        let c = fit(w, h, 5.0, [0.0, 0.3, 0.6, 1.0]);
        assert!(fits(w, h, 5.0, c));
        // only as far as needed: between the asked crop and the auto one
        let a = auto_crop(w, h, 5.0);
        assert!(c[0] > 0.0 && c[0] < a[0] && c[3] < 1.0 && c[3] > a[3], "{c:?}");
        // a crop already inside is kept
        let inside = [0.3, 0.3, 0.6, 0.6];
        assert_eq!(fit(w, h, 5.0, inside), inside);
    }

    #[test]
    fn level_and_round_trip() {
        // rising to the right by 3 degrees (y down): turn clockwise by 3
        let t = 3f32.to_radians();
        let b = [100.0 * t.cos(), -100.0 * t.sin()];
        assert!((level([0.0, 0.0], b) - 3.0).abs() < 1e-4);
        assert!((level(b, [0.0, 0.0]) - 3.0).abs() < 1e-4, "either direction");
        // a nearly vertical line is made plumb
        assert!((level([0.0, 0.0], [2.0, 100.0]) - (90.0 - (100f32).atan2(2.0).to_degrees())).abs() < 1e-4);
        // and the turned line is level on the canvas
        let (w, h) = (400, 300);
        let (p, q) = ([50.0, 200.0], [50.0 + 300.0 * t.cos(), 200.0 - 300.0 * t.sin()]);
        let a = level(p, q);
        let (fp, fq) = (to_frame(w, h, a, p), to_frame(w, h, a, q));
        assert!((fp[1] - fq[1]).abs() < 1e-3, "{fp:?} {fq:?}");
        let back = to_source(w, h, a, fp);
        assert!((back[0] - p[0]).abs() < 1e-3 && (back[1] - p[1]).abs() < 1e-3);
    }

    #[test]
    fn output_rect_and_validity() {
        let f = Framing { angle: 0.0, crop: Some([0.25, 0.5, 0.75, 1.0]) };
        assert_eq!(f.output_rect(400, 300), (100, 150, 200, 150));
        assert!(f.valid() && !f.is_identity() && Framing::default().is_identity());
        assert!(!Framing { angle: 50.0, crop: None }.valid());
        assert!(!Framing { angle: 0.0, crop: Some([0.5, 0.0, 0.4, 1.0]) }.valid());
        assert!(!Framing { angle: f32::NAN, crop: None }.valid());
    }
}
