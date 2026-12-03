//! Edits of region masks (milestone M3): brush strokes, click-select fills, gradients and
//! feathered lines. All work on 8-bit masks (255 = inside).
//!
//! A stroke is a polyline with a radius that adds to or subtracts from a mask. With `snap`, it only takes the pixels whose colour is
//! close to the colour under the stroke's centre line, and a guided filter on the image then
//! lays the result's edge along the image's own edges, so a rough stroke follows a treeline.
//!
//! The image comes as a `Guide`: 8-bit RGB rows of the displayed (stretched) image, so a stroke
//! only needs the rows it touches.

use rayon::prelude::*;

/// Typical differences of each measure (display values 0..1): one unit of distance.
const GROW_BRIGHTNESS: f32 = 0.08;
const GROW_COLOUR: f32 = 0.1;
const GROW_HUE: f32 = 0.5;
// radians
const GROW_TEXTURE: f32 = 0.03;

/// Width the grow is worked out at (wider images are averaged down).
const GROW_WIDTH: usize = 2000;

/// How a grow judges which pixels are like the clicked one: weights 0..1 of each measure,
/// how far it reaches, and the edge's softness (`api::Grow` on the wire).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GrowParams {
    /// 0 (only very close pixels) .. 1 (far-reaching).
    pub sensitivity: f32,
    pub brightness: f32,
    /// The colour as a whole (opponent colour relative to brightness: the same colour lit
    /// more or less is the same).
    pub colour: f32,
    /// The hue alone (only where there is colour to have a hue).
    pub hue: f32,
    /// Local variation of brightness (smooth water vs leaves).
    pub texture: f32,
    /// Softness of the edge, image pixels.
    pub feather: f32,
}

impl Default for GrowParams {
    fn default() -> Self {
        Self { sensitivity: 0.5, brightness: 1.0, colour: 0.5, hue: 0.5, texture: 0.5, feather: 4.0 }
    }
}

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

/// How an edit's values `a` (0..1) combine with a mask value `v` (0..1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Add,
    Subtract,
    Intersect,
}

/// The mask before a stroke, which tells the stroke what it is after: adding takes pixels like
/// those the region already holds nearby, subtracting pixels like those it already leaves out.
struct Prior<'a> {
    mask: &'a [u8],
    width: usize,
    add: bool,
}

/// The colours a snapping stroke chooses between at one point of its centre line: the one it
/// takes (`take`), and, when the brush covers a clearly different one too, that one (`other`).
#[derive(Clone, Copy)]
struct Refs {
    take: [f32; 3],
    other: Option<[f32; 3]>,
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
    /// With `snap`: compare with the colour where the stroke starts (sample once).
    pub sample_start: bool,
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
        (true, Some(g)) => {
            let near = if s.sample_start { vec![0; near.len()] } else { near };
            let prior = Prior { mask, width: w, add: s.add };
            snap(g, &pts, &dist, &near, (x0, y0, bw, bh), r, s.tolerance.max(1e-3), &prior)
        }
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

fn combine(m: &mut u8, a: f32, mode: Mode) {
    let v = *m as f32 / 255.0;
    let nv = match mode {
        Mode::Add => v.max(a),
        Mode::Subtract => v.min(1.0 - a),
        Mode::Intersect => v * a,
    };
    *m = (nv.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
}

/// Combine the mask with another of the same size, value by value.
pub fn combine_masks(mask: &mut [u8], other: &[u8], mode: Mode) {
    mask.par_iter_mut().zip(other.par_iter()).for_each(|(m, &o)| combine(m, o as f32 / 255.0, mode));
}

fn dist3(a: [f32; 3], b: [f32; 3]) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Squared Euclidean distance from each pixel to the nearest `set` pixel (0 on them), by
/// Felzenszwalb and Huttenlocher's two passes of 1-D lower envelopes (rows, then columns).
fn distance2(set: &[bool], w: usize, h: usize) -> Vec<f32> {
    const INF: f32 = 1e20;
    let mut d: Vec<f32> = set.iter().map(|&s| if s { 0.0 } else { INF }).collect();
    d.par_chunks_mut(w).for_each(edt_1d);
    // columns: transpose through a scratch buffer, in parallel over column blocks
    let mut t = vec![0f32; w * h];
    t.par_chunks_mut(h).enumerate().for_each(|(x, col)| {
        for (y, c) in col.iter_mut().enumerate() {
            *c = d[y * w + x];
        }
        edt_1d(col);
    });
    d.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, r) in row.iter_mut().enumerate() {
            *r = t[x * h + y];
        }
    });
    d
}

