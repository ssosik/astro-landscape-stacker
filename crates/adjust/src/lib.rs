//! Per-region adjustments (milestone M4).
//!
//! This crate compiles both natively (full-resolution export on the server) and to wasm32
//! (live preview on a proxy in the browser), so the preview matches the export. It is free of
//! threads, file I/O and native-only dependencies.
//!
//! The pipeline, per pixel:
//! 1. normalise the stack's linear values: `n = (v - 0.9 bg) / top` (still linear light;
//!    1 is the reference white, the 99.8th percentile), with `bg` and `top` the display
//!    stretch the viewer tiles use. Ground darker than the sky's background comes out below 0
//!    and is kept (the stretch clips it to black at the end), so a layer can still lift it
//!    with a negative black point;
//! 2. apply the adjustment layers in order, each blended through its region's mask;
//! 3. the stretch (`tone`): black and white points, then a curve (asinh, by default
//!    `asinh(8 n) / asinh(8)`, or GHS), to 0..1.
//!
//! With no layers and the default stretch the result is exactly what the viewer tiles show.

pub mod background;
pub mod color;
pub mod detail;
pub mod framing;
pub mod refine;
pub mod stars;
pub mod tone;

pub use background::Background;
pub use color::{Hsl, ToneCurve};
pub use detail::{Coarse, Detail, Fields};
use serde::{Deserialize, Serialize};
pub use stars::{StarView, Stars};
pub use tone::{Curve, Ghs, Tone, ToneLut};

/// Where the pixels handed to `render` sit in the image: pixel `k` is at column `k % width`,
/// row `k / width` of the block, at image position `(u0 + col·du, v0 + row·dv)` (0..1 across
/// the whole image, pixel centres). Used by position-dependent settings (the background).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub width: usize,
    pub u0: f32,
    pub v0: f32,
    pub du: f32,
    pub dv: f32,
}

impl Grid {
    /// A whole image (or a band of rows `y0..` of an image `w x h`), one pixel per pixel.
    pub fn image(w: usize, h: usize, y0: usize) -> Self {
        Self {
            width: w,
            u0: 0.5 / w as f32,
            v0: (y0 as f32 + 0.5) / h as f32,
            du: 1.0 / w as f32,
            dv: 1.0 / h as f32,
        }
    }
}

/// One layer to apply: its settings and its region's mask (`None`: the whole image), the same
/// size as the image, 255 = full strength.
pub struct Layer<'a> {
    pub params: Params,
    pub mask: Option<&'a [u8]>,
    /// The layer's own stretch: within its mask it replaces the global one (blended in
    /// display space by the mask), after every layer's linear-light settings.
    pub tone: Option<Tone>,
}

/// Render rows of an image: `rgb` holds interleaved linear RGB of `count` pixels starting at
/// pixel index `start` of the image; masks are indexed by image pixel. Writes interleaved
/// display values 0..1 into `out`.
/// Everything image-wide a render needs besides the pixels.
pub struct Look<'a> {
    pub stretch: Stretch,
    pub tone: Tone,
    pub layers: &'a [Layer<'a>],
    /// The star layer (interleaved linear RGB, aligned with the pixels) and the star settings;
    /// used when `separate` is set.
    pub stars: Option<(&'a [f32], Stars)>,
    /// The fully reduced star layer (`stars::reduced_layer`), aligned the same way; without it
    /// Reduce falls back to the halo fade.
    pub stars_reduced: Option<&'a [f32]>,
    /// The block's neighbourhood fields (`block_fields`), when a layer has detail settings.
    pub fields: Option<&'a Fields>,
}

