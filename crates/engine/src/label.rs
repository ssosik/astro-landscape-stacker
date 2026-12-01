//! Connected components (`cv2.connectedComponents[WithStats]`), and the distance transform
//! (`cv2.distanceTransform(DIST_L2, 3)`), both with OpenCV's results.

use crate::plane::{Mask, Plane};

pub struct Components {
    /// 0 = background; components are 1..n.
    pub labels: Plane<u32>,
    /// Number of labels including the background (OpenCV's `n`).
    pub n: usize,
    /// Per label (index 0 is the background).
    pub stats: Vec<Stats>,
}

impl Components {
    /// Mask of the pixels whose label satisfies `keep[label]`.
    pub fn select(&self, keep: &[bool]) -> Mask {
        self.labels.map(|l| keep[l as usize])
    }

    /// Mask of components touching the top row (`np.isin(lab, unique(lab[0]) - {0})`).
    pub fn touching_top(&self) -> Mask {
        let mut keep = vec![false; self.n];
        for &l in self.labels.row(0) {
            if l != 0 {
                keep[l as usize] = true;
            }
        }
        self.select(&keep)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
    pub area: usize,
}

/// Label the set pixels of `m`, with 4- or 8-connectivity. Labels are numbered in raster
/// order of each component's first pixel.
pub fn components(m: &Mask, connectivity: u8) -> Components {
    assert!(connectivity == 4 || connectivity == 8);
    let (w, h) = (m.width, m.height);
    let mut lab = vec![0u32; w * h];
    let mut parent: Vec<u32> = vec![0];
    for y in 0..h {
        for x in 0..w {
            if !m.data[y * w + x] {
                continue;
            }
            let mut l = 0u32;
            let see = |n: u32, l: &mut u32, parent: &mut Vec<u32>| {
                if n != 0 {
                    *l = if *l == 0 { n } else { union(parent, *l, n) };
                }
            };
            if x > 0 {
                see(lab[y * w + x - 1], &mut l, &mut parent);
            }
            if y > 0 {
                see(lab[(y - 1) * w + x], &mut l, &mut parent);
                if connectivity == 8 {
                    if x > 0 {
                        see(lab[(y - 1) * w + x - 1], &mut l, &mut parent);
                    }
                    if x + 1 < w {
                        see(lab[(y - 1) * w + x + 1], &mut l, &mut parent);
                    }
                }
            }
            if l == 0 {
                l = parent.len() as u32;
                parent.push(l);
            }
            lab[y * w + x] = l;
        }
    }
    // resolve to consecutive final labels in raster order
    let mut fin = vec![0u32; parent.len()];
    let mut n = 1u32;
    let mut stats = vec![Stats::default()];
    let mut bbox: Vec<(usize, usize, usize, usize)> = vec![(0, 0, 0, 0)];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if lab[i] == 0 {
                continue;
            }
            let r = find(&mut parent, lab[i]) as usize;
            if fin[r] == 0 {
                fin[r] = n;
                n += 1;
                stats.push(Stats::default());
                bbox.push((x, y, x, y));
            }
            let f = fin[r];
            lab[i] = f;
            let s = &mut stats[f as usize];
            s.area += 1;
            let b = &mut bbox[f as usize];
            b.0 = b.0.min(x);
            b.1 = b.1.min(y);
            b.2 = b.2.max(x);
            b.3 = b.3.max(y);
        }
    }
    for (s, b) in stats.iter_mut().zip(&bbox).skip(1) {
        (s.left, s.top, s.width, s.height) = (b.0, b.1, b.2 - b.0 + 1, b.3 - b.1 + 1);
    }
    let bg = m.len() - stats.iter().skip(1).map(|s| s.area).sum::<usize>();
    stats[0] = Stats { left: 0, top: 0, width: w, height: h, area: bg };
    Components { labels: Plane::from_vec(w, h, lab), n: n as usize, stats }
}

