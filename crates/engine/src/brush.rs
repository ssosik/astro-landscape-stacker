//! Brush strokes on region masks (milestone M3). A stroke is a polyline with a radius that adds
//! to or subtracts from an 8-bit mask. With `snap`, it only takes the pixels whose colour is
//! close to the colour under the stroke's centre line, and a guided filter on the image then
//! lays the result's edge along the image's own edges, so a rough stroke follows a treeline.
//!
//! The image comes as a `Guide`: 8-bit RGB rows of the displayed (stretched) image, so a stroke
//! only needs the rows it touches.

/// 8-bit RGB rows `y0..y0 + rows` of an image `width` wide (interleaved).
pub struct Guide<'a> {
    pub width: usize,
    pub y0: usize,
    pub rgb: &'a [u8],
}

impl Guide<'_> {
    fn px(&self, x: usize, y: usize) -> [f32; 3] {
        let i = ((y - self.y0) * self.width + x) * 3;
        [self.rgb[i] as f32 / 255.0, self.rgb[i + 1] as f32 / 255.0, self.rgb[i + 2] as f32 / 255.0]
    }
}

/// One brush stroke, in full-resolution image pixels (`api::Stroke` on the wire).
#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    /// Add to the region (true) or subtract from it.
    pub add: bool,
    pub radius: f32,
    /// Follow the image's edges.
    pub snap: bool,
    /// With `snap`: how different a colour may be from the one under the centre line (0..1 on
    /// the 8-bit display scale).
    pub tolerance: f32,
    pub points: Vec<[f32; 2]>,
}

impl Stroke {
    /// The pixel rows and columns the stroke can touch: `(x0, y0, x1, y1)`, exclusive ends,
    /// clipped to a `w x h` image; `None` when it misses the image.
    pub fn bounds(&self, w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
        let r = self.radius.max(0.5) + 1.0;
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &self.points {
            (x0, y0, x1, y1) = (x0.min(p[0] - r), y0.min(p[1] - r), x1.max(p[0] + r), y1.max(p[1] + r));
        }
        let clip = |v: f32, n: usize| v.clamp(0.0, n as f32) as usize;
        let b = (clip(x0.floor(), w), clip(y0.floor(), h), clip(x1.ceil(), w), clip(y1.ceil(), h));
        (b.0 < b.2 && b.1 < b.3).then_some(b)
    }
}

/// Apply a stroke to `mask` (`w x h`, 255 = inside). `guide` must cover the stroke's bounds'
/// rows when `snap` is set (it is not read otherwise).
pub fn apply(mask: &mut [u8], w: usize, h: usize, s: &Stroke, guide: Option<&Guide>) {
    let Some((x0, y0, x1, y1)) = s.bounds(w, h) else { return };
    let (bw, bh) = (x1 - x0, y1 - y0);
    let r = s.radius.max(0.5);
    // the centre line, densified so every pixel is near one of its points
    let mut pts: Vec<[f32; 2]> = Vec::new();
    for (k, p) in s.points.iter().enumerate() {
        if let Some(q) = k.checked_sub(1).map(|j| s.points[j]) {
            let len = ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt();
            let n = (len / (r / 4.0).max(0.5)).ceil() as usize;
            for i in 1..n {
                let t = i as f32 / n as f32;
                pts.push([q[0] + (p[0] - q[0]) * t, q[1] + (p[1] - q[1]) * t]);
            }
        }
        pts.push(*p);
    }
    // per pixel of the box: the distance to the nearest centre point, and which point
    let mut dist = vec![f32::MAX; bw * bh];
    let mut near = vec![0u32; bw * bh];
    for (k, p) in pts.iter().enumerate() {
        let (px0, px1) =
            (((p[0] - r).floor().max(x0 as f32)) as usize, ((p[0] + r).ceil().min(x1 as f32)) as usize);
        let (py0, py1) =
            (((p[1] - r).floor().max(y0 as f32)) as usize, ((p[1] + r).ceil().min(y1 as f32)) as usize);
        for y in py0..py1 {
            for x in px0..px1 {
                let d = ((x as f32 + 0.5 - p[0]).powi(2) + (y as f32 + 0.5 - p[1]).powi(2)).sqrt();
                let i = (y - y0) * bw + x - x0;
                if d < dist[i] {
                    dist[i] = d;
                    near[i] = k as u32;
                }
            }
        }
    }
    // brush footprint with a soft rim (the outer 30% of the radius)
    let foot: Vec<f32> = dist.iter().map(|&d| 1.0 - smoothstep(0.7 * r, r, d)).collect();

    let alpha: Vec<f32> = match (s.snap, guide) {
        (true, Some(g)) => snap(g, &pts, &dist, &near, (x0, y0, bw, bh), r, s.tolerance.max(1e-3)),
        _ => vec![1.0; bw * bh],
    };
    for y in 0..bh {
        for x in 0..bw {
            let i = y * bw + x;
            let a = alpha[i] * foot[i];
            if a <= 0.0 {
                continue;
            }
            let m = &mut mask[(y + y0) * w + x + x0];
            let v = *m as f32 / 255.0;
            let nv = if s.add { v.max(a) } else { v.min(1.0 - a) };
            *m = (nv * 255.0 + 0.5) as u8;
        }
    }
}

