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

/// One frame's check against the batch (`Project::checks`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FrameCheck {
    /// Size and modification time of the file checked: a changed file is checked again.
    pub key: String,
    #[serde(default)]
    pub flags: Vec<FrameFlag>,
    /// Share of the frame brightened by light beyond the batch's usual (0..1).
    pub light: f32,
    /// Sky level per unit of exposure, relative to the night's darkest (1 = darkest).
    pub sky: f32,
    /// Stars found, relative to the batch median (1 = typical).
    pub stars: f32,
    /// Framing shift against the neighbouring frames, px of a 300 px wide outline.
    pub shift: f32,
}

/// The frame checks of a project: per frame, and whether a check runs.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct FrameChecks {
    #[serde(default)]
    pub frames: BTreeMap<String, FrameCheck>,
    #[serde(default)]
    pub running: bool,
    /// Frames looked at so far in this run, of `total`.
    #[serde(default)]
    pub done: u32,
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub error: Option<String>,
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

/// Why a frame may not belong in the stack (`FrameCheck::flags`), compared with the rest of the
/// batch.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum FrameFlag {
    /// A headlamp, car or flashlight brightens part of the frame.
    Light,
    /// A fainter local brightening: perhaps light spill, perhaps nothing.
    MaybeLight,
    /// The sky is much brighter than the night's (dusk, dawn, moonrise).
    Twilight,
    /// Nearly black: lens cap, or the lens covered.
    Dark,
    /// The framing moved against the frames around it (the tripod was bumped).
    Bumped,
    /// Fewer stars than the batch (clouds, dew, haze, or out of focus).
    FewStars,
}

impl FrameFlag {
    pub fn describe(self) -> &'static str {
        match self {
            FrameFlag::Light => "artificial light (headlamp, car, flashlight)",
            FrameFlag::MaybeLight => "perhaps a little artificial light",
            FrameFlag::Twilight => "twilight or moonlight: the sky is much brighter",
            FrameFlag::Dark => "nearly black (lens cap?)",
            FrameFlag::Bumped => "the framing moved (tripod bumped?)",
            FrameFlag::FewStars => "fewer stars (clouds, dew, haze or focus)",
        }
    }

    /// Strong enough to suggest leaving the frame out (MaybeLight is only a note).
    pub fn suggests_excluding(self) -> bool {
        self != FrameFlag::MaybeLight
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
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

/// Frame metadata: exposure, aperture, ISO, focal length, capture time, camera and lens.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
/// `POST /api/projects/{id}/frames/refresh`: how the frames changed since the project last
/// looked (a folder edited outside the app: frames exported again, added or deleted).
pub struct FrameRefresh {
    /// New in the folder.
    pub added: Vec<String>,
    /// Gone from the folder.
    pub removed: Vec<String>,
    /// Modified since the last stack started.
    pub changed: Vec<String>,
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
    /// Stopped by the user (`POST …/stack/cancel`).
    Cancelled,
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
    /// The finished stack still in `stack/` while `job` is a newer one that is queued or
    /// running, or that failed or was cancelled (a new stack replaces the old only once it
    /// succeeds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Job>,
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
    /// Each frame checked against the batch (artificial light, twilight, …), a hint for which
    /// to leave out (`POST /api/projects/{id}/frames/check`).
    #[serde(default)]
    pub checks: FrameChecks,
    /// RC Astro's tools run on the stack (`/api/projects/{id}/rc-astro`); cleared when a new
    /// stack replaces it.
    #[serde(default)]
    pub rc_astro: RcAstroState,
}

impl Project {
    /// A stack queued or running, or RC Astro's tools running on it.
    pub fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.state.active()) || self.rc_astro.running
    }

    /// The job that made the stack in `stack/`, if there is one: the last job when it finished,
    /// otherwise the finished one before it (kept while a newer stack runs, or after it failed
    /// or was cancelled).
    pub fn stack_job(&self) -> Option<&Job> {
        match &self.job {
            Some(j) if j.state == JobState::Done => Some(j),
            _ => self.previous.as_ref().filter(|j| j.state == JobState::Done),
        }
    }

    /// A stack queued or running.
    pub fn stacking(&self) -> bool {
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

/// A section of a tool's controls, in order.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RcAstroGroup {
    pub name: String,
    pub label: String,
    pub description: Option<String>,
    pub visible_if: Option<String>,
    pub params: Vec<String>,
    pub modes: Vec<String>,
}

// ---- RC Astro (BlurXTerminator, NoiseXTerminator, StarXTerminator) through its command line

/// What `GET /api/rc-astro` reports: whether the app can call RC Astro's command-line tool
/// (`rc-astro`, installed and licensed by the user; the desktop app finds it, a server only when
/// told where it is), and each tool's controls as the tool describes them.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RcAstroInfo {
    pub available: bool,
    pub cli_version: Option<String>,
    pub products: Vec<RcAstroProduct>,
    /// Why it isn't available although configured (the tool failed to run, say).
    pub error: Option<String>,
}

/// A preset: on, it fixes some parameters (`pins`) and is passed as its own flag.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RcAstroMode {
    pub flag: String,
    pub name: String,
    pub label: String,
    pub description: String,
    pub pins: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RcAstroOption {
    pub label: String,
    pub value: serde_json::Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RcAstroParam {
    pub label: String,
    /// The stable id (what conditions and modes refer to).
    pub name: String,
    /// The option on the command line; none for a control that only shows or hides others.
    pub flag: Option<String>,
    pub description: String,
    /// `float`, `int`, `bool` or `enum`.
    #[serde(rename = "type")]
    pub kind: String,
    pub precision: Option<u32>,
    pub default: serde_json::Value,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub unit: Option<String>,
    pub options: Vec<RcAstroOption>,
    pub visible_if: Option<String>,
    pub disabled_if: Option<String>,
    pub disabled_value: Option<serde_json::Value>,
}

/// One tool (`key`: `bxt`, `nxt`, `sxt`) and its parameters, from `rc-astro <key> --json`
/// (field names as the tool writes them).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RcAstroProduct {
    pub key: String,
    pub display_name: String,
    /// Licensed on this computer (only then can it run).
    pub licensed: bool,
    /// The tool's own words about its licence ("Trial license expires in 12 days.").
    pub license_message: String,
    pub parameters: Vec<RcAstroParam>,
    pub groups: Vec<RcAstroGroup>,
    pub modes: Vec<RcAstroMode>,
}

