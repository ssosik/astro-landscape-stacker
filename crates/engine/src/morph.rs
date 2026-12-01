//! Binary morphology with OpenCV semantics: `cv2.dilate` / `cv2.erode` /
//! `cv2.morphologyEx(MORPH_OPEN)` with rectangular or `MORPH_ELLIPSE` structuring elements,
//! default anchor (the kernel centre, `size / 2`), and the default border (pixels outside the
//! image never affect the result).

use rayon::prelude::*;

use crate::plane::Mask;

/// A structuring element as rows of horizontal spans, relative to the anchor.
#[derive(Clone, Debug, PartialEq)]
pub struct Kernel {
    /// (dy, dx0, dx1): offsets dy, dx0..=dx1 are in the element.
    pub rows: Vec<(isize, isize, isize)>,
}

impl Kernel {
    /// `cv2.getStructuringElement(MORPH_ELLIPSE, (w, h))`.
    pub fn ellipse(w: usize, h: usize) -> Self {
        let r = (h / 2) as isize;
        let c = (w / 2) as isize;
        let inv_r2 = if r > 0 { 1.0 / (r * r) as f64 } else { 0.0 };
        let mut rows = Vec::new();
        for i in 0..h as isize {
            let dy = i - r;
            if dy.abs() <= r {
                // saturate_cast<int>(double) rounds to nearest, ties to even
                let dx = (c as f64 * (((r * r - dy * dy) as f64) * inv_r2).sqrt()).round_ties_even() as isize;
                let j1 = (c - dx).max(0);
                let j2 = (c + dx + 1).min(w as isize);
                if j2 > j1 {
                    // columns j1..j2 relative to anchor c; rows relative to anchor r
                    rows.push((dy, j1 - c, j2 - 1 - c));
                }
            }
        }
        Self { rows }
    }

    /// `np.ones((h, w))` / `MORPH_RECT`.
    pub fn rect(w: usize, h: usize) -> Self {
        let (ax, ay) = ((w / 2) as isize, (h / 2) as isize);
        let rows = (0..h as isize).map(|i| (i - ay, -ax, w as isize - 1 - ax)).collect();
        Self { rows }
    }
}

impl Kernel {
    /// (dy0, dy1, dx0, dx1) if the element is a full rectangle (every row the same span).
    fn as_rect(&self) -> Option<(isize, isize, isize, isize)> {
        let (_, x0, x1) = *self.rows.first()?;
        let contiguous = self.rows.windows(2).all(|r| r[1].0 == r[0].0 + 1);
        (contiguous && self.rows.iter().all(|r| r.1 == x0 && r.2 == x1))
            .then(|| (self.rows[0].0, self.rows.last().unwrap().0, x0, x1))
    }
}

pub fn dilate(m: &Mask, k: &Kernel) -> Mask {
    morph(m, k, true)
}

pub fn erode(m: &Mask, k: &Kernel) -> Mask {
    morph(m, k, false)
}

/// Grey-level dilation of a float plane with a `kw x kh` rectangle (`cv2.dilate(src,
/// np.ones((kh, kw)))`): the maximum over the window, ignoring pixels outside the image.
pub fn max_filter(src: &crate::plane::Plane<f32>, kw: usize, kh: usize) -> crate::plane::Plane<f32> {
    let (w, h) = (src.width, src.height);
    let (ax, ay) = ((kw / 2) as isize, (kh / 2) as isize);
    let mut tmp = vec![0f32; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let row = src.row(y);
        for (x, o) in out.iter_mut().enumerate() {
            let lo = (x as isize - ax).max(0) as usize;
            let hi = ((x as isize - ax + kw as isize - 1).min(w as isize - 1)) as usize;
            *o = row[lo..=hi].iter().copied().fold(f32::NEG_INFINITY, f32::max);
        }
    });
    let mut data = vec![0f32; w * h];
    data.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let lo = (y as isize - ay).max(0) as usize;
        let hi = ((y as isize - ay + kh as isize - 1).min(h as isize - 1)) as usize;
        out.copy_from_slice(&tmp[lo * w..(lo + 1) * w]);
        for sy in lo + 1..=hi {
            for (o, v) in out.iter_mut().zip(&tmp[sy * w..(sy + 1) * w]) {
                *o = o.max(*v);
            }
        }
    });
    crate::plane::Plane::from_vec(w, h, data)
}

fn morph(m: &Mask, k: &Kernel, dilate: bool) -> Mask {
    if let Some(r) = k.as_rect() {
        return morph_rect(m, r, dilate);
    }
    let (w, h) = (m.width as isize, m.height as isize);
    let p = prefix(m);
    let mut out = vec![false; m.len()];
    out.par_chunks_mut(w as usize).enumerate().for_each(|(y, orow)| {
        let y = y as isize;
        for (x, o) in orow.iter_mut().enumerate() {
            let x = x as isize;
            let mut res = !dilate; // erode: true until a clear pixel is seen
            for &(dy, x0, x1) in &k.rows {
                let sy = y + dy;
                if sy < 0 || sy >= h {
                    continue;
                }
                let lo = (x + x0).max(0);
                let hi = (x + x1).min(w - 1);
                if lo > hi {
                    continue;
                }
                let base = sy as usize * (w as usize + 1);
                let cnt = p[base + hi as usize + 1] - p[base + lo as usize];
                if dilate && cnt > 0 {
                    res = true;
                    break;
                }
                if !dilate && cnt as isize != hi - lo + 1 {
                    res = false;
                    break;
                }
            }
            *o = res;
        }
    });
    Mask::from_vec(m.width, m.height, out)
}