/// The 1-D squared distance transform of `f` (sampled function), in place.
fn edt_1d(f: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let src = f.to_vec();
    let mut v = vec![0usize; n];
    let mut z = vec![0f32; n + 1];
    let mut k = 0;
    z[0] = f32::NEG_INFINITY;
    z[1] = f32::INFINITY;
    let sect = |q: usize, p: usize| {
        ((src[q] + (q * q) as f32) - (src[p] + (p * p) as f32)) / (2.0 * q as f32 - 2.0 * p as f32)
    };
    for q in 1..n {
        let mut s = sect(q, v[k]);
        while s <= z[k] {
            k -= 1;
            s = sect(q, v[k]);
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f32::INFINITY;
    }
    k = 0;
    for (q, out) in f.iter_mut().enumerate() {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let dq = q as f32 - v[k] as f32;
        *out = dq * dq + src[v[k]];
    }
}

/// Click-select: the 4-connected pixels around `seed` whose colour (3x3 median) is within
/// `tol` of the seed's, added to (or subtracted from) the mask, with a one-pixel soft edge.
/// `guide` must hold the whole image.
pub fn fill(mask: &mut [u8], w: usize, h: usize, add: bool, seed: [f32; 2], tol: f32, guide: &Guide) {
    let (sx, sy) = (seed[0].floor(), seed[1].floor());
    if sx < 0.0 || sy < 0.0 || sx >= w as f32 || sy >= h as f32 {
        return;
    }
    let tol = tol.max(1e-3);
    let med = |x: usize, y: usize| median3(guide, x, y, h);
    let refc = med(sx as usize, sy as usize);
    let like = |x: usize, y: usize| {
        let c = med(x, y);
        let d = ((c[0] - refc[0]).powi(2) + (c[1] - refc[1]).powi(2) + (c[2] - refc[2]).powi(2)).sqrt();
        1.0 - smoothstep(0.5 * tol, 1.5 * tol, d)
    };
    let mut seen = vec![false; w * h];
    let mut queue = vec![(sy as usize * w + sx as usize) as u32];
    seen[queue[0] as usize] = true;
    let mut edge = Vec::new();
    let mode = if add { Mode::Add } else { Mode::Subtract };
    while let Some(i) = queue.pop() {
        let i = i as usize;
        let (x, y) = (i % w, i / w);
        combine(&mut mask[i], 1.0, mode);
        let mut visit = |nx: usize, ny: usize| {
            let j = ny * w + nx;
            if seen[j] {
                return;
            }
            seen[j] = true;
            let p = like(nx, ny);
            if p > 0.5 { queue.push(j as u32) } else { edge.push((j, p)) }
        };
        if x > 0 {
            visit(x - 1, y);
        }
        if x + 1 < w {
            visit(x + 1, y);
        }
        if y > 0 {
            visit(x, y - 1);
        }
        if y + 1 < h {
            visit(x, y + 1);
        }
    }
    for (j, p) in edge {
        combine(&mut mask[j], p, mode);
    }
}

/// A gradient over the whole image: linear (full at `from`, none at `to` and beyond, along the
/// line between them) or radial (full within half the distance from `from` to `to`, none
/// beyond it), combined with the mask by `mode`.
pub fn gradient(mask: &mut [u8], w: usize, h: usize, mode: Mode, radial: bool, from: [f32; 2], to: [f32; 2]) {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let len2 = (dx * dx + dy * dy).max(1e-6);
    let r = len2.sqrt();
    mask.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, m) in row.iter_mut().enumerate() {
            let (px, py) = (x as f32 + 0.5 - from[0], y as f32 + 0.5 - from[1]);
            let a = if radial {
                1.0 - smoothstep(0.5, 1.0, (px * px + py * py).sqrt() / r)
            } else {
                1.0 - smoothstep(0.0, 1.0, (px * dx + py * dy) / len2)
            };
            combine(m, a, mode);
        }
    });
    let _ = h;
}

