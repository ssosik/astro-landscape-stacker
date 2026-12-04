//! JSON types of the astro-landscape-stacker HTTP API (see `server::api` for the routes), shared by the
//! server and the browser UI. Plain serde types only, so they compile for wasm32 too.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use adjust::framing::Framing;
pub use adjust::{Curve, Detail, Ghs, Hsl, Params, StarView, Stars, Tone, ToneCurve};

/// The viewer's layers, by name.
pub const LAYERS: &[&str] = &["result", "sky", "ground", "matte", "skycount"];

/// Long edge of the preview proxy (image and region masks).
pub const PROXY_EDGE: usize = 2048;

/// One adjustment layer: settings applied through a region's mask, or to the whole image.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct AdjustLayer {
    pub id: String,
    /// The region (`None`: the whole image).
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub params: Params,
    /// The layer's own stretch, replacing the project's within its region (`None`: the
    /// project's).
    #[serde(default)]
    pub tone: Option<Tone>,
}

/// The stack's colours (`GET /api/projects/{id}/color`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ColorInfo {
    /// The description of the source's ICC profile, when it has a usable one (else the working
    /// colours are sRGB's).
    pub source: Option<String>,
}

/// `POST …/regions/{rid}/edits`: one edit of a region's mask. Coordinates are full-resolution
/// image pixels.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Edit {
    Stroke(Stroke),
    /// Click-select: the connected pixels around `point` within `tolerance` of its colour.
    Fill(Fill),
    /// Click-grow: the connected pixels like the area around `point`, by brightness, colour,
    /// hue and texture, with a soft edge.
    Grow(Grow),
    /// Push the region's edge out (or in) by a distance, optionally only inside an area, and
    /// have other regions give up what it gains.
    Push(Push),
    Gradient(Gradient),
    /// A band along a polyline, feathered above and below it (the horizon line tool).
    Line(Line),
    /// Combine with another region's current mask (kept up to date when that region changes).
    Region(RegionRef),
}

/// What a client receives over a project's event stream (`GET …/events`, WebSocket).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Event {
    /// A log line, `t` seconds after the job started.
    Log { t: f64, message: String },
    /// The stage the pipeline is in and the estimated fraction done.
    Progress { stage: String, fraction: f32 },
    /// The job's state changed.
    Status { state: JobState, error: Option<String> },
}

/// The colour space of an export.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ExportSpace {
    #[default]
    Srgb,
    DisplayP3,
    /// The stack's own profile (its source TIFFs'); sRGB when it has none.
    Source,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Fill {
    pub add: bool,
    pub point: [f32; 2],
    #[serde(default = "default_tolerance")]
    pub tolerance: f32,
}

/// `POST /api/local/pick` (the folder chosen, `None` if cancelled) and
/// `PUT /api/projects/{id}/source` (the folder to read frames from; `None`: uploads again).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FolderPath {
    #[serde(default)]
    pub path: Option<String>,
}

/// An uploaded frame (or a partial upload).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FrameFile {
    pub name: String,
    pub size: u64,
    pub complete: bool,
    /// Exposure, ISO, capture time, ... (read when the upload completed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<FrameMeta>,
}