/// `cv2.distanceTransform(src, DIST_L2, 3)`: for each set pixel of `m`, the 3x3 chamfer
/// distance (a = 0.955, b = 1.3693, in OpenCV's 16-bit fixed point) to the nearest clear
/// pixel; clear pixels are 0. Pixels outside the image are not clear.
pub fn distance_l2_3(m: &Mask) -> Plane<f32> {
    const SHIFT: i32 = 16;
    let hv = (0.955f64 * (1 << SHIFT) as f64).round_ties_even() as i64;
    let diag = (1.3693f64 * (1 << SHIFT) as f64).round_ties_even() as i64;
    let far: i64 = i64::MAX / 4;
    let (w, h) = (m.width, m.height);
    // padded buffer with a 1-pixel "far" border
    let pw = w + 2;
    let mut t = vec![far; pw * (h + 2)];
    for y in 0..h {
        let ty = (y + 1) * pw;
        for x in 0..w {
            let j = ty + x + 1;
            if !m.data[y * w + x] {
                t[j] = 0;
            } else {
                let v =
                    (t[j - pw - 1] + diag).min(t[j - pw] + hv).min(t[j - pw + 1] + diag).min(t[j - 1] + hv);
                t[j] = v;
            }
        }
    }
    let scale = 1.0f32 / (1 << SHIFT) as f32;
    let mut out = vec![0f32; w * h];
    for y in (0..h).rev() {
        let ty = (y + 1) * pw;
        for x in (0..w).rev() {
            let j = ty + x + 1;
            let mut v = t[j];
            if v > hv {
                v = v
                    .min(t[j + pw + 1] + diag)
                    .min(t[j + pw] + hv)
                    .min(t[j + pw - 1] + diag)
                    .min(t[j + 1] + hv);
                t[j] = v;
            }
            out[y * w + x] = (v as f64 * scale as f64) as f32;
        }
    }
    Plane::from_vec(w, h, out)
}

fn find(parent: &mut [u32], mut a: u32) -> u32 {
    while parent[a as usize] != a {
        parent[a as usize] = parent[parent[a as usize] as usize];
        a = parent[a as usize];
    }
    a
}

fn union(parent: &mut [u32], a: u32, b: u32) -> u32 {
    let (ra, rb) = (find(parent, a), find(parent, b));
    let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
    parent[hi as usize] = lo;
    lo
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chamfer_distances() {
        // one clear pixel in the middle of a 5x5 field
        let mut m = Mask::filled(5, 5, true);
        m.set(2, 2, false);
        let d = distance_l2_3(&m);
        let q = |v: f64| ((v * 65536.0).round() / 65536.0) as f32;
        assert_eq!(d.get(2, 2), 0.0);
        assert_eq!(d.get(3, 2), q(62587.0 / 65536.0));
        assert_eq!(d.get(3, 3), q(89738.0 / 65536.0));
        assert_eq!(d.get(4, 2), q(2.0 * 62587.0 / 65536.0));
        assert_eq!(d.get(4, 3), q((62587.0 + 89738.0) / 65536.0));
    }

    #[test]
    fn four_vs_eight_connectivity() {
        let m = from_str(&["#.#", ".#.", "#.#"]);
        let c4 = components(&m, 4);
        assert_eq!(c4.n, 6);
        let c8 = components(&m, 8);
        assert_eq!(c8.n, 2);
        assert_eq!(c8.stats[1].area, 5);
        assert_eq!((c8.stats[1].width, c8.stats[1].height), (3, 3));
    }

    fn from_str(rows: &[&str]) -> Mask {
        let w = rows[0].len();
        Mask::from_vec(w, rows.len(), rows.iter().flat_map(|r| r.chars().map(|c| c == '#')).collect())
    }

    #[test]
    fn u_shape_merges_and_labels_in_raster_order() {
        let m = from_str(&["#.#.#", "#.#..", "###.."]);
        let c = components(&m, 4);
        assert_eq!(c.n, 3);
        assert_eq!(c.labels.get(0, 0), 1);
        assert_eq!(c.labels.get(2, 0), 1);
        assert_eq!(c.labels.get(4, 0), 2);
        assert_eq!(c.stats[1].area, 7);
        assert_eq!(c.stats[0].area, 15 - 8);
        assert_eq!(c.touching_top().count(), 8);
    }
}