/// Grow from `seed` (image pixels) through the connected pixels like the 5x5 patch there, and
/// add the result to (or take it from) the mask. Each pixel's distance to the patch combines
/// the measures by their weights; similarity falls to one half at a distance set by the
/// sensitivity. The region is the connected area more than half similar, plus the partly
/// similar pixels just outside it (soft edges along gradual changes), feathered. `guide` must
/// hold the whole image.
pub fn grow(mask: &mut [u8], w: usize, h: usize, add: bool, seed: [f32; 2], p: &GrowParams, guide: &Guide) {
    use crate::blur::gaussian;
    use crate::plane::Plane;
    if !(seed[0] >= 0.0 && seed[1] >= 0.0 && seed[0] < w as f32 && seed[1] < h as f32) {
        return;
    }
    // the working image: opponent colour, averaged over f x f blocks
    let f = w.div_ceil(GROW_WIDTH).max(1);
    let (gw, gh) = (w.div_ceil(f), h.div_ceil(f));
    let feat: Vec<[f32; 3]> = (0..gw * gh)
        .into_par_iter()
        .map(|i| {
            let (bx, by) = (i % gw * f, i / gw * f);
            let mut acc = [0f32; 3];
            let mut n = 0f32;
            for y in by..(by + f).min(h) {
                for x in bx..(bx + f).min(w) {
                    let c = guide.px(x, y);
                    acc[0] += 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
                    acc[1] += c[0] - c[1];
                    acc[2] += 0.5 * (c[0] + c[1]) - c[2];
                    n += 1.0;
                }
            }
            // colour relative to brightness (the offset keeps near-black noise in bounds)
            let l = acc[0] / n;
            [l, acc[1] / n / (l + 0.05), acc[2] / n / (l + 0.05)]
        })
        .collect();
    let lum: Vec<f32> = feat.iter().map(|c| c[0]).collect();
    let (m1, m2) =
        (box_mean(&lum, gw, gh, 2), box_mean(&lum.iter().map(|v| v * v).collect::<Vec<_>>(), gw, gh, 2));
    let tex: Vec<f32> = (0..gw * gh).map(|i| (m2[i] - m1[i] * m1[i]).max(0.0).sqrt()).collect();
    // the clicked patch
    let (sx, sy) = ((seed[0] as usize / f).min(gw - 1), (seed[1] as usize / f).min(gh - 1));
    let (mut r, mut n) = ([0f32; 4], 0f32);
    for y in sy.saturating_sub(2)..(sy + 3).min(gh) {
        for x in sx.saturating_sub(2)..(sx + 3).min(gw) {
            let i = y * gw + x;
            r = [r[0] + feat[i][0], r[1] + feat[i][1], r[2] + feat[i][2], r[3] + tex[i]];
            n += 1.0;
        }
    }
    let r = r.map(|v| v / n);
    let r_chroma = r[1].hypot(r[2]);
    let wsum = (p.brightness + p.colour + p.hue + p.texture).max(1e-3);
    let reach = 0.25 + 2.75 * p.sensitivity.clamp(0.0, 1.0);
    let sim: Vec<f32> = (0..gw * gh)
        .into_par_iter()
        .map(|i| {
            let c = feat[i];
            let db = (c[0] - r[0]) / GROW_BRIGHTNESS;
            let dc = (c[1] - r[1]).hypot(c[2] - r[2]) / GROW_COLOUR;
            // hue counts only where both have colour
            let chroma = c[1].hypot(c[2]).min(r_chroma);
            let ang = (c[2].atan2(c[1]) - r[2].atan2(r[1])).abs();
            let ang = ang.min(std::f32::consts::TAU - ang);
            let dh = ang / GROW_HUE * smoothstep(0.03, 0.1, chroma);
            let dt = (tex[i] - r[3]) / GROW_TEXTURE;
            let d2 =
                (p.brightness * db * db + p.colour * dc * dc + p.hue * dh * dh + p.texture * dt * dt) / wsum;
            (-(d2 / (reach * reach)) * std::f32::consts::LN_2).exp()
        })
        .collect();
    // the connected area more than half similar (8-connected)
    let mut core = vec![false; gw * gh];
    let start = sy * gw + sx;
    if sim[start] > 0.5 {
        core[start] = true;
        let mut queue = vec![start];
        while let Some(i) = queue.pop() {
            let (x, y) = ((i % gw) as isize, (i / gw) as isize);
            for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= gw as isize || ny >= gh as isize {
                    continue;
                }
                let j = ny as usize * gw + nx as usize;
                if !core[j] && sim[j] > 0.5 {
                    core[j] = true;
                    queue.push(j);
                }
            }
        }
    }
    // soft: the core feathered, and partly similar pixels within 3 working pixels of it
    let corep = Plane::from_vec(gw, gh, core.iter().map(|&c| c as u8 as f32).collect());
    let near = box_mean(&corep.data, gw, gh, 3);
    let sigma = (p.feather / f as f32).max(0.0);
    let soft = if sigma > 0.05 { gaussian(&corep, sigma as f64).data } else { corep.data.clone() };
    let val: Vec<f32> = (0..gw * gh)
        .map(|i| {
            let edge = if near[i] > 0.0 && sim[i] > 0.2 { sim[i] } else { 0.0 };
            soft[i].max(edge).max(core[i] as u8 as f32 * soft[i].max(0.5)).clamp(0.0, 1.0)
        })
        .collect();
    // back to full size (bilinear) into the mask
    let mode = if add { Mode::Add } else { Mode::Subtract };
    mask.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let fy = ((y as f32 + 0.5) / f as f32 - 0.5).clamp(0.0, (gh - 1) as f32);
        let (y0, ty) = (fy.floor() as usize, fy - fy.floor());
        let y1 = (y0 + 1).min(gh - 1);
        for (x, m) in row.iter_mut().enumerate() {
            let fx = ((x as f32 + 0.5) / f as f32 - 0.5).clamp(0.0, (gw - 1) as f32);
            let (x0, tx) = (fx.floor() as usize, fx - fx.floor());
            let x1 = (x0 + 1).min(gw - 1);
            let top = val[y0 * gw + x0] * (1.0 - tx) + val[y0 * gw + x1] * tx;
            let bot = val[y1 * gw + x0] * (1.0 - tx) + val[y1 * gw + x1] * tx;
            let a = top * (1.0 - ty) + bot * ty;
            if a > 0.0 {
                combine(m, a, mode);
            }
        }
    });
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

