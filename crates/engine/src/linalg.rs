//! Small dense linear algebra: 3x3 homographies and the 8x8 systems of the ECC solver.

pub type Mat3 = [[f64; 3]; 3];

pub const IDENTITY: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

pub fn mul3(a: &Mat3, b: &Mat3) -> Mat3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

pub fn inv3(m: &Mat3) -> Option<Mat3> {
    let c = |r: usize, c: usize| {
        let (r1, r2) = ((r + 1) % 3, (r + 2) % 3);
        let (c1, c2) = ((c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = m[0][0] * c(0, 0) + m[0][1] * c(0, 1) + m[0][2] * c(0, 2);
    if det.abs() < 1e-300 {
        return None;
    }
    Some(std::array::from_fn(|i| std::array::from_fn(|j| c(j, i) / det)))
}

/// Apply a homography to a point.
pub fn apply(h: &Mat3, x: f64, y: f64) -> (f64, f64) {
    let w = h[2][0] * x + h[2][1] * y + h[2][2];
    ((h[0][0] * x + h[0][1] * y + h[0][2]) / w, (h[1][0] * x + h[1][1] * y + h[1][2]) / w)
}

/// Express a homography estimated at 1/`s_from` scale at 1/`s_to` scale
/// (`S @ H @ inv(S)` with `S = diag(k, k, 1)`, `k = s_from / s_to`).
pub fn scale_h(h: &Mat3, s_from: f64, s_to: f64) -> Mat3 {
    let k = s_from / s_to;
    let s = [[k, 0.0, 0.0], [0.0, k, 0.0], [0.0, 0.0, 1.0]];
    let si = [[1.0 / k, 0.0, 0.0], [0.0, 1.0 / k, 0.0], [0.0, 0.0, 1.0]];
    mul3(&mul3(&s, h), &si)
}

/// Inverse of an n x n row-major matrix by Gauss-Jordan elimination with partial pivoting.
pub fn invert(a: &[f64], n: usize) -> Option<Vec<f64>> {
    let mut m = a.to_vec();
    let mut inv = vec![0.0; n * n];
    for i in 0..n {
        inv[i * n + i] = 1.0;
    }
    for col in 0..n {
        let piv = (col..n).max_by(|&x, &y| m[x * n + col].abs().total_cmp(&m[y * n + col].abs()))?;
        if m[piv * n + col].abs() < 1e-300 {
            return None;
        }
        if piv != col {
            for j in 0..n {
                m.swap(piv * n + j, col * n + j);
                inv.swap(piv * n + j, col * n + j);
            }
        }
        let d = m[col * n + col];
        for j in 0..n {
            m[col * n + j] /= d;
            inv[col * n + j] /= d;
        }
        for r in 0..n {
            if r != col {
                let f = m[r * n + col];
                if f != 0.0 {
                    for j in 0..n {
                        m[r * n + j] -= f * m[col * n + j];
                        inv[r * n + j] -= f * inv[col * n + j];
                    }
                }
            }
        }
    }
    Some(inv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invert_8x8_round_trip() {
        let n = 8;
        let a: Vec<f64> =
            (0..n * n).map(|i| if i % (n + 1) == 0 { 4.0 } else { ((i * 7) % 5) as f64 * 0.3 }).collect();
        let b = invert(&a, n).unwrap();
        for i in 0..n {
            for j in 0..n {
                let v: f64 = (0..n).map(|k| a[i * n + k] * b[k * n + j]).sum();
                assert!((v - if i == j { 1.0 } else { 0.0 }).abs() < 1e-12);
            }
        }
    }

    #[test]
    fn scale_h_round_trip_and_translation() {
        let h = [[1.0, 0.01, 4.0], [0.0, 1.0, -2.0], [1e-5, 0.0, 1.0]];
        let back = scale_h(&scale_h(&h, 1.0, 8.0), 8.0, 1.0);
        for i in 0..3 {
            for j in 0..3 {
                assert!((back[i][j] - h[i][j]).abs() < 1e-12);
            }
        }
        // a translation of 4 px at full size is 0.5 px at 1/8
        assert!((scale_h(&h, 1.0, 8.0)[0][2] - 0.5).abs() < 1e-12);
        assert_eq!(inv3(&IDENTITY).unwrap(), IDENTITY);
    }
}