/// `POST /api/projects/{id}/rc-astro`: the tools to run on the stack. They always run in RC
/// Astro's order (BlurXTerminator on the linear stack, then NoiseXTerminator; StarXTerminator
/// last, for the star layer only).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RcAstroRun {
    pub steps: Vec<RcAstroStep>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RcAstroState {
    /// The tools the image the edits work on came from (empty: the stack as it was made).
    pub applied: Vec<RcAstroStep>,
    /// When that image last changed (a cache key for its tiles; 0: never).
    pub version: f64,
    pub running: bool,
    /// 0..1 while running.
    pub progress: f32,
    pub stage: String,
    pub error: Option<String>,
}

/// One tool to run, with the values of its parameters (by name; those left out keep the tool's
/// defaults) and at most one mode.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RcAstroStep {
    pub product: String,
    pub values: BTreeMap<String, serde_json::Value>,
    pub mode: Option<String>,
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

/// Evaluates a tool's `visibleIf` / `disabledIf` expression: names joined by `!`, `&&`, `||`
/// and parentheses; `value(name)` is a name's state (false for unknown names). A malformed
/// expression is false.
pub fn rc_astro_condition(expr: &str, value: &dyn Fn(&str) -> bool) -> bool {
    struct P<'a> {
        t: Vec<&'a str>,
        i: usize,
    }
    impl<'a> P<'a> {
        fn peek(&self) -> Option<&'a str> {
            self.t.get(self.i).copied()
        }
        fn or(&mut self, v: &dyn Fn(&str) -> bool) -> Option<bool> {
            let mut a = self.and(v)?;
            while self.peek() == Some("||") {
                self.i += 1;
                a |= self.and(v)?;
            }
            Some(a)
        }
        fn and(&mut self, v: &dyn Fn(&str) -> bool) -> Option<bool> {
            let mut a = self.not(v)?;
            while self.peek() == Some("&&") {
                self.i += 1;
                a &= self.not(v)?;
            }
            Some(a)
        }
        fn not(&mut self, v: &dyn Fn(&str) -> bool) -> Option<bool> {
            match self.peek()? {
                "!" => {
                    self.i += 1;
                    Some(!self.not(v)?)
                }
                "(" => {
                    self.i += 1;
                    let a = self.or(v)?;
                    (self.peek()? == ")").then_some(())?;
                    self.i += 1;
                    Some(a)
                }
                t if t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                    self.i += 1;
                    Some(v(t))
                }
                _ => None,
            }
        }
    }
    let mut t = Vec::new();
    let mut rest = expr.trim();
    while !rest.is_empty() {
        let n = if rest.starts_with("&&") || rest.starts_with("||") {
            2
        } else if rest.starts_with(['!', '(', ')']) {
            1
        } else {
            rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(rest.len()).max(1)
        };
        t.push(&rest[..n]);
        rest = rest[n..].trim_start();
    }
    let mut p = P { t, i: 0 };
    match p.or(value) {
        Some(v) if p.i == p.t.len() => v,
        _ => false,
    }
}

/// A parameter value's truth, as conditions see it: a bool's state, a number's being non-zero.
pub fn rc_astro_truthy(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        serde_json::Value::String(s) => !s.is_empty(),
        _ => false,
    }
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod rc_astro_tests {
    use super::*;

    #[test]
    fn a_tool_description_parses() {
        let doc = r#"{"schemaVersion":6,"key":"nxt","displayName":"NoiseXTerminator","future":1,
            "parameters":[{"label":"Denoise","name":"dn","flag":"--dn","type":"float","precision":2,
              "default":0.9,"min":0.0,"max":1.0,"visibleIf":"!csep && !fsep"},
              {"label":"Intensity/Color Separation","name":"csep","type":"bool","default":false,"guiOnly":true}],
            "groups":[{"name":"denoiseGroup","label":"Denoise","params":["dn"]}]}"#;
        let p: RcAstroProduct = serde_json::from_str(doc).unwrap();
        assert_eq!((p.key.as_str(), p.parameters.len()), ("nxt", 2));
        assert_eq!(p.parameters[0].visible_if.as_deref(), Some("!csep && !fsep"));
        assert_eq!((p.parameters[0].kind.as_str(), p.parameters[1].flag.clone()), ("float", None));
    }

    #[test]
    fn conditions() {
        let on = |n: &str| matches!(n, "csep" | "ansp");
        assert!(rc_astro_condition("csep", &on));
        assert!(!rc_astro_condition("fsep", &on));
        assert!(rc_astro_condition("csep && !fsep", &on));
        assert!(!rc_astro_condition("!csep && !fsep", &on));
        assert!(rc_astro_condition("ansp && !lp", &on));
        assert!(rc_astro_condition("!(fsep || lp) && (csep)", &on));
        assert!(rc_astro_condition("fsep || ansp", &on));
        // malformed: false
        assert!(!rc_astro_condition("csep &&", &on));
        assert!(!rc_astro_condition("(csep", &on));
        assert!(!rc_astro_condition("csep ansp", &on));
    }
}