/// A band along a polyline (sorted by x, extended flat beyond its ends): full strength on the
/// line, fading to none `above` px above it and `below` px below, combined by `mode`.
pub fn line(mask: &mut [u8], w: usize, h: usize, mode: Mode, points: &[[f32; 2]], above: f32, below: f32) {
    if points.is_empty() {
        return;
    }
    let mut pts = points.to_vec();
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let yl: Vec<f32> = (0..w)
        .map(|x| {
            let x = x as f32 + 0.5;
            match pts.iter().position(|p| p[0] >= x) {
                None => pts[pts.len() - 1][1],
                Some(0) => pts[0][1],
                Some(k) => {
                    let (a, b) = (pts[k - 1], pts[k]);
                    let t = if b[0] > a[0] { (x - a[0]) / (b[0] - a[0]) } else { 0.0 };
                    a[1] + (b[1] - a[1]) * t
                }
            }
        })
        .collect();
    let fade = |d: f32, span: f32| if span <= 0.0 { 0.0 } else { 1.0 - smoothstep(0.0, span, d) };
    mask.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, m) in row.iter_mut().enumerate() {
            let d = y as f32 + 0.5 - yl[x]; // > 0: below the line
            let a = if d < 0.0 { fade(-d, above) } else { fade(d, below) };
            combine(m, a, mode);
        }
    });
    let _ = h;
}

/// Per-channel 3x3 median of the guide at (x, y) (clamped at the borders).
fn median3(g: &Guide, x: usize, y: usize, h: usize) -> [f32; 3] {
    let rows = g.rgb.len() / 3 / g.width;
    let mut n = [[0f32; 9]; 3];
    for dy in 0..3 {
        for dx in 0..3 {
            let xx = (x + dx).saturating_sub(1).min(g.width - 1);
            let yy = (y + dy).saturating_sub(1).clamp(g.y0, (g.y0 + rows - 1).min(h - 1));
            let v = g.px(xx, yy);
            for k in 0..3 {
                n[k][dy * 3 + dx] = v[k];
            }
        }
    }
    n.map(|mut c| {
        c.sort_unstable_by(f32::total_cmp);
        c[4]
    })
}

/// Which pixels of the box `(x0, y0, bw, bh)` have their centres inside the closed outline
/// `poly` (even-odd rule, scanline crossings).
fn polygon_mask(poly: &[[f32; 2]], x0: usize, y0: usize, bw: usize, bh: usize) -> Vec<bool> {
    let mut out = vec![false; bw * bh];
    out.par_chunks_mut(bw).enumerate().for_each(|(j, row)| {
        let y = (y0 + j) as f32 + 0.5;
        let mut xs: Vec<f32> = Vec::new();
        for k in 0..poly.len() {
            let (p, q) = (poly[k], poly[(k + 1) % poly.len()]);
            if (p[1] <= y) != (q[1] <= y) {
                xs.push(p[0] + (y - p[1]) / (q[1] - p[1]) * (q[0] - p[0]));
            }
        }
        xs.sort_by(f32::total_cmp);
        for pair in xs.as_chunks::<2>().0 {
            let (a, b) = (pair[0] - x0 as f32 - 0.5, pair[1] - x0 as f32 - 0.5);
            let (ia, ib) = (a.ceil().max(0.0) as usize, (b.floor() + 1.0).clamp(0.0, bw as f32) as usize);
            for v in row.iter_mut().take(ib).skip(ia) {
                *v = true;
            }
        }
    });
    out
}