/// One layer's settings. All default to "no change".
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Params {
    /// Stops (EV): multiplies the linear values by `2^exposure`.
    pub exposure: f32,
    /// Black point, as a fraction of the reference white: subtracted, then rescaled so white
    /// stays white. Negative lifts the shadows (detail darker than the sky's background).
    pub black: f32,
    /// White balance, in stops between blue (−) and amber (+).
    pub temperature: f32,
    /// White balance, in stops between green (−) and magenta (+).
    pub tint: f32,
    /// Contrast around `pivot`, in log space: `y = pivot (Y / pivot)^(1 + contrast)` on the
    /// luminance, colour ratios kept. −1..1 sensible.
    pub contrast: f32,
    /// The contrast pivot as a fraction of the reference white; 0 means the default, 0.18.
    pub pivot: f32,
    /// −1 (grey) .. +1 (double the colour difference from grey).
    pub saturation: f32,
    /// Like saturation, but stronger on less saturated colours. −1..1.
    pub vibrance: f32,
    /// A fitted sky background to remove (first, before the other settings).
    pub background: Option<Background>,
    /// A tone curve on the brightness (after contrast).
    pub curve: ToneCurve,
    /// Hue, saturation and luminance per hue band.
    pub hsl: Hsl,
    /// Green-cast removal (SCNR, average neutral), 0..1.
    pub scnr: f32,
    /// Noise reduction, sharpening and local contrast (need the block's `Fields`).
    pub detail: Detail,
}

impl Params {
    pub fn is_identity(&self) -> bool {
        *self == Self::default()
    }
}

/// A layer's settings, precomputed for a pixel loop.
pub struct Prepared {
    curve: Option<color::CurveLut>,
    hsl: Option<Hsl>,
    scnr: f32,
    detail: Option<Detail>,
    gain: [f32; 3],
    black: f32,
    white_scale: f32,
    contrast: f32,
    pivot: f32,
    saturation: f32,
    vibrance: f32,
    background: Option<Background>,
    identity: bool,
}

impl Prepared {
    /// Apply to one normalised linear pixel (everything but the background).
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        if self.identity {
            return c;
        }
        let mut c = std::array::from_fn(|k| c[k] * self.gain[k]);
        if self.black != 0.0 {
            c = c.map(|v| ((v - self.black) * self.white_scale).max(0.0));
        }
        if self.contrast != 0.0 {
            let y = luma(c);
            if y > 0.0 {
                let ny = self.pivot * (y / self.pivot).powf(1.0 + self.contrast);
                let k = ny / y;
                c = c.map(|v| v * k);
            }
        }
        if let Some(curve) = &self.curve {
            c = curve.apply(c);
        }
        if let Some(hsl) = &self.hsl {
            c = color::apply_hsl(hsl, c);
        }
        if self.saturation != 0.0 || self.vibrance != 0.0 {
            let y = luma(c);
            let (mx, mn) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
            let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
            let f = (1.0 + self.saturation) * (1.0 + self.vibrance * (1.0 - sat)).max(0.0);
            c = c.map(|v| (y + (v - y) * f).max(0.0));
        }
        if self.scnr > 0.0 {
            c = color::scnr(c, self.scnr);
        }
        c
    }

    /// Apply to one normalised linear pixel at image position `(u, v)`.
    #[inline]
    pub fn apply_at(&self, c: [f32; 3], u: f32, v: f32) -> [f32; 3] {
        match &self.background {
            Some(bg) => self.apply(bg.apply(c, u, v)),
            None => self.apply(c),
        }
    }

    /// Everything, at pixel `k` of a block with its `fields` (detail first, after the
    /// background).
    #[inline]
    pub fn apply_full(&self, c: [f32; 3], u: f32, v: f32, k: usize, fields: Option<&Fields>) -> [f32; 3] {
        let c = match &self.background {
            Some(bg) => bg.apply(c, u, v),
            None => c,
        };
        let c = match (&self.detail, fields) {
            (Some(d), Some(f)) => detail::apply(d, f, k, c),
            _ => c,
        };
        self.apply(c)
    }

    pub fn new(p: &Params) -> Self {
        let e = 2f32.powf(p.exposure);
        // white balance as channel gains, normalised to keep the luminance of grey
        let wb = [2f32.powf(p.temperature / 2.0), 2f32.powf(-p.tint / 2.0), 2f32.powf(-p.temperature / 2.0)];
        let norm = luma(wb);
        let black = p.black.clamp(-0.2, 0.9);
        Self {
            gain: wb.map(|g| e * g / norm),
            black,
            white_scale: 1.0 / (1.0 - black),
            contrast: p.contrast.clamp(-0.95, 3.0),
            pivot: if p.pivot > 0.0 { p.pivot } else { 0.18 },
            saturation: p.saturation.max(-1.0),
            vibrance: p.vibrance,
            background: p.background,
            curve: color::CurveLut::new(&p.curve),
            hsl: (!p.hsl.is_identity()).then_some(p.hsl),
            scnr: p.scnr,
            detail: (!p.detail.is_none()).then_some(p.detail),
            identity: p.is_identity(),
        }
    }
}