/// Mean over the `(2r+1)^2` box around each pixel, clipped to the image.
fn box_mean(v: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    // integral image
    let mut s = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0f64;
        for x in 0..w {
            row += v[y * w + x] as f64;
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
        }
    }
    let mut out = vec![0f32; w * h];
    for y in 0..h {
        let (ya, yb) = (y.saturating_sub(r), (y + r + 1).min(h));
        for x in 0..w {
            let (xa, xb) = (x.saturating_sub(r), (x + r + 1).min(w));
            let sum =
                s[yb * (w + 1) + xb] - s[ya * (w + 1) + xb] - s[yb * (w + 1) + xa] + s[ya * (w + 1) + xa];
            out[y * w + x] = (sum / ((yb - ya) * (xb - xa)) as f64) as f32;
        }
    }
    out
}

/// He et al.'s guided filter of `p` with grey guide `i` (`w x h`), box radius `r`.
fn guided(i: &[f32], p: &[f32], w: usize, h: usize, r: usize, eps: f32) -> Vec<f32> {
    let mean = |v: &[f32]| box_mean(v, w, h, r);
    let ip: Vec<f32> = i.iter().zip(p).map(|(a, b)| a * b).collect();
    let ii: Vec<f32> = i.iter().map(|a| a * a).collect();
    let (mi, mp, mip, mii) = (mean(i), mean(p), mean(&ip), mean(&ii));
    let a: Vec<f32> = (0..w * h).map(|k| (mip[k] - mi[k] * mp[k]) / (mii[k] - mi[k] * mi[k] + eps)).collect();
    let b: Vec<f32> = (0..w * h).map(|k| mp[k] - a[k] * mi[k]).collect();
    let (ma, mb) = (mean(&a), mean(&b));
    (0..w * h).map(|k| ma[k] * i[k] + mb[k]).collect()
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Which pixels of the box belong with the colour under the centre line: a soft decision on the
/// colour difference, then a guided filter on the guide's luminance to follow its edges.
fn snap(
    g: &Guide,
    pts: &[[f32; 2]],
    dist: &[f32],
    near: &[u32],
    (x0, y0, bw, bh): (usize, usize, usize, usize),
    r: f32,
    tol: f32,
) -> Vec<f32> {
    let width = g.width;
    let rows = g.rgb.len() / 3 / width;
    // reference colour of each centre point: mean over a small disc around it
    let rc = (r * 0.25).clamp(1.0, 6.0) as isize;
    let refc: Vec<[f32; 3]> = pts
        .iter()
        .map(|p| {
            let (cx, cy) = (p[0] as isize, p[1] as isize);
            let (mut s, mut n) = ([0f32; 3], 0f32);
            for dy in -rc..=rc {
                for dx in -rc..=rc {
                    let (x, y) = (cx + dx, cy + dy);
                    if dx * dx + dy * dy > rc * rc
                        || x < 0
                        || x >= width as isize
                        || y < g.y0 as isize
                        || y >= (g.y0 + rows) as isize
                    {
                        continue;
                    }
                    let c = g.px(x as usize, y as usize);
                    for k in 0..3 {
                        s[k] += c[k];
                    }
                    n += 1.0;
                }
            }
            if n == 0.0 { [0.0; 3] } else { s.map(|v| v / n) }
        })
        .collect();
    // each pixel's colour (3x3 median per channel: removes the noise of dark areas, keeps
    // edges) against the nearest reference
    let raw = |x: usize, y: usize| g.px(x.min(width - 1), y.clamp(g.y0, g.y0 + rows - 1));
    let col = |x: usize, y: usize| {
        let mut n = [[0f32; 9]; 3];
        for dy in 0..3 {
            for dx in 0..3 {
                let v = raw((x + dx).saturating_sub(1), (y + dy).saturating_sub(1));
                for k in 0..3 {
                    n[k][dy * 3 + dx] = v[k];
                }
            }
        }
        n.map(|mut c| {
            c.sort_unstable_by(f32::total_cmp);
            c[4]
        })
    };
    let mut p = vec![0f32; bw * bh];
    let mut lum = vec![0f32; bw * bh];
    for y in 0..bh {
        for x in 0..bw {
            let i = y * bw + x;
            let c = col(x + x0, y + y0);
            lum[i] = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
            if dist[i] == f32::MAX {
                continue;
            }
            let rf = refc[near[i] as usize];
            let d = ((c[0] - rf[0]).powi(2) + (c[1] - rf[1]).powi(2) + (c[2] - rf[2]).powi(2)).sqrt();
            p[i] = 1.0 - smoothstep(0.5 * tol, 1.5 * tol, d);
        }
    }
    let gr = ((r / 16.0).round() as usize).clamp(2, 8);
    guided(&lum, &p, bw, bh, gr, 1e-3).into_iter().map(|v| v.clamp(0.0, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_clip_to_the_image() {
        let s = stroke(true, false, vec![[-5.0, 10.0], [30.0, 10.0]]);
        assert_eq!(s.bounds(100, 50), Some((0, 0, 51, 31)));
        assert_eq!(stroke(true, false, vec![[500.0, 500.0]]).bounds(100, 50), None);
    }

    #[test]
    fn plain_stroke_adds_a_capsule_and_subtracts_it() {
        let (w, h) = (200, 100);
        let mut m = vec![0u8; w * h];
        let s = stroke(true, false, vec![[50.0, 50.0], [150.0, 50.0]]);
        apply(&mut m, w, h, &s, None);
        assert_eq!(m[50 * w + 100], 255, "on the line");
        assert_eq!(m[50 * w + 37], 255, "round cap, within 0.7 r");
        assert_eq!(m[50 * w + 25], 0, "beyond the radius");
        assert_eq!(m[(50 + 25) * w + 100], 0);
        assert!(m[(50 + 17) * w + 100] > 0 && m[(50 + 17) * w + 100] < 255, "soft rim");
        apply(&mut m, w, h, &Stroke { add: false, ..s }, None);
        // the core is cleared; the soft rim, half added, is half taken away
        assert_eq!(m[50 * w + 100], 0);
        assert!(m.iter().all(|&v| v <= 128));
    }

    #[test]
    fn snapping_stroke_stops_at_an_edge() {
        // dark ground (left of x = 100) against bright sky; a stroke from the dark side along
        // the edge, wider than the gap to it, takes the ground only
        let (w, h) = (200, 100);
        let rgb: Vec<u8> =
            (0..w * h).flat_map(|i| if i % w < 100 { [20u8, 20, 25] } else { [140, 150, 190] }).collect();
        let g = Guide { width: w, y0: 0, rgb: &rgb };
        let mut m = vec![0u8; w * h];
        apply(&mut m, w, h, &stroke(true, true, vec![[92.0, 20.0], [92.0, 80.0]]), Some(&g));
        assert!(m[50 * w + 92] > 250, "under the stroke");
        assert!(m[50 * w + 99] > 200, "up to the edge");
        assert!(m[50 * w + 102] < 30, "not past it: {}", m[50 * w + 102]);
        assert!(m[50 * w + 108] < 5);
        // without snapping it would have crossed
        let mut m2 = vec![0u8; w * h];
        apply(&mut m2, w, h, &stroke(true, false, vec![[92.0, 20.0], [92.0, 80.0]]), Some(&g));
        assert_eq!(m2[50 * w + 104], 255);
    }

    fn stroke(add: bool, snap: bool, points: Vec<[f32; 2]>) -> Stroke {
        Stroke { add, radius: 20.0, snap, tolerance: 0.1, points }
    }
}