/// Rectangular erode/dilate, separably: rows with row prefix sums, then columns with column
/// prefix sums; O(1) per pixel whatever the size. Out-of-image pixels are ignored, as above.
fn morph_rect(m: &Mask, (dy0, dy1, dx0, dx1): (isize, isize, isize, isize), dilate: bool) -> Mask {
    let (w, h) = (m.width, m.height);
    let test = |cnt: u32, lo: isize, hi: isize| if dilate { cnt > 0 } else { cnt as isize == hi - lo + 1 };
    // horizontal pass
    let p = prefix(m);
    let mut tmp = vec![false; w * h];
    tmp.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let base = y * (w + 1);
        for (x, o) in out.iter_mut().enumerate() {
            let lo = (x as isize + dx0).max(0);
            let hi = (x as isize + dx1).min(w as isize - 1);
            *o = if lo > hi {
                !dilate
            } else {
                test(p[base + hi as usize + 1] - p[base + lo as usize], lo, hi)
            };
        }
    });
    // vertical pass: column prefix sums, row by row (vectorises over x)
    let mut col = vec![0u32; w * (h + 1)];
    for y in 0..h {
        let (prev, next) = col.split_at_mut((y + 1) * w);
        let prev = &prev[y * w..];
        for x in 0..w {
            next[x] = prev[x] + tmp[y * w + x] as u32;
        }
    }
    let mut out = vec![false; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, orow)| {
        let lo = (y as isize + dy0).max(0);
        let hi = (y as isize + dy1).min(h as isize - 1);
        for (x, o) in orow.iter_mut().enumerate() {
            *o = if lo > hi {
                !dilate
            } else {
                test(col[(hi as usize + 1) * w + x] - col[lo as usize * w + x], lo, hi)
            };
        }
    });
    Mask::from_vec(w, h, out)
}

/// `MORPH_OPEN`: erode then dilate with the same element.
pub fn open(m: &Mask, k: &Kernel) -> Mask {
    dilate(&erode(m, k), k)
}

/// Per-row prefix sums of set pixels: `p[y * (w + 1) + x]` = set pixels in row y before x.
fn prefix(m: &Mask) -> Vec<u32> {
    let w = m.width;
    let mut p = vec![0u32; (w + 1) * m.height];
    p.par_chunks_mut(w + 1).enumerate().for_each(|(y, pr)| {
        let row = m.row(y);
        for x in 0..w {
            pr[x + 1] = pr[x] + row[x] as u32;
        }
    });
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_does_not_erode() {
        let m = from_str(&["###", "###"]);
        assert_eq!(erode(&m, &Kernel::rect(3, 3)), m);
    }

    #[test]
    fn ellipse_13_has_expected_shape() {
        // cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (13, 13)).sum(axis=1)
        let k = Kernel::ellipse(13, 13);
        let widths: Vec<isize> = k.rows.iter().map(|r| r.2 - r.1 + 1).collect();
        assert_eq!(widths, vec![1, 7, 9, 11, 13, 13, 13, 13, 13, 11, 9, 7, 1]);
    }

    #[test]
    fn ellipse_matches_opencv_5x5() {
        // cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (5, 5))
        let k = Kernel::ellipse(5, 5);
        assert_eq!(k.rows, vec![(-2, 0, 0), (-1, -2, 2), (0, -2, 2), (1, -2, 2), (2, 0, 0)]);
    }

    #[test]
    fn even_kernel_uses_opencv_anchor() {
        // 2x2 element with anchor (1, 1): offsets {-1, 0} in x and y
        let m = from_str(&["....", ".#..", "....", "...."]);
        assert_eq!(to_str(&dilate(&m, &Kernel::rect(2, 2))), vec!["....", ".##.", ".##.", "...."]);
    }

    fn from_str(rows: &[&str]) -> Mask {
        let w = rows[0].len();
        Mask::from_vec(w, rows.len(), rows.iter().flat_map(|r| r.chars().map(|c| c == '#')).collect())
    }

    #[test]
    fn max_filter_window() {
        let src = crate::plane::Plane::from_vec(5, 1, vec![1.0, 5.0, 2.0, 0.0, 3.0]);
        assert_eq!(max_filter(&src, 3, 1).data, vec![5.0, 5.0, 5.0, 3.0, 3.0]);
    }

    #[test]
    fn open_removes_specks_keeps_blocks() {
        let m = from_str(&["#.....", "...###", "...###", "...###"]);
        assert_eq!(to_str(&open(&m, &Kernel::rect(3, 3))), vec!["......", "...###", "...###", "...###"]);
    }

    #[test]
    fn rect_fast_path_matches_row_spans() {
        // compare the separable path against the general one on a pseudo-random mask
        let (w, h) = (37, 29);
        let mut seed = 5u32;
        let m = Mask::from_vec(
            w,
            h,
            (0..w * h)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 28) < 11
                })
                .collect(),
        );
        for (kw, kh) in [(3, 3), (7, 5), (15, 15), (2, 2), (61, 3)] {
            let k = Kernel::rect(kw, kh);
            let general = |dil: bool| {
                // force the general path with an equivalent element that isn't flagged as a rect
                let mut rows = k.rows.clone();
                rows.reverse();
                morph(&m, &Kernel { rows }, dil)
            };
            assert_eq!(dilate(&m, &k), general(true), "dilate {kw}x{kh}");
            assert_eq!(erode(&m, &k), general(false), "erode {kw}x{kh}");
        }
    }

    fn to_str(m: &Mask) -> Vec<String> {
        (0..m.height).map(|y| m.row(y).iter().map(|&b| if b { '#' } else { '.' }).collect()).collect()
    }
}