/// The display stretch (`imageio::out::Stretch`): per-channel background and reference white.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct Stretch {
    pub bg: [f32; 3],
    pub top: f32,
}

/// The fields of a block `grid.width x h` (raw linear RGB, and the star layer when stars are
/// separated), `scale` image pixels per block pixel: computed from the normalised (starless)
/// input the layers see.
pub fn block_fields(
    rgb: &[f32],
    stars: Option<&[f32]>,
    stretch: &Stretch,
    h: usize,
    scale: f32,
    coarse: &Coarse,
    grid: &Grid,
) -> Fields {
    let norm = normalised(rgb, stars, stretch);
    let at =
        |k: usize| (grid.u0 + (k % grid.width) as f32 * grid.du, grid.v0 + (k / grid.width) as f32 * grid.dv);
    detail::fields(&norm, grid.width, h, scale, coarse, at)
}

/// The large-scale base for detail settings (`detail::Coarse`) from the whole image at a
/// coarse size (the proxy, and its star layer when stars are separated), `scale` image pixels
/// per proxy pixel.
pub fn coarse_fields(
    rgb: &[f32],
    stars: Option<&[f32]>,
    stretch: &Stretch,
    w: usize,
    h: usize,
    scale: f32,
) -> Coarse {
    Coarse::new(&normalised(rgb, stars, stretch), w, h, scale)
}

/// The display curve: normalised linear → 0..1.
#[inline]
pub fn display(n: f32) -> f32 {
    ((n.max(0.0) * 8.0).asinh() / 8f32.asinh()).clamp(0.0, 1.0)
}

/// Rec. 709 luminance.
#[inline]
fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// Whether any layer needs `Fields`.
pub fn needs_fields(layers: &[Layer]) -> bool {
    layers.iter().any(|l| !l.params.detail.is_none())
}

/// The input the layers see: normalised by the stretch, stars removed when separated.
fn normalised(rgb: &[f32], stars: Option<&[f32]>, stretch: &Stretch) -> Vec<f32> {
    let off = [stretch.bg[0] * 0.9, stretch.bg[1] * 0.9, stretch.bg[2] * 0.9];
    let inv_top = 1.0 / stretch.top.max(1e-12);
    rgb.iter()
        .enumerate()
        .map(|(i, &v)| {
            let n = (v - off[i % 3]).max(0.0) * inv_top;
            match stars {
                Some(s) => (n - s[i].max(0.0) * inv_top).max(0.0),
                None => n,
            }
        })
        .collect()
}

