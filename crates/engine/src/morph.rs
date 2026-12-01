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
    /// `np.ones((h, w))` / `MORPH_RECT`.
    pub fn rect(w: usize, h: usize) -> Self {
        let (ax, ay) = ((w / 2) as isize, (h / 2) as isize);
        let rows = (0..h as isize).map(|i| (i - ay, -ax, w as isize - 1 - ax)).collect();
        Self { rows }
    }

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

fn morph(m: &Mask, k: &Kernel, dilate: bool) -> Mask {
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

pub fn dilate(m: &Mask, k: &Kernel) -> Mask {
    morph(m, k, true)
}

pub fn erode(m: &Mask, k: &Kernel) -> Mask {
    morph(m, k, false)
}

/// `MORPH_OPEN`: erode then dilate with the same element.
pub fn open(m: &Mask, k: &Kernel) -> Mask {
    dilate(&erode(m, k), k)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_str(rows: &[&str]) -> Mask {
        let w = rows[0].len();
        Mask::from_vec(w, rows.len(), rows.iter().flat_map(|r| r.chars().map(|c| c == '#')).collect())
    }

    fn to_str(m: &Mask) -> Vec<String> {
        (0..m.height).map(|y| m.row(y).iter().map(|&b| if b { '#' } else { '.' }).collect()).collect()
    }

    #[test]
    fn ellipse_matches_opencv_5x5() {
        // cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (5, 5))
        let k = Kernel::ellipse(5, 5);
        assert_eq!(k.rows, vec![(-2, 0, 0), (-1, -2, 2), (0, -2, 2), (1, -2, 2), (2, 0, 0)]);
    }

    #[test]
    fn ellipse_13_has_expected_shape() {
        // cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (13, 13)).sum(axis=1)
        let k = Kernel::ellipse(13, 13);
        let widths: Vec<isize> = k.rows.iter().map(|r| r.2 - r.1 + 1).collect();
        assert_eq!(widths, vec![1, 7, 9, 11, 13, 13, 13, 13, 13, 11, 9, 7, 1]);
    }

    #[test]
    fn open_removes_specks_keeps_blocks() {
        let m = from_str(&["#.....", "...###", "...###", "...###"]);
        assert_eq!(to_str(&open(&m, &Kernel::rect(3, 3))), vec!["......", "...###", "...###", "...###"]);
    }

    #[test]
    fn border_does_not_erode() {
        let m = from_str(&["###", "###"]);
        assert_eq!(erode(&m, &Kernel::rect(3, 3)), m);
    }

    #[test]
    fn even_kernel_uses_opencv_anchor() {
        // 2x2 element with anchor (1, 1): offsets {-1, 0} in x and y
        let m = from_str(&["....", ".#..", "....", "...."]);
        assert_eq!(to_str(&dilate(&m, &Kernel::rect(2, 2))), vec!["....", ".##.", ".##.", "...."]);
    }
}