/// Push the region's edge by `amount` image pixels: out (grow, `amount > 0`) or in (shrink),
/// following its outline (the boundary at half strength), the new edge fading over `feather`
/// pixels. Growing only adds and shrinking only takes away, so what was already inside (or
/// outside) stays. With an `area` (a closed outline in image pixels: a box or a freehand
/// shape), only the pixels inside it change; empty: everywhere.
pub fn push(mask: &mut [u8], w: usize, h: usize, amount: f32, feather: f32, area: &[[f32; 2]]) {
    if amount == 0.0 || mask.len() != w * h || (!area.is_empty() && area.len() < 3) {
        return;
    }
    let (a, f) = (amount.abs(), feather.max(0.0));
    // the part of the image to work on: the area's bounds, plus the reach of the push (the
    // edge it moves from may lie outside the area)
    let (x0, y0, x1, y1) = if area.is_empty() {
        (0, 0, w, h)
    } else {
        let reach = a + f + 2.0;
        let (mut bx0, mut by0, mut bx1, mut by1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in area {
            (bx0, by0, bx1, by1) = (bx0.min(p[0]), by0.min(p[1]), bx1.max(p[0]), by1.max(p[1]));
        }
        let clip = |v: f32, n: usize| v.clamp(0.0, n as f32) as usize;
        let b = (
            clip((bx0 - reach).floor(), w),
            clip((by0 - reach).floor(), h),
            clip((bx1 + reach).ceil(), w),
            clip((by1 + reach).ceil(), h),
        );
        if b.0 >= b.2 || b.1 >= b.3 {
            return;
        }
        b
    };
    let (bw, bh) = (x1 - x0, y1 - y0);
    let grow = amount > 0.0;
    // distance from each pixel on the side the edge moves into to the other side
    let target: Vec<bool> = (0..bw * bh)
        .into_par_iter()
        .map(|i| {
            let m = mask[(y0 + i / bw) * w + x0 + i % bw];
            if grow { m >= 128 } else { m < 128 }
        })
        .collect();
    if !target.iter().any(|&t| t) {
        return;
    }
    let d2 = distance2(&target, bw, bh);
    let inside = (!area.is_empty()).then(|| polygon_mask(area, x0, y0, bw, bh));
    let (lo, hi) = (a - f / 2.0, a + f / 2.0);
    mask[y0 * w..y1 * w].par_chunks_mut(w).enumerate().for_each(|(j, row)| {
        for i in 0..bw {
            let k = j * bw + i;
            if inside.as_ref().is_some_and(|m| !m[k]) {
                continue;
            }
            let d = d2[k].sqrt();
            // how much of the moved edge covers this pixel
            let v = if f > 0.0 {
                1.0 - smoothstep(lo.max(0.0), hi, d)
            } else if d <= a {
                1.0
            } else {
                0.0
            };
            if v > 0.0 {
                combine(&mut row[x0 + i], v, if grow { Mode::Add } else { Mode::Subtract });
            }
        }
    });
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Which pixels of the box belong with what the stroke takes, softly.
///
/// The colour taken at each centre point: the mean of the pixels within twice the brush's
/// radius that the region already holds (adding) or leaves out (subtracting), so a stroke centred on the edge
/// of the sky still takes the sky; with too few such pixels, the colour under the centre point
/// (or where the stroke starts, with `sample_start`). When the brush also covers a clearly
/// different colour (the trees), a pixel between the two takes the fraction of the way from
/// that colour to the taken one: the soft band of wind-blurred branches and small sky gaps
/// come out partly taken, as in the matte. Otherwise a soft decision on the colour difference.
/// A guided filter on the luminance then lays the result along the image's edges.
#[allow(clippy::too_many_arguments)]
fn snap(
    g: &Guide,
    pts: &[[f32; 2]],
    dist: &[f32],
    near: &[u32],
    (x0, y0, bw, bh): (usize, usize, usize, usize),
    r: f32,
    tol: f32,
    prior: &Prior,
) -> Vec<f32> {
    let width = g.width;
    let rows = g.rgb.len() / 3 / width;
    let inside =
        |x: isize, y: isize| x >= 0 && x < width as isize && y >= g.y0 as isize && y < (g.y0 + rows) as isize;
    // the colours of the brush's disc around a point (sampled at most ~60 a side)
    let step = ((r / 30.0).ceil() as isize).max(1);
    let disc = |p: [f32; 2], rad: f32| -> Vec<([f32; 3], u8)> {
        let (cx, cy, ri) = (p[0] as isize, p[1] as isize, rad.ceil() as isize);
        let mut out = Vec::new();
        let mut dy = -ri;
        while dy <= ri {
            let mut dx = -ri;
            while dx <= ri {
                let (x, y) = (cx + dx, cy + dy);
                if (dx * dx + dy * dy) as f32 <= rad * rad && inside(x, y) {
                    let m = prior.mask[y as usize * prior.width + x as usize];
                    out.push((g.px(x as usize, y as usize), m));
                }
                dx += step;
            }
            dy += step;
        }
        out
    };
    let mean = |v: &[[f32; 3]]| {
        let n = v.len().max(1) as f32;
        let s = v.iter().fold([0f32; 3], |a, c| [a[0] + c[0], a[1] + c[1], a[2] + c[2]]);
        s.map(|x| x / n)
    };
    let rc = (r * 0.25).clamp(1.0, 6.0);
    let refs: Vec<Refs> = pts
        .iter()
        .map(|&p| {
            let all = disc(p, r);
            // what the region holds (or leaves out) within twice the brush's reach
            let around = disc(p, 2.0 * r);
            let held: Vec<[f32; 3]> = around
                .iter()
                .filter(|(_, m)| if prior.add { *m >= 230 } else { *m <= 25 })
                .map(|(c, _)| *c)
                .collect();
            let take = if held.len() >= 20.max(all.len() / 30) {
                mean(&held)
            } else {
                mean(&disc(p, rc).into_iter().map(|(c, _)| c).collect::<Vec<_>>())
            };
            let far: Vec<[f32; 3]> =
                all.iter().map(|(c, _)| *c).filter(|c| dist3(*c, take) > 1.5 * tol).collect();
            let other = (far.len() >= all.len() / 20 && far.len() >= 10)
                .then(|| mean(&far))
                .filter(|o| dist3(*o, take) > 2.0 * tol);
            Refs { take, other }
        })
        .collect();
    // each pixel's colour (3x3 median per channel: removes the noise of dark areas, keeps
    // edges) against the nearest point's colours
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
            let rf = refs[near[i] as usize];
            let mut a = 1.0 - smoothstep(0.5 * tol, 1.5 * tol, dist3(c, rf.take));
            if let Some(o) = rf.other {
                // the fraction of the way from the other colour to the taken one, for colours
                // near the line between them
                let d: [f32; 3] = std::array::from_fn(|k| rf.take[k] - o[k]);
                let dd = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
                let t = ((0..3).map(|k| (c[k] - o[k]) * d[k]).sum::<f32>() / dd).clamp(0.0, 1.0);
                let on = std::array::from_fn(|k| o[k] + t * d[k]);
                a = a.max(t * (1.0 - smoothstep(tol, 2.0 * tol, dist3(c, on))));
            }
            p[i] = a;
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
    fn fill_takes_the_connected_area_only() {
        // two dark squares on a bright background; clicking the left one takes only it
        let (w, h) = (60, 30);
        let dark =
            |x: usize, y: usize| (5..20).contains(&y) && ((5..20).contains(&x) || (35..50).contains(&x));
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| if dark(i % w, i / w) { [10u8, 10, 12] } else { [150, 160, 200] })
            .collect();
        let g = Guide { width: w, y0: 0, rgb: &rgb };
        let mut m = vec![0u8; w * h];
        fill(&mut m, w, h, true, [10.0, 10.0], 0.1, &g);
        assert_eq!(m[12 * w + 12], 255);
        assert_eq!(m[6 * w + 6], 255, "next to the corner (the median rounds the corner pixel off)");
        assert_eq!(m[12 * w + 40], 0, "the other square is not connected");
        assert_eq!(m[25 * w + 30], 0, "background");
        fill(&mut m, w, h, false, [10.0, 10.0], 0.1, &g);
        assert!(m.iter().all(|&v| v == 0));
    }

    #[test]
    fn gradients_and_lines() {
        let (w, h) = (100, 100);
        // linear from the bottom (full) to the middle (none), intersected with a full mask
        let mut m = vec![255u8; w * h];
        gradient(&mut m, w, h, Mode::Intersect, false, [50.0, 100.0], [50.0, 50.0]);
        assert!(m[99 * w + 10] > 250 && m[40 * w + 10] == 0);
        assert!((m[75 * w + 10] as i32 - 128).abs() < 10, "halfway: {}", m[75 * w + 10]);
        // radial: full in the middle, none at the radius
        let mut m = vec![0u8; w * h];
        gradient(&mut m, w, h, Mode::Add, true, [50.0, 50.0], [90.0, 50.0]);
        assert_eq!(m[50 * w + 50], 255);
        assert_eq!(m[50 * w + 95], 0);
        // a tilted line, feathered 20 px above and 5 below
        let mut m = vec![0u8; w * h];
        line(&mut m, w, h, Mode::Add, &[[90.0, 40.0], [10.0, 60.0]], 20.0, 5.0);
        assert!(m[50 * w + 50] > 230, "on the line: {}", m[50 * w + 50]);
        assert!(m[40 * w + 50] > 100 && m[40 * w + 50] < 160, "half way up the feather");
        assert_eq!(m[25 * w + 50], 0);
        assert_eq!(m[57 * w + 50], 0, "below: a shorter feather");
        assert!(m[60 * w + 5] > 245, "extended flat beyond the ends");
    }

    /// Water (smooth, blue-grey, getting darker downwards over rows 60..100) at the left, leaves
    /// (dark green, textured) at the right, and a patch of the same water colour inside the
    /// leaves at x 170..190, y 10..30.
    fn grow_scene() -> (usize, usize, Vec<u8>) {
        let (w, h) = (200, 100);
        let mut rgb = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let water = |dark: f32| [150.0 * dark, 160.0 * dark, 185.0 * dark];
                let c = if x < 100 {
                    water(if y < 60 { 1.0 } else { 1.0 - 0.5 * (y - 60) as f32 / 40.0 })
                } else if (170..190).contains(&x) && (10..30).contains(&y) {
                    water(1.0)
                } else {
                    let t = ((x * 7 + y * 13) % 5) as f32 * 12.0;
                    [30.0 + t, 70.0 + t, 25.0 + t]
                };
                let i = (y * w + x) * 3;
                rgb[i..i + 3].copy_from_slice(&c.map(|v| v as u8));
            }
        }
        (w, h, rgb)
    }

    #[test]
    fn grow_takes_the_connected_like_area() {
        let (w, h, rgb) = grow_scene();
        let guide = Guide { width: w, y0: 0, rgb: &rgb };
        let p = GrowParams { feather: 0.0, ..Default::default() };
        let mut m = vec![0u8; w * h];
        grow(&mut m, w, h, true, [30.0, 20.0], &p, &guide);
        let at = |m: &[u8], x: usize, y: usize| m[y * w + x];
        assert_eq!(at(&m, 50, 30), 255, "the water");
        assert_eq!(at(&m, 150, 50), 0, "the leaves");
        assert_eq!(at(&m, 180, 20), 0, "like it, but not connected");
        // the darker water further down: reached with more sensitivity, not with less
        let reach = |s: f32| {
            let mut m = vec![0u8; w * h];
            grow(&mut m, w, h, true, [30.0, 20.0], &GrowParams { sensitivity: s, ..p }, &guide);
            (0..h).filter(|&y| at(&m, 50, y) > 127).count()
        };
        let (low, high) = (reach(0.1), reach(1.0));
        assert!(low < high && high > 90 && low < 85, "rows reached: {low} vs {high}");
        // brightness weighted out: the whole ramp is the same water
        let mut m2 = vec![0u8; w * h];
        grow(
            &mut m2,
            w,
            h,
            true,
            [30.0, 20.0],
            &GrowParams { brightness: 0.0, sensitivity: 0.1, ..p },
            &guide,
        );
        assert!(at(&m2, 50, 95) > 127, "colour alone reaches the dark water");
        // subtract takes it out again; a click outside the image does nothing
        grow(&mut m, w, h, false, [30.0, 20.0], &p, &guide);
        assert_eq!(at(&m, 50, 30), 0);
        let before = m.clone();
        grow(&mut m, w, h, true, [-5.0, 20.0], &p, &guide);
        assert_eq!(m, before);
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
    fn push_moves_the_edge_by_its_distance() {
        // a disc of radius 20 at (50, 50)
        let (w, h) = (100, 100);
        let disc = |r: f32| -> Vec<u8> {
            (0..w * h)
                .map(|i| {
                    let (x, y) = ((i % w) as f32 + 0.5 - 50.0, (i / w) as f32 + 0.5 - 50.0);
                    if (x * x + y * y).sqrt() <= r { 255 } else { 0 }
                })
                .collect()
        };
        let mut m = disc(20.0);
        push(&mut m, w, h, 6.0, 0.0, &[]);
        let r = |m: &[u8]| (50..w).take_while(|&x| m[50 * w + x] >= 128).count() as f32;
        assert!((r(&m) - 26.0).abs() <= 1.0, "grown radius {}", r(&m));
        // diagonally too (a true distance, not a square)
        let diag = (0..50).take_while(|&k| m[(50 + k) * w + 50 + k] >= 128).count() as f32 * 2f32.sqrt();
        assert!((diag - 26.0).abs() <= 1.5, "diagonal {diag}");
        // shrinking, and a feathered edge is soft over about its width
        let mut m = disc(20.0);
        push(&mut m, w, h, -5.0, 0.0, &[]);
        assert!((r(&m) - 15.0).abs() <= 1.0, "shrunk radius {}", r(&m));
        let mut m = disc(20.0);
        push(&mut m, w, h, 6.0, 4.0, &[]);
        let soft = (50..w).filter(|&x| (20..235).contains(&m[50 * w + x])).count();
        assert!((2..=5).contains(&soft), "feathered pixels {soft}");
        // nothing to grow from: unchanged
        let mut e = vec![0u8; w * h];
        push(&mut e, w, h, 5.0, 2.0, &[]);
        assert!(e.iter().all(|&v| v == 0));
        // limited to a box over the right half: only there does the edge move
        let mut m = disc(20.0);
        push(&mut m, w, h, 6.0, 0.0, &[[50.0, 0.0], [100.0, 0.0], [100.0, 100.0], [50.0, 100.0]]);
        assert!((r(&m) - 26.0).abs() <= 1.0, "right side grown: {}", r(&m));
        let left = (0..50).rev().take_while(|&x| m[50 * w + x] >= 128).count() as f32;
        assert!((left - 20.0).abs() <= 1.0, "left side as it was: {left}");
        // a freehand (triangle) area that misses the edge changes nothing
        let before = disc(20.0);
        let mut m = before.clone();
        push(&mut m, w, h, 6.0, 0.0, &[[2.0, 2.0], [12.0, 2.0], [2.0, 12.0]]);
        assert_eq!(m, before);
    }

    #[test]
    fn sampling_at_the_start_takes_only_that_colour() {
        // bright gaps in a dark canopy; a stroke starting in a gap and crossing the canopy
        // adds the gaps, not the canopy
        let (w, h) = (120, 40);
        let gap = |x: usize, y: usize| (x / 10).is_multiple_of(2) && (12..28).contains(&y);
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| if gap(i % w, i / w) { [150u8, 160, 200] } else { [15, 18, 15] })
            .collect();
        let g = Guide { width: w, y0: 0, rgb: &rgb };
        let s = Stroke { sample_start: true, ..stroke(true, true, vec![[5.0, 20.0], [115.0, 20.0]]) };
        let mut m = vec![0u8; w * h];
        apply(&mut m, w, h, &s, Some(&g));
        assert!(m[20 * w + 45] > 200, "a gap far along the stroke: {}", m[20 * w + 45]);
        assert!(m[20 * w + 55] < 40, "canopy between gaps: {}", m[20 * w + 55]);
    }

    #[test]
    fn snapping_on_the_edge_takes_what_the_region_holds() {
        // sky (x < 100) and trees (x >= 104), with a blend band at x 100..104; the region
        // already holds the sky left of x = 70. A stroke centred on the edge takes the sky up to
        // the trees, the band partly, and no trees; centred there with an empty region, it can't
        // tell which side is meant
        let (w, h) = (200, 100);
        let sky = [140.0f32, 150.0, 190.0];
        let tree = [20.0f32, 30.0, 22.0];
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let t = (((i % w) as f32 - 100.0) / 4.0).clamp(0.0, 1.0);
                std::array::from_fn::<u8, 3, _>(|k| (sky[k] + (tree[k] - sky[k]) * t) as u8)
            })
            .collect();
        let g = Guide { width: w, y0: 0, rgb: &rgb };
        let held: Vec<u8> = (0..w * h).map(|i| if i % w < 70 { 255 } else { 0 }).collect();
        let on_edge = vec![[101.0, 10.0], [101.0, 90.0]];
        let mut m = held.clone();
        apply(&mut m, w, h, &stroke(true, true, on_edge.clone()), Some(&g));
        assert!(m[50 * w + 90] > 245, "the sky next to the region: {}", m[50 * w + 90]);
        assert!(m[50 * w + 97] > 220, "up to the band: {}", m[50 * w + 97]);
        assert!((60..200).contains(&m[50 * w + 102]), "the band, partly: {}", m[50 * w + 102]);
        assert!(m[50 * w + 108] < 15, "no trees: {}", m[50 * w + 108]);
        // subtracting from a region holding the trees: the trees' own colour decides
        let trees: Vec<u8> = (0..w * h).map(|i| if i % w >= 104 { 255 } else { 0 }).collect();
        let mut m = trees.clone();
        let mut s = stroke(false, true, on_edge);
        s.radius = 40.0;
        apply(&mut m, w, h, &s, Some(&g));
        assert_eq!(m[50 * w + 120], 255, "the trees stay");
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
        Stroke { add, radius: 20.0, snap, tolerance: 0.1, sample_start: false, points }
    }
}