pub fn render(look: &Look, rgb: &[f32], start: usize, grid: &Grid, out: &mut [f32]) {
    let prepared: Vec<(Prepared, Option<&[u8]>)> = look
        .layers
        .iter()
        .filter(|l| !l.params.is_identity())
        .map(|l| (Prepared::new(&l.params), l.mask))
        .collect();
    let stretches: Vec<(ToneLut, Option<&[u8]>)> =
        look.layers.iter().filter_map(|l| l.tone.as_ref().map(|t| (ToneLut::new(t), l.mask))).collect();
    let stretch = &look.stretch;
    let off = [stretch.bg[0] * 0.9, stretch.bg[1] * 0.9, stretch.bg[2] * 0.9];
    let inv_top = 1.0 / stretch.top.max(1e-12);
    let lut = ToneLut::new(&look.tone);
    let stars = look.stars.filter(|(_, s)| s.separate);
    for (k, (px, o)) in rgb.as_chunks::<3>().0.iter().zip(out.as_chunks_mut::<3>().0.iter_mut()).enumerate() {
        let i = start + k;
        // not clipped at 0: a layer's negative black point can lift what is below the background
        let mut c: [f32; 3] = std::array::from_fn(|ch| (px[ch] - off[ch]) * inv_top);
        // the stars out of the way of the layers
        let star: Option<[f32; 3]> = stars.map(|(layer, _)| {
            let s: [f32; 3] = std::array::from_fn(|ch| layer[k * 3 + ch].max(0.0) * inv_top);
            c = std::array::from_fn(|ch| if c[ch] > 0.0 { (c[ch] - s[ch]).max(0.0) } else { c[ch] });
            s
        });
        let (col, row) = (k % grid.width, k / grid.width);
        let (u, v) = (grid.u0 + col as f32 * grid.du, grid.v0 + row as f32 * grid.dv);
        for (p, mask) in &prepared {
            let a = mask.map_or(1.0, |m| m[i] as f32 / 255.0);
            if a <= 0.0 {
                continue;
            }
            let adj = p.apply_full(c, u, v, k, look.fields);
            c = if a >= 1.0 { adj } else { std::array::from_fn(|ch| c[ch] + (adj[ch] - c[ch]) * a) };
        }
        // and back, processed (or shown alone); how much of the pixel is sky, not star, spares
        // the stars from the stretch's colour boost
        let mut sky = 1.0;
        if let (Some(s), Some((_, cfg))) = (star, stars) {
            let e = look
                .stars_reduced
                .filter(|e| e.len() > k * 3 + 2)
                .map(|e| std::array::from_fn(|ch| e[k * 3 + ch].max(0.0) * inv_top));
            let s = cfg.process(s, e);
            c = match cfg.view {
                StarView::All => {
                    let (ls, lc) = (luma(s).max(0.0), luma(c).max(0.0));
                    if ls > 0.0 {
                        sky = lc / (lc + ls);
                    }
                    std::array::from_fn(|ch| c[ch] + s[ch])
                }
                StarView::Starless => c,
                StarView::Stars => {
                    sky = 0.0;
                    s
                }
            };
        }
        let mut d = lut.apply_with(c, sky);
        for (l, mask) in &stretches {
            let a = mask.map_or(1.0, |m| m[i] as f32 / 255.0);
            if a <= 0.0 {
                continue;
            }
            let own = l.apply_with(c, sky);
            d = if a >= 1.0 { own } else { std::array::from_fn(|ch| d[ch] + (own[ch] - d[ch]) * a) };
        }
        *o = d;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ST: Stretch = Stretch { bg: [0.01, 0.01, 0.01], top: 0.2 };

    #[test]
    fn a_layer_stretch_replaces_the_global_one_inside_its_mask() {
        let mask = [0u8, 128, 255];
        let strong = Tone { factor: 100.0, ..Default::default() };
        let l = [Layer { params: Params::default(), mask: Some(&mask), tone: Some(strong) }];
        let px = [0.05f32; 9];
        let mut out = [0f32; 9];
        render(
            &Look {
                stretch: ST,
                tone: Tone::default(),
                layers: &l,
                stars: None,
                stars_reduced: None,
                fields: None,
            },
            &px,
            0,
            &Grid::image(3, 1, 0),
            &mut out,
        );
        let base = one([0.05; 3], &[]);
        let own = {
            let whole = [Layer { params: Params::default(), mask: None, tone: Some(strong) }];
            one([0.05; 3], &whole)
        };
        assert!(own[0] > base[0] + 0.1, "the strong stretch is brighter");
        assert_eq!(out[0], base[0], "outside: the global stretch");
        assert!((out[6] - own[0]).abs() < 1e-6, "inside: the layer's");
        assert!(
            (out[3] - (base[0] + (own[0] - base[0]) * 128.0 / 255.0)).abs() < 1e-5,
            "blended at the edge"
        );
    }

    #[test]
    fn a_negative_black_point_lifts_what_is_below_the_background() {
        // ST: background 0.01 (0.9 of it is taken off), white 0.2. Two ground pixels below the
        // background, one just above it, one well above
        let px = [0.002f32, 0.002, 0.002, 0.006, 0.006, 0.006, 0.012, 0.012, 0.012, 0.05, 0.05, 0.05];
        let draw = |layers: &[Layer]| {
            let mut out = [0f32; 12];
            let look = Look {
                stretch: ST,
                tone: Tone::default(),
                layers,
                stars: None,
                stars_reduced: None,
                fields: None,
            };
            render(&look, &px, 0, &Grid::image(4, 1, 0), &mut out);
            [out[0], out[3], out[6], out[9]]
        };
        let plain = draw(&[]);
        assert_eq!((plain[0], plain[1]), (0.0, 0.0), "below the background: black by default");
        assert!(plain[2] > 0.0 && plain[3] > plain[2]);
        let lift = [Layer { params: Params { black: -0.05, ..Default::default() }, mask: None, tone: None }];
        let lifted = draw(&lift);
        assert!(lifted[0] > 0.0 && lifted[1] > lifted[0], "lifted, darker still darker: {lifted:?}");
        assert!(lifted[2] > plain[2] && lifted[3] > plain[3]);
        // a layer without a black point leaves the picture as it was (still black below)
        let other =
            [Layer { params: Params { exposure: 0.5, ..Default::default() }, mask: None, tone: None }];
        assert_eq!(draw(&other)[0], 0.0);
    }

    #[test]
    fn black_point_and_saturation() {
        let p = Prepared::new(&Params { black: 0.1, ..Default::default() });
        assert_eq!(p.apply([0.05, 0.1, 1.0]), [0.0, 0.0, 1.0]);
        let p = Prepared::new(&Params { saturation: -1.0, ..Default::default() });
        let c = p.apply([0.4, 0.2, 0.1]);
        assert!((c[0] - c[2]).abs() < 1e-6, "grey");
        let vib = Prepared::new(&Params { vibrance: 1.0, ..Default::default() });
        let dull = vib.apply([0.3, 0.28, 0.26]);
        let vivid = vib.apply([0.4, 0.05, 0.02]);
        // the dull colour gains relatively more
        assert!((dull[0] - dull[2]) / 0.04 > (vivid[0] - vivid[2]) / 0.38);
    }

    #[test]
    fn contrast_pivots_and_keeps_ratios() {
        let p = Prepared::new(&Params { contrast: 0.5, ..Default::default() });
        let at = |y: f32| luma(p.apply([y, y, y]));
        assert!((at(0.18) - 0.18).abs() < 1e-6, "the pivot stays");
        assert!(at(0.5) > 0.5 && at(0.05) < 0.05);
        let c = p.apply([0.4, 0.2, 0.1]);
        assert!((c[0] / c[1] - 2.0).abs() < 1e-5, "ratios kept");
    }

    #[test]
    fn exposure_doubles_per_stop() {
        let p = Prepared::new(&Params { exposure: 1.0, ..Default::default() });
        assert_eq!(p.apply([0.1, 0.2, 0.3]), [0.2, 0.4, 0.6]);
    }

    #[test]
    fn masks_blend_layers() {
        let mask = [0u8, 128, 255];
        let l =
            [Layer { params: Params { exposure: 1.0, ..Default::default() }, mask: Some(&mask), tone: None }];
        let px = [0.05f32; 9];
        let mut out = [0f32; 9];
        render(
            &Look {
                stretch: ST,
                tone: Tone::default(),
                layers: &l,
                stars: None,
                stars_reduced: None,
                fields: None,
            },
            &px,
            0,
            &Grid::image(3, 1, 0),
            &mut out,
        );
        let base = one([0.05; 3], &[]);
        assert_eq!(out[0], base[0], "outside the region");
        assert!(out[3] > base[0] && out[3] < out[6], "half way at the soft edge");
        // `start` offsets into the mask
        let mut o1 = [0f32; 3];
        render(
            &Look {
                stretch: ST,
                tone: Tone::default(),
                layers: &l,
                stars: None,
                stars_reduced: None,
                fields: None,
            },
            &px[..3],
            2,
            &Grid::image(3, 1, 0),
            &mut o1,
        );
        assert_eq!(o1[0], out[6]);
    }

    #[test]
    fn no_layers_is_the_viewer_stretch() {
        // the same formula as imageio::out::Stretch::apply
        let v = 0.05f32;
        let want = ((((v - 0.009) / 0.2) * 8.0).asinh() / 8f32.asinh()).clamp(0.0, 1.0);
        assert!((one([v; 3], &[])[0] - want).abs() < 1e-5);
        let id = Layer { params: Params::default(), mask: None, tone: None };
        assert_eq!(one([v; 3], &[id]), one([v; 3], &[]));
    }

    fn one(px: [f32; 3], layers: &[Layer]) -> [f32; 3] {
        let mut out = [0f32; 3];
        render(
            &Look {
                stretch: ST,
                tone: Tone::default(),
                layers,
                stars: None,
                stars_reduced: None,
                fields: None,
            },
            &px,
            0,
            &Grid::image(3, 1, 0),
            &mut out,
        );
        out
    }

    #[test]
    fn stars_separate_from_the_layers_and_come_back() {
        // a background of 0.06 and a star adding 0.04 (raw) at pixel 1
        let px = [0.06f32, 0.06, 0.06, 0.10, 0.10, 0.10, 0.06, 0.06, 0.06];
        let star = [0.0f32, 0.0, 0.0, 0.04, 0.04, 0.04, 0.0, 0.0, 0.0];
        let dark =
            [Layer { params: Params { exposure: -2.0, ..Default::default() }, mask: None, tone: None }];
        let go = |stars: Stars, layers: &[Layer]| {
            let mut out = [0f32; 9];
            let look = Look {
                stretch: ST,
                tone: Tone::default(),
                layers,
                stars: Some((&star, stars)),
                stars_reduced: None,
                fields: None,
            };
            render(&look, &px, 0, &Grid::image(3, 1, 0), &mut out);
            out
        };
        let on = Stars { separate: true, ..Default::default() };
        assert_eq!(go(on, &[]), go(Stars::default(), &[]), "separate and back: unchanged");
        let (with, without) = (go(on, &dark), go(Stars::default(), &dark));
        assert!(with[3] > without[3] + 0.05, "the layer darkened the sky but not the star");
        assert!((with[0] - without[0]).abs() < 1e-6, "no star: the same");
        let starless = go(Stars { view: StarView::Starless, ..on }, &[]);
        assert!((starless[3] - starless[0]).abs() < 1e-6, "starless: the star is gone");
    }

    #[test]
    fn white_balance_keeps_grey_luminance_and_warms() {
        let p = Prepared::new(&Params { temperature: 1.0, ..Default::default() });
        let c = p.apply([0.5, 0.5, 0.5]);
        assert!((luma(c) - 0.5).abs() < 1e-5);
        assert!(c[0] > c[1] && c[1] > c[2], "amber: {c:?}");
        let p = Prepared::new(&Params { tint: 1.0, ..Default::default() });
        let c = p.apply([0.5, 0.5, 0.5]);
        assert!(c[1] < c[0] && (c[0] - c[2]).abs() < 1e-6, "magenta: {c:?}");
    }
}