/// Frame metadata: exposure, aperture, ISO, focal length, capture time, camera and lens.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FrameMeta {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    /// Exposure time in seconds (EXIF ExposureTime: on Sony bulb exposures this is the real
    /// duration, while the maker note says 30 s).
    pub exposure_s: Option<f64>,
    pub aperture: Option<f64>,
    pub iso: Option<u32>,
    pub focal_mm: Option<f64>,
    /// Capture time, `YYYY-MM-DDTHH:MM:SS[.fff][±HH:MM]` (local time as the camera recorded it).
    pub taken: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Gradient {
    #[serde(default)]
    pub mode: Mode,
    pub shape: Shape,
    pub from: [f32; 2],
    pub to: [f32; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Grow {
    pub add: bool,
    pub point: [f32; 2],
    #[serde(default)]
    pub params: GrowParams,
}

/// How a grow judges likeness: weights 0..1 of each measure, its reach and its edge.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GrowParams {
    /// 0 (only very close) .. 1 (far-reaching).
    pub sensitivity: f32,
    pub brightness: f32,
    /// The colour whatever its brightness.
    pub colour: f32,
    pub hue: f32,
    /// Smooth vs textured.
    pub texture: f32,
    /// Edge softness, image pixels.
    pub feather: f32,
}

impl Default for GrowParams {
    fn default() -> Self {
        Self { sensitivity: 0.5, brightness: 1.0, colour: 0.5, hue: 0.5, texture: 0.5, feather: 4.0 }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Job {
    pub state: JobState,
    pub queued_at: f64,
    pub started_at: Option<f64>,
    pub finished_at: Option<f64>,
    /// 0..1, from the stage the pipeline is in.
    pub progress: f32,
    pub stage: String,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    /// The server stopped while the job was queued or running.
    Interrupted,
}

impl JobState {
    pub fn active(self) -> bool {
        matches!(self, JobState::Queued | JobState::Running)
    }
}

/// One level of a tile pyramid.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Level {
    pub width: usize,
    pub height: usize,
    pub columns: usize,
    pub rows: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Line {
    #[serde(default)]
    pub mode: Mode,
    /// At least two points; the line is extended flat beyond its ends.
    pub points: Vec<[f32; 2]>,
    /// Feather distances in pixels: full strength on the line, none this far above / below.
    pub above: f32,
    pub below: f32,
}

/// `GET /api/local`: what this server can do with the computer's own files.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct LocalInfo {
    /// Projects can read their frames from a local folder (`…/source`, `/api/local/pick`).
    pub folders: bool,
}

/// How a region's mask tile is rendered for the overlay (`?as=` on the tile URL): an 8-bit
/// grey+alpha PNG whose alpha is the region, its inverse, or its outline.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum MaskView {
    #[default]
    Inside,
    Outside,
    Edge,
}

impl MaskView {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inside => "inside",
            Self::Outside => "outside",
            Self::Edge => "edge",
        }
    }
}

/// How an edit's values `a` (0..1) combine with the mask `v`.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// `max(v, a)`
    #[default]
    Add,
    /// `min(v, 1 - a)`
    Subtract,
    /// `v * a`: keep only the part of the region where the edit is
    Intersect,
}

/// `POST …/regions`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NewRegion {
    pub name: String,
    pub kind: RegionKind,
    /// Defaults to the kind's colour.
    #[serde(default)]
    pub color: Option<String>,
    pub from: RegionSource,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created: f64,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub job: Option<Job>,
    /// When the uploaded raws will be deleted (2 hours after a stack finishes).
    #[serde(default)]
    pub raws_delete_after: Option<f64>,
    /// When they were deleted (a new stack then needs a new upload).
    #[serde(default)]
    pub raws_deleted_at: Option<f64>,
    /// Metadata of each uploaded frame, by file name.
    #[serde(default)]
    pub frame_meta: BTreeMap<String, FrameMeta>,
    /// Regions of the stacked image, for per-region adjustments (M3).
    #[serde(default)]
    pub regions: Vec<Region>,
    /// Adjustment layers, applied in order (M4).
    #[serde(default)]
    pub adjust: Vec<AdjustLayer>,
    /// The stretch to display values, after the layers (M4).
    #[serde(default)]
    pub tone: Tone,
    /// Stars handled on their own (M4).
    #[serde(default)]
    pub stars: Stars,
    /// Straighten and crop, applied last by the export (M4).
    #[serde(default)]
    pub framing: Framing,
    /// A folder whose frames are stacked where they are, instead of uploaded copies (the
    /// desktop app); nothing in it is ever written or deleted.
    #[serde(default)]
    pub source: Option<String>,
}

impl Project {
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.state.active())
    }
}

/// The header of `…/proxy`: a reduced copy of the stack for previews. The body follows it:
/// `width * height * 3` little-endian f16 linear values, interleaved RGB.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProxyInfo {
    pub width: usize,
    pub height: usize,
    pub stretch: adjust::Stretch,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Push {
    /// Image pixels: > 0 grows the region, < 0 shrinks it.
    pub amount: f32,
    /// Softness of the new edge, image pixels.
    #[serde(default = "default_push_feather")]
    pub feather: f32,
    /// A closed outline (a box or a freehand shape) limiting the push; empty: everywhere.
    #[serde(default)]
    pub area: Vec<[f32; 2]>,
    /// Regions that give up what this one gains: each gets a live Subtract of this region
    /// (when it doesn't have one yet). Applied when the edit is made, not on replay.
    #[serde(default)]
    pub into: Vec<String>,
}

/// A tile pyramid (`…/tiles/{layer}/info.json`): level 0 is full resolution, each further level
/// half the size; tiles are `tile` px square, smaller at the right and bottom edges.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PyramidInfo {
    pub width: usize,
    pub height: usize,
    pub tile: usize,
    /// "jpg" or "png".
    pub format: String,
    pub levels: Vec<Level>,
}

