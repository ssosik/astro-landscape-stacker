//! Stars, handled on their own (M4). With `separate`, the stack's star layer (made once by
//! `engine::starless`) is taken out before the adjustment layers, so sky edits (background,
//! colour, contrast) act on the starless image, and added back, processed, in linear light
//! before the stretch. With every setting at its default the result is the image unchanged.
//!
//! - **Reduce** shrinks stars without a spatial filter: each star value `x` (normalised, 1 =
//!   reference white) is scaled by `(x / (x + 0.05))^(4·reduce)`, so a star's dim halo fades far
//!   more than its bright core, and the star looks smaller.
//! - **Brightness** in stops; **saturation** about each star pixel's luminance.

use serde::{Deserialize, Serialize};

/// What the image shows (for checking the split; not saved by the server).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum StarView {
    #[default]
    All,
    Starless,
    Stars,
}

/// The star settings (`Project::stars`).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Stars {
    /// Take the stars out before the layers and add them back after.
    pub separate: bool,
    /// 0..1: shrink stars (dim halos fade more than cores).
    pub reduce: f32,
    /// Stops.
    pub brightness: f32,
    /// −1 (white) .. +1.
    pub saturation: f32,
    pub view: StarView,
}

impl Stars {
    /// A star layer pixel (normalised linear), processed.
    #[inline]
    pub fn process(&self, s: [f32; 3]) -> [f32; 3] {
        let gain = 2f32.powf(self.brightness);
        let mut s = s;
        if self.reduce > 0.0 {
            let g = 4.0 * self.reduce;
            s = s.map(|x| if x > 0.0 { x * (x / (x + 0.05)).powf(g) } else { 0.0 });
        }
        if self.saturation != 0.0 {
            let y = 0.2126 * s[0] + 0.7152 * s[1] + 0.0722 * s[2];
            let f = (1.0 + self.saturation).max(0.0);
            s = s.map(|v| (y + (v - y) * f).max(0.0));
        }
        s.map(|v| v * gain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_and_colour() {
        let s = Stars { brightness: 1.0, ..Default::default() };
        assert_eq!(s.process([0.1, 0.2, 0.3]), [0.2, 0.4, 0.6]);
        let grey = Stars { saturation: -1.0, ..Default::default() }.process([0.4, 0.2, 0.1]);
        assert!((grey[0] - grey[2]).abs() < 1e-6);
    }

    #[test]
    fn defaults_change_nothing() {
        assert_eq!(Stars::default().process([0.3, 0.2, 0.1]), [0.3, 0.2, 0.1]);
    }

    #[test]
    fn reduce_fades_halos_more_than_cores() {
        let s = Stars { reduce: 1.0, ..Default::default() };
        let (core, halo) = (s.process([1.0; 3])[0], s.process([0.05; 3])[0]);
        assert!(core > 0.8, "core kept: {core}");
        assert!(halo < 0.05 * 0.1, "halo mostly gone: {halo}");
        let half = Stars { reduce: 0.5, ..Default::default() }.process([0.05; 3])[0];
        assert!(half > halo && half < 0.05, "half way");
    }
}