/// A region of the stacked image: a full-resolution 8-bit mask (255 = inside) stored by the
/// server, with a tile pyramid on the same grid as the result's.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Region {
    pub id: String,
    pub name: String,
    pub kind: RegionKind,
    /// Overlay colour, `#rrggbb`.
    pub color: String,
    /// When the mask last changed (tile URLs carry it, so cached tiles are replaced).
    pub version: f64,
    /// Detected automatically (`RegionSource::Detect`): rebuilt after every new stack.
    #[serde(default)]
    pub auto: bool,
    /// Edits (brush strokes, fills, gradients, lines) applied on top of the starting mask; they
    /// can be undone one by one, and are applied again when a detected region is rebuilt.
    #[serde(default, alias = "strokes")]
    pub edits: usize,
    /// Regions whose masks this one's edits use (`Edit::Region`).
    #[serde(default)]
    pub uses: Vec<String>,
    /// Undone edits that can be applied again (until a new edit).
    #[serde(default)]
    pub redo: usize,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RegionKind {
    Sky,
    Ground,
    Water,
    Horizon,
    Trees,
    Custom,
}

impl RegionKind {
    pub const ALL: [RegionKind; 6] =
        [Self::Sky, Self::Ground, Self::Water, Self::Horizon, Self::Trees, Self::Custom];

    /// The default overlay colour.
    pub fn color(self) -> &'static str {
        match self {
            Self::Sky => "#4ea1ff",
            Self::Ground => "#e0a040",
            Self::Water => "#40d0c0",
            Self::Horizon => "#ff6080",
            Self::Trees => "#60d060",
            Self::Custom => "#c080ff",
        }
    }

    /// Whether the server can find this kind of region by itself.
    pub fn detectable(self) -> bool {
        matches!(self, Self::Sky | Self::Ground | Self::Water | Self::Horizon | Self::Trees)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sky => "Sky",
            Self::Ground => "Ground",
            Self::Water => "Water",
            Self::Horizon => "Horizon band",
            Self::Trees => "Trees",
            Self::Custom => "Custom",
        }
    }
}

/// `PATCH …/regions/{rid}`: fields to change.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RegionPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RegionRef {
    #[serde(default)]
    pub mode: Mode,
    /// The other region's id.
    pub region: String,
}

/// What a new region's mask starts from.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RegionSource {
    /// Found for its kind: sky (the stack's matte), ground (its inverse), water (by its
    /// reflection), horizon band (the sky near a fitted horizon line).
    Detect,
    /// Nothing selected.
    Empty,
    /// The whole image.
    Full,
}

/// Stack settings: the options of `astro-stack stack`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    pub kappa: f32,
    pub ground_tol: f64,
    pub edge: usize,
    pub level_scale: f64,
    /// Restore trails at least this long (px); None removes them.
    pub keep_streaks: Option<f64>,
    /// Composite with the binary mask blurred by this many px instead of the soft matte.
    pub hard_mask: Option<f64>,
    /// Reference frame (file name or stem); default the middle frame.
    pub reference: Option<String>,
    /// File name of a single frame for the ground (an untracked exposure); left out of the stack.
    pub ground_frame: Option<String>,
    /// File names left out of the stack.
    pub excluded: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            kappa: 3.0,
            ground_tol: 0.20,
            edge: 6,
            level_scale: 32.0,
            keep_streaks: None,
            hard_mask: None,
            reference: None,
            ground_frame: None,
            excluded: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    /// Full strength at `from`, fading to none at `to`.
    Linear,
    /// Full strength around `from`, fading to none at the distance of `to`.
    Radial,
}

/// A brush stroke.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Stroke {
    /// Add to the region (true) or subtract from it.
    pub add: bool,
    pub radius: f32,
    /// Follow the image's edges.
    #[serde(default)]
    pub snap: bool,
    /// With `snap`: how different a colour may be from the one under the centre line (0..1 on
    /// the 8-bit display scale).
    #[serde(default = "default_tolerance")]
    pub tolerance: f32,
    /// With `snap`: compare with the colour where the stroke starts, not the colour under each
    /// part of the centre line ("sample once": start on a sky gap, paint over the canopy).
    #[serde(default)]
    pub sample_start: bool,
    pub points: Vec<[f32; 2]>,
}

fn default_push_feather() -> f32 {
    2.0
}

fn default_tolerance() -> f32 {
    0.1
}

/// The proxy's size for an image of `w x h` (never larger than the image).
pub fn proxy_size(w: usize, h: usize) -> (usize, usize) {
    let s = (PROXY_EDGE as f64 / w.max(h) as f64).min(1.0);
    (((w as f64 * s).round() as usize).max(1), ((h as f64 * s).round() as usize).max(1))
}

fn yes() -> bool {
    true
}
