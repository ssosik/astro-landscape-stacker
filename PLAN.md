# astro-landscape-stacker: plan

A self-hosted nightscape stacker with a web UI, running in one Docker container. Upload a
batch of raw frames, stack them with a star-aligned sky and a separately aligned, sharp
foreground, mark the image's regions (sky, water, trees, horizon), adjust each region, and
export the merged result. No DxO PhotoLab round trips between steps.

It is a Rust reimplementation of the Python prototype in `reference/python/`
(`milky_way_stack.py`, `composite_layers.py`, documented in `SKILL.md`). That prototype already
beats Starry Landscape Stacker on tracked shots (no foreground ghosting, soft matte, no halos).
What it lacks is a usable workflow: today each image needs a stacker run, two PhotoLab edits,
a composite script and a final PhotoLab pass.

## Goals

1. **Same or better results than the Python stacker** on the test batches in `testdata/`.
   Measured, not eyeballed (see [Testing](#testing)).
2. **One guided workflow in the browser**: upload → stack → regions → adjust → export.
3. **Runs anywhere Docker does**, including Docker Desktop on macOS (Apple Silicon), with no
   GPU in the container.
4. **Non-destructive**: masks and adjustments are saved as settings over the stacked
   layers, so any step can be revisited without re-stacking.

## Non-goals for v1

- Replacing DxO PhotoLab's DeepPRIME denoise or full raw development. v1 accepts DxO's
  "denoising and optical corrections only" DNG exports, and also decodes plain raws (M5).
- Multi-user accounts or cloud hosting. Single user, local container.
- Panoramas, star trails, timelapse. The other Python skills (`star-trails`,
  `night-sky-batches`) can be added later as more pipelines.
- Advanced local retouching (cloning, healing, dodge and burn). Export a 16-bit TIFF for that.

## Architecture

```
 Browser                                            Docker container
 ┌──────────────────────────────────┐               ┌────────────────────────────────────────┐
 │ UI (Rust → wasm, Leptos)         │  HTTP + WS    │ server (axum, tokio)                   │
 │  - upload, job progress          │◄─────────────►│  - uploads, projects, job queue        │
 │  - zoomable tiled viewer         │  JSON, tiles, │  - progress/log events over WebSocket  │
 │  - region editor (canvas/WebGPU) │  proxy images │  - tile server (pyramids)              │
 │  - adjustment preview:           │               │                                        │
 │      `adjust` crate on proxies   │               │ engine (native, rayon, many threads)   │
 │      (WebGPU, or wasm on the CPU)│               │  - decode, align, stack, matte, split  │
 └──────────────────────────────────┘               │  - `adjust` crate at full size         │
                                                    │  - export TIFF / EXR                   │
                                                    │                                        │
                                                    │ /data volume: projects, frames, layers │
                                                    └────────────────────────────────────────┘
```

**Where the work runs**
- **Stacking runs natively in the container, not in WebAssembly.**
  - Eight to ten 33-megapixel frames held in full precision are about 1 GB per copy, and
    the pipeline holds several copies (sky stack, ground stack, weights).
  - Browser wasm32 is limited to 4 GB, threads need special headers, and it has no
    file-system access.
- **The browser handles interaction and previews.** Region edits and adjustments are
  previewed on a downsampled proxy (about 2400 px on the long side). When the user exports,
  the server re-applies the same settings at full size.
- **One adjustment crate serves both sides.**
  - The `adjust` crate (colour maths, curves, region blending) compiles both to wasm for the
    preview and natively for the export. The preview is guaranteed to match the final.
  - Its GPU path uses `wgpu`, which runs in the browser on WebGPU. In the container there is
    no GPU, so it falls back to a CPU path that gives the same result.
- **Docker on macOS runs a Linux virtual machine** with no Metal or GPU access.
  - Allocate at least 16 GB of memory to Docker Desktop.
  - Keep project data in a named Docker volume, not a bind-mounted Mac folder, because file
    sharing is slow for multi-GB files.
  - Uploads and downloads go through the browser, so the user never touches the volume
    directly.

## Repository layout

```
astro-landscape-stacker/
  Cargo.toml                 workspace
  crates/
    engine/                  pure algorithms on image buffers; no I/O, no async
    imageio/                 raw/DNG decode, TIFF/EXR/PNG read+write, ICC, EXIF orientation
    adjust/                  region compositing + adjustments; builds for native and wasm32
    server/                  axum app, job runner, project store, tile pyramids
    ui/                      Leptos app compiled to wasm (trunk); created in M2
    cli/                     `astro-stack` command line: runs the engine headless (parity tests,
                             scripting, and a fallback when the UI isn't needed)
  reference/python/          the prototype being ported (read-only reference)
  testdata/                  real batches + Python reference outputs (not in git, see README)
  scripts/                   rawpy reference decode, parity checks, CI batch generator (uv)
  docker/                    Dockerfile (multi-stage: build Rust + wasm, slim runtime image)
  compose.yaml               `docker compose up --build`, named volume for /data
```

## Engine: porting the Python pipeline

Stage by stage. Each row names the Python function, so the port can be checked against it.

| # | Stage | Python | Rust plan | Notes |
|---|---|---|---|---|
| 1 | Discover inputs, pair exports with raws | `discover`, `load_frame` | **Done:** `imageio::discover`, `astro-stack discover` | The stacker never reads EXIF. Reading it (Sony bulb: the real exposure is in EXIF ExposureTime; the maker note says 30 s) moves to M2, for the upload screen |
| 2 | Decode raw / DNG / TIFF to linear RGB float, apply orientation | `develop_raw` (LibRaw via rawpy), `load_tiff`, `icc_trc` | **Done for DxO DNGs (M0):** `imageio::raw` (`rawler` decode + dcraw's colour pipeline), `imageio::tiff`, `imageio::icc` (ICC TRC parser ported; no `lcms2` needed so far). ARW needs a demosaic (M5) | DxO DNGs are linear, already demosaiced and lens-corrected. Matches rawpy within 3/65535 on batch03b and batch06a |
| 3 | Hot-pixel repair across frames | `fix_hot_pixels` | **Done:** `engine::hotpix`, `engine::filters::median3` | Exact parity on batch15a (417 pixels, same indices and threshold; `scripts/parity/hotpix.py`). batch03b has none: DxO already repairs them |
| 4 | Automatic sky mask of the reference frame | `auto_sky_mask`, `refine_branches`, `_large_bright`, `_water` | **Done:** `engine::mask` on OpenCV-compatible primitives (`resize`, `morph`, `label`, `blur`, `filters`) | Same input frame: identical masks on batch03b and batch06a, 1 px off on batch15a (`scripts/parity/skymask.py`). Full Rust path: 0.003% / 0.0004% of pixels differ, because rawpy rounds pixels down to 16-bit and the Rust decode keeps float precision. 1.9 s vs. Python's 4.1–4.8 s on batch03b |
| 5 | Ground registration on the horizon silhouette (multi-scale ECC, robust init) | `ecc_align`, `robust_ecc`, `ground_homographies`, `horizon_band` | **Done:** `engine::ecc` (port of OpenCV 5.1 `findTransformECC`, affine + homography, input mask), `engine::ground`, `engine::warp`, `engine::linalg`; no `nalgebra` or `opencv` needed | Worst ground difference vs Python: 0.064 px (batch03b), 0.19 px (batch06a), from the decode differences. 6 s vs 98 s (batch03b). batch15a: see Status |
| 6 | Star detection, matching, homography + smooth residual warp | `detect_stars`, `match`, `translation_guess`, `fit_homography`, `Warp` | **Done:** `engine::stars`, `engine::homography` (RANSAC + DLT + LM, as `cv2.findHomography`), `engine::phasecorr` (`cv2.phaseCorrelate` on `rustfft`); grid matching, no k-d tree needed | Complete sky warps agree with Python within 0.005 px (batch03b), 0.0003 px (06a), 0.009 px (15a); same kept-star counts (±2) and residuals (0.17–0.26 px). 2.0 s vs 4.3 s |
| 7 | Warp frames into sky and ground stacks, with coverage weights | main loop, `cv2.remap` / `warpPerspective` | **Done:** `engine::stack` (`warp_frame`, `build_stacks`, f16 layers + mask weights), Lanczos-4 `remap` / `warpPerspective` in `engine::warp` | Same inputs as Python: 99.995% of f16 samples bit-identical, the rest 1 ulp; weights identical (sky) / 3 px of 32.7M (ground). batch03b: 7.2 s for 8 frames |
| 8 | Ground frame selection (headlamp / car light rejection) | `ground light excess` block | **Done:** `engine::combine::select_ground_frames` | `--ground-tol`. Same excess and choice as Python (batch03b drops 474 at 36%) |
| 9 | Sky background matching to the per-pixel median | `level_match`, `_norm_conv`, `nan_median0` | **Done:** `engine::combine::level_match`; wide Gaussians through FFTs (`blur::separable`) | 5.3 s vs 115 s (batch03b); per-frame corrections match the Python log |
| 10 | Kappa-sigma clipped mean, satellite and plane trail detection | `clipped_mean`, `find_streaks` | **Done:** `engine::combine::{clipped_mean, find_streaks, combine}`, strips of 128 rows | `--keep-streaks`. Same stacks as Python: ≥99% of samples bit-identical. End to end (batch03b): p99 difference 3e-5 (sky and ground) |
| 11 | Optional single ground frame (untracked exposure) | `--ground-frame` path | **Done:** `engine::ground::align_ground_frame`, `engine::combine::apply_ground_frame` | batch14a (rawpy TIFFs): ECC 0.996, shift 179 px, -0.10 EV |
| 12 | Soft matte (luminance key, colour check, holes, crown key, water) | `soft_matte`, `_local_level`, `_extend` | **Done:** `engine::matte` | Same input as Python (batch03b): matte within 1/65535 of the reference PNG |
| 13 | Layer split + strip-above-skyline fix | `decompose_layers`, `_fill`, `_skyline_strip_fix` | **Done:** `engine::layers` | Same input: layers within 1 code value (16-bit) of the reference TIFFs |
| 14 | Encode and save (sRGB or the input's ICC profile, 16-bit TIFF) | `OutSpace`, `save_tiff`, `preview` | **Done:** `imageio::out` (TIFF zlib + ICC, 16-bit mask PNG, skycount PNG, JPEG preview) | |
| 15 | Recombine edited layers | `composite_layers.py` | becomes the `adjust` crate's compositor | Blend in linear light |

**Implementation choices**
- **Buffers:** planar `f32` images (`Vec<f32>` per channel, or `ndarray::Array3`). Work in
  row strips like the Python code. Frame stacks too big for memory are memory-mapped
  (`memmap2`) from scratch files in the data volume.
- **Filters needed:**
  - Gaussian blur at large sigma, done separably or as a recursive (IIR) filter.
  - Median filters, including float medians larger than 5 px (OpenCV couldn't, which forced
    a workaround in the Python code).
  - Grey-level erode/dilate, distance transform, connected components, area resize.
  - `imageproc` covers some of these; write the rest, and benchmark them against OpenCV.
- **Parallelism:** `rayon` everywhere. The Python code is mostly C-backed already, so expect
  modest speedups on filters but large ones on the Python-loop stages (level matching, matte,
  per-frame loops). Target: under 3 minutes for batch03b on 8 cores, against about 9 today.
- **Determinism:** fixed seeds and stable ordering, so parity tests are repeatable.

## Data model and formats

One project per batch, in the `/data` volume:

```
/data/projects/<id>/
  project.json            name, frame list, EXIF, chosen reference, stack settings, version
  frames/                 uploaded originals (ARW, DNG, TIFF), untouched
  cache/                  decoded linear frames, f16, memory-mapped (deletable)
  stack/
    sky.exr               linear float sky layer        (EXR; 32-bit or half float)
    ground.exr            linear float ground layer
    alpha.exr             soft matte from the engine
    skycount.png          diagnostics
    log.jsonl             stage timings and log lines (same content the Python log prints)
  regions/
    <region>.exr          one soft mask per region (float), plus regions.json (names,
                          type, stack order, source: auto | painted | derived)
  edits.json              adjustment settings per region, versioned (undo history)
  preview/                pyramid tiles (WebP) for the viewer, rebuilt as needed
  exports/                16-bit TIFF with ICC profile; optional layered TIFF
```

- **Linear float throughout.** No intermediate is gamma-encoded or 16-bit.
  - EXR because it is standard, compressed, and opens in Affinity and Photoshop for
    debugging.
  - Tiles and proxies are the only 8-bit images, and only for display.
- **Edits are data, not pixels.** Changing a mask re-renders; nothing is baked until export.
- **Export:** 16-bit TIFF in sRGB or Display P3 with the profile embedded, and optionally
  32-bit float TIFF or EXR for further editing elsewhere.

## UI workflow

1. **Upload**
   - Drag in a folder of frames, uploaded with resumable chunks. ~70 MB per ARW, so a
     batch is under 1 GB.
   - The server reads EXIF and shows thumbnails with the exposure, ISO, time and flags, as
     `night-sky-batches` does: twilight, headlamp, bumped.
   - The user can exclude frames and choose an optional single ground frame (an untracked
     exposure).
2. **Stack**
   - One button. Stage-by-stage progress, with per-frame diagnostics (star residuals, ECC
     scores, ground light excess) in a collapsible log.
   - Takes minutes, so the job runs server-side and the page can be closed and reopened.
3. **Regions**
   - Starts with automatic regions: **sky** (soft matte), **water** (reflection detection),
     **ground**, a **horizon band**, and **trees/vegetation**.
   - Tools:
     - Brush to add or subtract, refined to the image's edges (guided filter on the
       stacked image), so a rough stroke snaps to the treeline.
     - Click to select a region, using connected areas or superpixels in v1. Optionally
       Segment Anything (an AI selection model) through ONNX Runtime (`ort` crate) on the
       CPU, if accuracy needs it (~1–3 s per click on a CPU).
     - Horizon line tool: draw a polyline, then feather above and below it. Useful for the
       twilight band.
     - Linear and radial gradients, intersected with any region (for example, "lower 15% of
       the sky").
   - Overlay view: tinted regions, edge only, or soloed.
4. **Adjust**
   - Per region, in linear light: exposure, black point, white balance (temperature and
     tint), contrast with a pivot, tone curve, saturation and vibrance, HSL by hue band,
     a gentle denoise and sharpen, and a "background flatten" for sky gradients.
   - Live preview on the proxy. Before/after split, and per-region solo.
   - These are the edits currently made in PhotoLab, including the graduated filter for
     red twilight near the horizon (see SKILL.md).
5. **Export**
   - Global finishing (crop, straighten, final curve), then a full-resolution render on
     the server and a download.

## Raw development without DxO (milestone M5)

Today's quality relies on DxO's DeepPRIME denoise and lens corrections being applied before
stacking.

**Options, in order**
- (a) **Keep accepting DxO DNG exports.** They work today and are the default path for v1.
- (b) **Built-in raw development:**
  - `rawler` decode.
  - Demosaic: RCD or AMaZE, ported or wrapped.
  - Camera colour matrix from the DNG or the `rawler` camera database.
  - Lens corrections from the lensfun database through FFI: distortion, vignetting and
    lateral chromatic aberration. Check that the Sony FE 24mm F1.4 GM profile exists.
- (c) **Rely on the stack for noise.** Stacking N frames cuts random noise by √N (about 3×
  for 9 frames), so a light per-frame denoise may be enough. Measure (b) without a denoiser
  against DxO DNGs on batch03b and batch06a before investing in an AI denoiser.

**Risks of (b)**
- Colour rendering and lens profiles take a lot of fine-tuning.
- Distortion correction must match across all frames, or the ground frame won't line up
  (see `testdata/batch14a/WORKFLOW-dxo-python.md`).

## Testing

`testdata/README.md` describes each batch.

**Parity tests**
- The `cli` crate runs the full pipeline on a batch, and a test harness compares the result
  with `testdata/*/reference/` (Python outputs).
- Metrics:
  - Median and 99th-percentile absolute difference of the stacked image, over sky and over
    ground separately.
  - Alpha (matte) mean absolute difference, plus the share of pixels differing by more
    than 0.1. Python-vs-Python regressions were held to < 0.001 and < 0.01%.
  - Star residuals and ECC scores from the log, within ±10%.
  - Diagnostic crops (treeline, gaps in the canopy, water edge) written side by side for
    review.
- Bit-exact parity is not the goal: different resampling and filter implementations will
  differ slightly. The tests catch structural regressions: ghosting, halos, rims, mis-keyed
  water.

**Other tests**
- **Unit tests per stage** on small synthetic images: a known homography, a synthetic
  star field, a synthetic treeline with gaps.
- **Edit emulation:** the Python debugging technique fitted a per-channel curve from
  unedited to edited layers to reproduce the user's PhotoLab edit. Keep it as a test:
  apply a strong shadow lift and saturation boost to the layers, then check for halos and
  rims at region edges.
- **CI:** only unit tests and a downscaled batch (frames binned, created by
  `scripts/make_ci_batch.py` from `testdata/`). Full-size runs are local
  (`cargo test --release -- --ignored`, `scripts/check_decode_parity.sh`).
  - The CI batch is a full-resolution crop (binning breaks the pixel-sized constants), stored as
    a release asset; see Status.

## Milestones

Estimates assume part-time work by one developer with AI assistance. Each milestone has a
demo and an exit check.

| | Milestone | Scope | Estimate | Exit check |
|---|---|---|---|---|
| M0 | Scaffold | Cargo workspace, Docker multi-stage build, `cli` that decodes a DNG and writes a TIFF, test-data scripts, CI | 1 wk | `docker compose up` serves a hello page; DNG → TIFF matches rawpy within tolerance |
| M1 | Engine parity on DxO DNGs | Stages 1–14, headless | 6–8 wks | batch03b and batch06a parity metrics pass; batch14a with ground frame aligns (ECC > 0.9) |
| M2 | Server + upload + stack UI | Projects, job queue, progress over WebSocket, tiled viewer of the result and layers | 2–3 wks | Upload batch03b in the browser, stack, pan and zoom the result |
| M3 | Region editor | Auto regions, brush with edge snap, click-select, horizon and gradient tools, overlays | 3–5 wks | Rebuild the batch03b regions and fix the far-left tree in the UI alone |
| M4 | Adjustments + export | `adjust` crate (wasm + native), per-region controls, live proxy preview, full-res export | 3–4 wks | Reproduce the batch03b final edit (including the red-horizon fix) without PhotoLab |
| M5 | Raw development without DxO | Decode, demosaic, colour, lensfun corrections | 3–5 wks | Stacking ARWs directly gets within agreed noise/sharpness of the DxO-DNG path |
| M6 | Polish | Batch sorting on upload (`night-sky-batches` logic), presets, layered export, docs | 2–3 wks | A new shoot goes from upload to export without the terminal |

**Total: about 5–7 months part-time.** M0–M2 alone, about 2.5 months, already replaces the
terminal step and is a natural point to review the plan.

## Status

**M0 (scaffold): done, 2026-12-01.**
- Workspace: `engine` (`Image`, orientation, diff statistics), `imageio` (DNG decode, TIFF
  read/write, ICC curves), `adjust` (empty), `server` (landing page, `/api/health`), `cli`
  (`astro-stack decode`, `astro-stack compare`).
- Exit checks:
  - `docker compose up --build` serves the landing page (Docker Desktop, Apple Silicon).
  - DNG → TIFF matches rawpy: max difference 3/65535 on batch03b and batch06a
    (`scripts/check_decode_parity.sh`). The remainder is LibRaw's integer truncation.
- CI workflow (fmt, clippy, tests, Docker build) is written; it runs once there is a GitHub
  remote.
- Findings:
  - `rawler` decodes DxO's LinearRaw DNGs (0.2 s per frame). LibRaw's colour for them is
    dcraw's `cam_xyz_coeff` on the D65 `ColorMatrix`, with as-shot WB normalised to a
    minimum of 1 and clipping after WB and after the matrix; `imageio::raw` reproduces it.
  - Linear 16-bit output has no embedded profile yet, so viewers assume sRGB. Embedding a
    linear profile comes with stage 14.
  - `rawler` is LGPL-2.1; compatible with the chosen AGPL licence (see below).

**M1 (engine parity): done, 2026-12-01.**
- Stage 1 (discovery) and stage 3 (hot pixels) are done; see the stage table.
- Per-stage parity scripts live in `scripts/parity/`. They import the Python reference
  module and print what the matching `astro-stack` debug command prints.
- Stage 4 (automatic sky mask) is done.
- OpenCV-compatible building blocks in `engine`, each unit-tested against values from
  OpenCV: `resize` (INTER_AREA / LINEAR / NEAREST), `morph` (rect and ellipse elements,
  OpenCV anchors and borders), `label` (connected components; the 3x3 chamfer distance
  transform that `DIST_L2` with mask 3 really is), `blur` (Gaussian, reflect-101),
  `filters` (3x3 and 5x5 medians, NumPy percentile, Otsu). OpenCV quirks found:
  - `INTER_AREA` on uint8 rounds half up for integer factors but half to even otherwise.
  - Even-sized kernels anchor at `size / 2`, so a 2x2 open shifts by a pixel; ported as is.
- Stage 5 (ground registration) is done.
  - `engine::ecc` matches `cv2.findTransformECC` to about 1e-7 on well-conditioned problems
    (unit tests hold OpenCV's own outputs). OpenCV details kept: the mask belongs to the input
    image and is eroded by its blur-and-round step; the warped input is made zero-mean only
    inside the mask; the returned map includes the last update. OpenCV 5.1 warps bilinearly
    at full float precision; nearest-neighbour rounds ties to even in `warpAffine` and half
    up in `warpPerspective`.
  - Per frame, the fits run in parallel and pyramids are computed once: 6 s vs 98 s for
    batch03b, 9 s vs 135 s for batch06a.
  - `scripts/parity/ground.py` + `compare_ground.py` compare where the two homographies send
    a grid of points.
- **Finding: on batch15a the coarse ECC does not converge, in OpenCV either.** Its skyline is
  nearly straight, so vertical scale and vertical shift are almost interchangeable (an
  ill-conditioned Hessian). Traced iteration by iteration on identical inputs, OpenCV and the
  port agree on iteration 1, then both wander along the valley (OpenCV's x shift at 1/8 scale
  goes 6.9 → 16.8 → 12.8 px over 100 iterations). Where each stops is arbitrary, so the two
  final alignments differ by up to ~44 px at the frame edges, and Python's own fits from
  different starting points scatter by ~10 px. Emulating OpenCV's float32 Hessian inverse
  did not help (its SIMD float sums differ too), so the more accurate f64 version is kept.
  Improvement for after M1 (behind parity tests): a damped (Levenberg–Marquardt) ECC step, or
  fewer degrees of freedom when the skyline is straight.
- Stage 6 (stars, sky warps) is done.
  - `findHomography(RANSAC)` ends with a DLT refit and LM on the inliers, so its result
    depends on the inlier set, not on the random samples: a seeded RANSAC gives the same
    homographies.
  - Rectangular morphology now runs separably (O(1) per pixel); the 61x61 erosion of each
    frame's star region went from 3.3 s to 0.9 s for 9 frames.
  - `scripts/parity/stars.py` + `compare_stars.py` compare the complete warps (homography
    plus cubic residual) over the sky.
- Stage 7 (warp into sky and ground stacks) is done.
  - OpenCV 5.1 quantises Lanczos-4 positions to 1/32 px (`cvRound(x * 32)`, fraction table
    of `interpolateLanczos4`) in both `remap` and `warpPerspective`, while bilinear stays
    unquantised; the port does the same. Border taps outside the image read 0.
  - `scripts/parity/stack_dump.py` dumps one frame's inputs and Python stage 7 outputs;
    `cargo run -p engine --example stack_debug` recomputes and compares.
  - Memory: peak 9.5 GB for batch03b through stage 7 (f32 frames 3.1 GB + f16 stacks
    3.7 GB). Within the 16 GB Docker minimum; to reduce later with f16 frame caches and
    memory-mapped stacks (see "Implementation choices").
- Stages 8–10 (ground selection, level matching, clipped mean) are done.
  - `blur::separable` applies kernels of 129+ taps through FFTs (same result up to rounding;
    stage 4 masks unchanged). Level matching's sigma-512 blur has 4097 taps.
  - Same-input parity: `scripts/parity/combine_dump.py` hooks the real Python `main()` (no
    changes to it) to dump the stage 7 stacks and the stage 10 results;
    `cargo run -p engine --example combine_debug` reruns stages 8–10 on them. batch03b: at
    least 99% of samples bit-identical, 0.0002% of sky samples off by > 1e-3 (rejection
    decisions on the 3-sigma boundary flipped by one f16 rounding step).
  - End to end (`astro-stack stack` vs Python, `scripts/parity/compare_stack.py`), batch03b:
    |diff| median 1.5e-5, p99 3.1e-5 over the sky (0.12% of its level), 3.3e-5 over the
    ground; the residue is rawpy's 16-bit rounding of the input.
  - `astro-stack stack` runs stages 1–10 for batch03b in 28 s (Python: about 4.5 min for the
    same stages). Peak memory 11 GB.
- Stages 11–14 are done; `engine::pipeline::run` runs stages 3–13 in the order of the Python
  `main()` (the server will call it too), and `astro-stack stack` takes the Python's options
  and writes its outputs.
- **M1 exit checks** (`scripts/parity/compare_reference.py`, which applies the plan's metrics):
  | Batch | Matte mean \|diff\| / share > 0.1 | Composite p99 \|diff\| sky / ground | Time (Rust / Python) |
  |---|---|---|---|
  | batch03b vs `reference/` | 5.8e-6 / 0.0004% | 4.1e-5 / 3.3e-5 | 66 s / ~9 min |
  | batch06a vs `reference/` (2026-11-29) | 6.1e-4 / 0.0086% | 8.0e-4 / 5.7e-4 | 66 s |
  | batch06a vs current Python (regenerated) | 2.2e-5 / 0.0009% | 8.2e-5 / 1.1e-4 | 66 s / 15.6 min |
  | batch14a ground frame | ECC 0.996 (> 0.9) | | 107 s |
  | batch14a vs Python (same rawpy TIFFs) | 1.3e-5 / 0.0023% | 1.2e-4 / 9.5e-4 | 107 s / 15 min |
  - batch06a's checked-in reference predates the batch03b matte guards and the skyline-strip
    fix; against the current (frozen) Python the differences drop to the batch03b level.
    Regenerate it (`testdata/README.md`).
  - The residue (about 1–2 16-bit levels) is rawpy's 16-bit rounding of the input frames.
  - batch14a's ground is one sharp, unaveraged frame, so tiny alignment differences show. Its
    homography agrees with Python's to 0.01–0.04 px along the horizon band (where ECC
    measures), but the difference grows down the frame to ~0.35 px at the bottom-left: the
    perspective terms are weakly constrained far from the band, in Python as in the port
    (same conditioning issue as batch15a in stage 5). A possible improvement after M1:
    widen the band on the ground side for `--ground-frame`, or fit an affine first.
- Parity tests (`crates/cli/tests/parity.rs`, comparing with `astro-stack parity`):
  - CI batch: a full-resolution 1600x1600 crop of batch15a, not a binned copy. The pipeline's
    constants are in pixels; at 4x and 8x binning ground ECC fails on every frame, in Python
    too. On the crop it aligns frame 3 and fails on frames 0 and 1 identically in both (the
    band's capture range scales with the short side). Bars: matte as Python-vs-Python, composite
    p99 5e-4 (sky) and 5e-3 (ground; measured 2.2e-3, the crop's weakly conditioned ECC).
    Stored as the GitHub release asset `ci-data-v1` (77 MB), fetched and checksum-verified by
    `scripts/fetch_ci_data.sh`.
  - Full size, `cargo test --release -p cli -- --ignored`: batch03b and batch06a against
    `testdata/*/reference/` (batch06a's reference regenerated; the old one kept in
    `reference/2026-11-29/`). 111 s for both.
- CI runs the CI-batch parity test on Linux x86 (green with release `ci-data-v1`).

**Memory (lossless), 2026-12-01.** Outputs byte-identical to before; measured in Docker
Desktop (8.3 GB VM, Linux), batch03b:
- Peak resident memory 7.4 GB → 5.7 GB with everything in memory; under a hard container limit,
  6 GB is needed in memory, **4 GB with `--scratch` / `ASTRO_SCRATCH`** (no slower).
- What changed: frames decoded 3 at a time without a converted copy of the raw data; star
  detection, ground pyramids and level-matching downsampling one frame at a time (each is
  parallel inside); warping one channel at a time straight into f16; the clipped mean writes
  strips in place; `fill`/`local_level` read their sources in place (`resize::area_by`); the
  skyline-strip fix one channel at a time; the layer split works in place.
- `engine::store::Store<T>`: in memory or a memory-mapped unlinked temp file. Decoded frames
  (`Image`) and stacks (`HalfImage`) use it; weights are `BitMask` (1 bit per pixel). In
  Docker, `ASTRO_SCRATCH=/data/scratch` (on the data volume).
- What remains in RAM is a working set of a few full-resolution images, independent of the
  number of frames; frames and stacks scale on disk. That is what makes the 20 GB upload limit
  workable (100+ frames). Next step if ever needed: the stage 10 results and matte
  temporaries (combine/matte is where 3 GB runs out).
- `astro-stack stack` logs current/peak resident memory on every line.

**M2 (server + upload + stack UI): done** (2026-12-01).
- Step 1 done (server core):
  - `server::store`: projects in `/data/projects/<id>/` (`project.json` rewritten atomically;
    `frames/`, `cache/` with the running job's memory-mapped frames and stacks, `stack/` with
    `stack.tif`, `-preview.jpg`, `-sky.tif`, `-ground.tif`, `-mask.png`, `-skycount.png`,
    `log.jsonl`).
  - `server::jobs`: one worker runs `engine::pipeline::run` (the same steps as
    `astro-stack stack --parts`, shared through `imageio::batch`); log lines, stage progress and
    status go to a per-project broadcast (WebSocket) and `log.jsonl`. Jobs left queued or
    running by a restart are marked interrupted.
  - `server::api`: projects, settings, resumable chunked upload
    (`PUT …/frames/<name>?offset=N&complete=true`, 409 with the received size on a wrong
    offset), the 20 GB per-project limit (413), stack, events (WebSocket), outputs.
  - Janitor: raws deleted 2 hours after a stack finishes; a new stack then needs a new
    upload.
  - Tests (`crates/server/tests/api.rs`): upload rules and limits, retention, and the CI batch
    stacked through the API (its output passes the same parity bars as the CLI's). Checked on
    the real binary with curl and a WebSocket client.
- Toolchain: rustup (stable 1.100, `wasm32-unknown-unknown` installed) for the Leptos UI.
- Step 2 done (frame metadata, tiles):
  - `imageio::meta`: exposure (EXIF ExposureTime, the real bulb time), aperture, ISO, focal
    length, capture time with sub-seconds and offset, camera, lens; rawler for raws and DNGs,
    the EXIF directory for TIFF exports. Read when an upload completes, stored in
    `project.json`, returned with the frame list.
  - `imageio::tiles`: 512 px tile pyramids (level 0 = full resolution, halving in linear light
    until one tile). Result, sky and ground as JPEG through the preview's display stretch
    (`out::Stretch`, measured once on the result); matte and sky frame count as grey PNG.
    Written by each job (new stage "Building the viewer tiles"); served at
    `…/tiles/{layer}/info.json` and `…/tiles/{layer}/{level}/{col}_{row}.{jpg,png}`, cached
    immutably when the URL carries `?v=`.
- Step 3, the Leptos UI (`crates/ui`), done and tried in a browser (batch03 uploaded and stacked
  by the user; viewer checked with Claude in Chrome):
  - Its own workspace (wasm32 only; `trunk build --release`); JSON types shared with the server
    through the `api` crate. 0.56 MB of wasm.
  - Projects list; project page with chunked resumable upload (files, folder, drag and drop),
    frame table (time, exposure, aperture, ISO, focal length; stack / ground frame / reference
    choices), settings, Stack with progress and live log (WebSocket), raw retention notice,
    and a pan-and-zoom tile viewer (result, sky, ground, matte, sky frames) with downloads.
  - The server serves it from `ASTRO_UI_DIR` (falls back to index.html for app routes);
    Docker builds it in a `ui` stage (Debian trixie: trunk's wasm-bindgen needs glibc 2.38).
    CI checks it (fmt, clippy for wasm32, tests).
  - Fixed after the first browser test: the page rebuilt the viewer on every project refresh
    (resetting the view, and a late tile-info answer then panicked on disposed state); async
    updates after leaving a page, and the window resize listener, also touched disposed state.
- Exit check passed (2026-12-01): batch03b uploaded and stacked in the browser on the Docker
  image; pan and zoom work. The UI header links to the source (AGPL section 13).

**M3 (region editor): done** (2026-12-02).
- Step 1 done (region storage and overlays):
  - A region is a full-resolution 8-bit mask, `regions/<rid>/mask.png`, with a tile pyramid on
    the result's grid; the list (name, kind, colour, mask version) is in `project.json`.
  - API: `…/regions` (list, create from the sky matte, its inverse, empty or the whole image),
    `…/regions/{rid}` (rename, recolour, delete), `…/regions/{rid}/mask.png`, and overlay tiles
    `…/regions/{rid}/tiles/{level}/{col}_{row}.png?as=inside|outside|edge`: the mask tile turned
    into grey+alpha on request, which the browser colours through a CSS mask.
  - UI: a regions panel under the viewer (show or hide each, colour, name, mask download,
    remove, add) and overlay modes: tint, outline, solo (everything else darkened).
- Step 2 done (automatic regions, `engine::regions`; `astro-stack regions` runs them alone):
  - Sky: the stack's matte; ground: its inverse.
  - Horizon band: the sky above a horizon line, fading out over 15% of the height. The line is
    a quadratic fitted to the skyline, reweighted to ignore what sticks up (trees, peaks), so
    the band is the twilight glow and not a halo around trees.
  - Water, by its reflection: on a ~450 px wide log-luminance copy, the (tilted) line about
    which vertical gradients anti-correlate best is the waterline (score 0.43 on batch03b,
    0.54 on the CI crop; below 0.2 there is no water, as on batch06a). Water is what mirrors
    the scene above it (after the reflection's typical darkening), grown into horizontally
    smooth areas connected to it (rippled water near the far shore); then upsampled and
    feathered, never in the sky. Known misses on batch03b: dark bushes in the bottom-left
    corner count as water. Trying "far darker than the reflection" to exclude them failed:
    near water is darker too (reflectance falls when looking down into water). The brush
    (step 3) is the fix for now.
  - Trees: not detected yet.
  - Detected regions are marked `auto` and detected again after every new stack; drawn regions
    are dropped when a new stack changes the image size.
- Step 3 done (the brush, `engine::brush`):
  - A stroke is a polyline with a radius (soft rim: the outer 30%), adding to or subtracting
    from a region. With "snap to edges" it takes only pixels whose colour (3x3 median of the
    displayed image) is within a tolerance of the colour under the centre line, then a guided
    filter (He et al.) on the luminance lays the edge along the image's own edges.
  - The server keeps each region as `base.png` + `strokes.json` → `mask.png`: undo replays the
    remaining strokes on the base, and strokes are applied again (snapping on the new image)
    when a region is rebuilt after a new stack. Snapping reads `stack/guide.rgb`, the displayed
    image as raw 8-bit rows written with the tiles (or from `stack.tif` for older stacks).
  - Timing on batch03b (33 MP): plain stroke 0.14 s, snapping stroke 0.25 s (r = 80 px) to 1 s
    (r = 200 px across the image), undo 0.25 s, water detection 1 s; the stack takes 71 s.
  - UI: Pan / Paint + / Paint −, size (also `[` and `]`), snap to edges, tolerance, Undo (also
    Cmd/Ctrl+Z) on the selected region; Shift+drag pans while painting; a brush outline and a
    preview of the stroke until the region's tiles update.
  - Limits seen on batch03b: snapping can't separate dark bushes from water reflecting dark
    trees (same colour); the brush still fixes them by hand.
- Step 4 done (fill, gradient, line; `engine::edits`, the brush module renamed):
  - Region edits are now `api::Edit`: stroke, fill (click-select: the 4-connected pixels within
    a colour tolerance of the clicked one, 3x3 median colours, one-pixel soft edge), gradient
    (linear, or radial with a flat core of half the radius) and line (a polyline extended flat
    beyond its ends, feathered separately above and below). Gradients and lines combine by
    add, subtract or intersect (`v * a`: "the lower part of the sky"). Posted to
    `…/regions/{rid}/edits`; `strokes.json` from step 3 still reads (strokes without `op`).
  - Timing on batch03b: fill 0.35 s, gradient and line 0.14 s, undo 0.3 to 0.5 s.
  - UI: tools Pan, Paint ±, Fill ±, Gradient (linear/radial), Line (click points, double-click
    or Enter, Escape cancels), with their options in a second row; previews of the drag and
    the polyline in the viewer.
- Exit-check pass on batch03b (2026-12-01, by Claude in the browser; the user's own check
  still to come):
  - Sky, ground, water and horizon band detected in 0.3 to 1.1 s each, through the UI.
  - The far-left tree: sky gaps deep in the canopy are only 0–30% sky in the matte (a gap near
    open sky: 80%), so a sky edit barely reaches them and a ground lift would make them glow.
    Fixable in the UI with a new brush option, "Sample at start" (snapping compares with the
    colour where the stroke starts): start on a gap, paint over the canopy, and only gaps are
    added (a gap went from 81 to 239, needles stayed 0).
  - Overlay tiles showed seams at tile edges (each tile drawn at partial opacity); fixed by
    drawing a region's tiles opaque and overlapping inside one group that has the opacity.
  - Findings still open:
    - ~~Regions overlap and can't refer to each other.~~ Done: a "region" edit combines with
      another region's current mask (add, subtract, intersect), kept live: when a region
      changes (edit, undo, rebuild after a stack), the regions that use it are replayed in
      dependency order. Cycles are refused, and so is deleting a region in use. On batch03b,
      Ground − Sky − Water leaves out the lake and the tree gaps added to the sky (a gap at
      sky 168 is ground 87); each combine took 1.1 s.
    - "Sample at start" adds whatever is under the start: a stroke that began on dark canopy
      added a whole capsule of canopy. Show the sampled colour when the stroke starts (or
      refuse a start on a colour far from the region's).
    - The 3x3 median used by snapping and fill drops gaps of 1–2 px.
- Exit check passed (2026-12-02, by the user on the Docker image): batch03b regions detected,
  the far-left tree's sky gaps added with sample-at-start strokes, ground combined as
  ground − sky − water.
- Next: M4, adjustments and export.

**M4 (adjustments and export): done.**
- Step 1 done (the adjustment engine and the live preview):
  - `adjust` crate (native and wasm32, no threads or I/O): normalise the stack's linear values
    with the tiles' display stretch (`n = max(v − 0.9 bg, 0) / top`), apply the layers in
    order through their masks in linear light, then the display curve `asinh(8n)/asinh(8)`
    (as a 4096-entry table). With no layers it matches the viewer tiles. Settings per layer:
    exposure (EV), black point, temperature and tint (stops, grey luminance kept), contrast
    around a pivot (log space, on luminance, colour ratios kept), saturation, vibrance.
  - Layers (`api::AdjustLayer`: region or whole image, on/off, settings) live in
    `project.json`; `PUT …/adjust` replaces them.
  - Preview proxy: `stack/proxy.bin` (2048 px long edge, f16 linear RGB and the stretch), written
    after each stack or on first request; region masks at the same size in
    `regions/<rid>/proxy.u8`, rewritten with every mask change.
  - UI: an Adjustments section (add a layer for the whole image or a region; sliders, double-
    click resets one; Reset, Remove, on/off; "Show edits" for before/after; saved half a second
    after the last change). The preview is a canvas in the viewer over the tiles, rendered in
    wasm: about 70 ms per change at 2048 x 1365 (245 ms before building `adjust` at opt-level 3
    and tabling the curve).
- Step 2 done (sharp preview when zoomed in, solo, layer order):
  - Zoomed in past the proxy, the viewer shows adjusted tiles rendered by the server with the
    same `adjust` code (`…/adjusted/{level}/{col}_{row}.jpg?h=<hash>[&only=<layer>]`), from
    `stack/linear.f16` (the stack as f16 rows) and the regions' raw `mask.u8`, reading only what
    a tile covers: 10–16 ms a tile on batch03b. They sit over the preview canvas, which fills in
    while they load; while an edit is unsaved the canvas alone shows it. Files made on first
    request are written under one lock (concurrent first requests raced and failed).
  - With no layers an adjusted tile matches the plain tile (offset 0.4 levels: rounding).
  - Per layer: ↑/↓ to reorder, Solo (this layer's effect alone, in the canvas and the tiles).
  - The display-only exposure/contrast boost now applies to the preview too.
- Step 3 done (full-resolution export):
  - `GET …/export/export.jpg` (quality 95) and `…/export/export.tif` (16-bit RGB, deflate):
    the saved, enabled layers rendered at full resolution with the `adjust` code, in parallel
    bands of 128 rows read from `linear.f16` and the raw masks; one export at a time. Downloads
    as `<project>-edit.jpg|tif`. The values are what the viewer shows (display curve applied),
    untagged (read as sRGB).
  - With no layers the export matches the tiles (offset under 1 level); tested through the API.
  - batch03b (7008 x 4672): JPEG 0.45 s (6.5 MB), TIFF 1.1 s (150 MB); server at 790 MB after.
  - UI: "Export: JPEG | 16-bit TIFF" links in the Adjustments header, disabled while an edit is
    unsaved.
- Stretch controls done (`adjust::tone`, `Project::tone`, `PUT …/tone`): black and white
  points, then asinh (strength k, 8 by default = the old fixed curve) or GHS (Cranfield and
  Payne: D as ln(D + 1), b with the logarithmic, exponential and hyperbolic cases, SP, LP, HP,
  normalised to 0..1), and "preserve colour" (stretch the luminance, keep RGB ratios, scale
  back instead of clipping). Used by the preview, the adjusted tiles and the export. UI: a
  Stretch block above the layers (Asinh | GHS, sliders with default ticks, a logarithmic
  strength slider, Reset).
- Per-region stretches done: a layer may have its own stretch (`AdjustLayer::tone`), which
  replaces the global one inside its mask, blended in display space through the soft mask,
  after every layer's linear-light settings. In the UI, "Own stretch" on a layer starts as a
  copy of the global stretch (no visible change until edited); the stretch controls are one
  component (`ui/src/stretch.rs`) for both. On batch03b, the sky's own asinh 60 changed the
  top of the preview and left the bottom band exactly as it was.
- Sky background done (`adjust::background`): "Fit" on a layer samples its region on a
  ~48-cell grid (each cell's 25th percentile, so stars don't count; cells mostly outside the
  mask skipped), fits a polynomial in the image coordinates per channel (degree 1–4, default
  2) by least squares with 2.5-sigma (MAD) rejection rounds (the Milky Way core, lit clouds),
  and stores the coefficients in the layer (`Params::background`). The correction subtracts
  `strength · (model − target)` first in that layer, `target` being the model's mean over the
  kept cells (level kept) or, with "Neutral", their grey (background made neutral). `render`
  now takes a `Grid` (pixel → image position) for this. The fit runs in wasm on the proxy, on
  the normalised values before any layer. UI: a "Sky background" row per layer (Fit/Refit,
  degree, Strength with a default tick, Neutral, Clear). Not yet: an explicit "keep twilight
  glow" (a lower strength keeps some), sampling after the earlier layers.
- Stars on their own done (`engine::starless`, `adjust::stars`, `Project::stars`):
  - The star layer: per channel, a grey-level opening (min then max filter, a 2r + 1 square, r =
    width/1000 clamped 3..12; 7 on batch03b) and a normalised box blur, computed on the clear
    sky only (matte > 0.95, so the treeline's soft edge and canopy gaps aren't taken for stars),
    above 3 robust sigmas of the difference (the starless sky keeps its grain). Written after
    each stack (or on first use) as `stack/stars.f16` and `stack/stars-proxy.f16`; 0.6 s on
    batch03b.
  - With "Separate stars", the layers (background fit included) act on the starless image and
    the stars come back, processed, in linear light before the stretch; defaults change
    nothing (tested on the export). Reduce: `x · (x / (x + 0.05))^(4·reduce)` (halos fade far
    more than cores); brightness (stops); colour (saturation). Views for checking: both,
    starless, stars only (canvas only, not saved).
  - UI: a Stars tab next to Stretch. Known limits: a few faint dark specks at the largest stars
    (bigger than the window); a faint trace along the skyline in the star layer.
- Tone curve, colour by hue and SCNR done (`adjust::color`), per layer, after contrast: a
  monotone cubic (Fritsch–Carlson) through up to 8 points on the brightness (largest channel,
  colour ratios kept), on a gamma-2.2-encoded scale; eight hue bands (0, 30, 60, 120, 180, 240,
  270, 300°, linear weights between neighbours) with hue shift (±30°), saturation and
  luminance (±1 stop at full saturation; greys untouched); SCNR average neutral. UI: a curve
  editor (drag, click to add, double-click to remove, drawn with the engine's interpolation),
  Hue / Saturation / Luminance band sliders, a Remove green slider.
- Noise reduction, sharpening and local contrast done (`adjust::detail`), per layer: computed
  from `Fields` of the block (log brightness, a fine Gaussian (1 px), an edge-preserving
  guided-filter base (25 px, eps 0.1: no halo at the treeline), blurred colour (2.5 px)); radii in
  image pixels scaled to the block (proxy, tile level, export). Noise: smoothing of small
  log differences only (stars and edges kept); colour noise: colour toward its blur; sharpen
  and local contrast in log space, colour kept. The server renders tiles and export strips with
  a 75 px margin; a full-resolution tile matches the export with these settings (API test).
  The preview caches the fields per star separation (first use ~0.4 s). Fine-scale noise and
  sharpening are below a preview pixel at fit: they show zoomed in and in the export.
- Local contrast's radius raised to 100 px (Milky Way dust lanes): its base is now the fast
  guided filter (He & Sun 2015), coefficients computed once on the proxy (`detail::Coarse`,
  cached by the server per stack and star separation) and applied at full resolution, so the
  radius needs no tile margin (the margin is now 3 × the colour blur, 8 px) and the preview,
  tiles and export share it.
- M4 exit check, first pass (2026-12-02), against `A7400472-processed_DxO.tif`, with slider
  values fitted through the API (export, rotate the target back 3.2°, CIELAB per region):
  - Sky exposure −1.52, black 0.028, contrast −0.10, saturation −0.14, vibrance +0.42, local
    contrast 0.75, noise and colour noise 0.5; ground exposure +0.62, tint −0.30, contrast
    −0.17, saturation +0.39, vibrance +0.21; water exposure +0.44, saturation +0.30; stars
    separated at brightness −1.5 (else they come back 1.5 stops too bright against the sky).
  - Mean ΔE over 32 px blocks: sky 1.6, ground 2.9, water 1.9. Sky structure (target / ours)
    at 4–16, 16–64, 64–256 px: 0.85, 0.95, 1.06 (before the radius change local contrast
    could not pass 0.77 at 64–256).
  - Found: a bright rim along the treeline and the far ridge. Sky and ground masks share a
    ~25 px soft ramp; with the layers 2 stops apart, sky-coloured pixels in the ramp took
    much of the ground's exposure (L 117 between sky 95 and ground 50).
- Edge-aware region masks for adjustments (`adjust::refine`): a fast guided filter (window
  sigma 16 px, eps 0.02, statistics at 1/4 size) of the drawn mask, steered by the stack's
  log brightness, weighted by how soft the drawn mask is (`√(4r(1−r))`: solid parts are kept,
  else the sky's own gradient leaks the other region's settings in). Linear in the mask, so
  sky and ground stay complementary. The server writes `refined.u8` and `refined-proxy.u8`
  lazily (first mask 0.7 s with the guide, which is cached per stack) and rewrites them when
  the mask or the stack is newer; tiles, export and the preview use them; overlays and
  editing keep the drawn mask.
  - batch03b with the exit-check settings: the skyline's bright rim, measured against
    PhotoLab's own edge brightening (peak within 15 px of the edge minus the sky 30–40 px
    above), drops from a median excess of 10 L (0–255) to 3 (p90 15.6 → 11.8). The rest is
    mostly at the distant mountain on the right, about as bright as the sky there, which a
    brightness guide cannot separate (a colour guide might).
- The red band above the right horizon: PhotoLab's sky file had a control-line gradient at
  saturation −100 / vibrancy −51 and a red hue mask at +1.3 EV there; the net result,
  measured by height above the skyline, is a horizon band about 3 a* redder (right), 4–5 b*
  yellower (far right glow), slightly bluer in the middle, and 2–4 L darker: more saturation
  near the horizon. Reproduced with a layer on the auto-detected Horizon band region
  (exposure −0.12, saturation +0.30, temperature +0.03, tint +0.08): ΔE in the band 2.84 →
  0.95 (right 3.2 → 1.1), the upper sky unchanged (1.37); profiles within ~1 L and ~1 a*/b*.
- Left: the distant mountain on the right comes out lighter and greener than PhotoLab's (the
  ground layer's +0.6 EV and saturation reach it), with a faint outline (brightness can't
  separate it from the sky there). A separate region for it, or a colour guide for the
  edge-aware masks, would cover it.
- Exit check passed (2026-12-02, by the user on the local test server): the batch03b final
  edit reproduced with Sky, Ground, Water and Horizon band layers, the red horizon included.
  The distant mountain's colour is the known difference (see above).
- Next: M5, raw development without DxO.
- Earlier order after the survey (`docs/editor-survey.md`): sky background (done above), the
  starless/stars split (neutral background, gradient
  fit on the sky only), the starless/stars split from our own star detection (star
  reduction, star colour, screen recombination), then tone curve and HSL by hue (with SCNR),
  noise reduction (luminance/colour, fine/coarse), sharpening and local contrast.

**To do** (requested while testing the UI, 2026-12-01; milestone placement is tentative):
- **Auto-resolve the stars.** Make stars come out crisp and small automatically (for example,
  deconvolution or star sharpening and size reduction on the sky layer). M4. The exact meaning
  still needs confirming with the user.
- ~~**Remove stars temporarily for sky processing.**~~ Done (M4 stars, 2026-12-02). Split the sky into a starless layer and a
  star layer, process the starless layer, then add the stars back. Gradient removal and colour
  stretching then don't bloat or tint the stars. M4; the star layer comes from the star
  detection that M1 already does.
- ~~**Remove the sky gradient.**~~ Done (confirmed by the user, 2026-12-02): the Sky
  background fit per layer (M4). Automatic background fit on the starless sky (light pollution,
  twilight glow), subtracted or divided out. This is the plan's "background flatten", made
  automatic. M4.
- ~~**Stretch the sky colours.**~~ Done (2026-12-02), in the stretch (the project's or a
  layer's own, e.g. Sky's): **Keep colour** 0..1 (from stretching each channel to stretching
  the luminance with the colour ratios kept; the old "Preserve colour" switch reads as 1) and
  **Colour boost** −1..2 on the display values, luminance kept and never out of gamut, in the
  mid-tones only (it fades in over display luminance 0.02–0.12, out over 0.7–1) and scaled by
  the pixel's sky (not star) share when stars are separated. batch03b, Sky at keep 0.6 /
  boost 0.8: sky chroma ×2, the Milky Way core's dust and the horizon glow come out, stars
  stay white, the dark background barely changes; the blue twilight sky gets bluer too, since
  the boost is about grey. Then (2026-12-02) **Boost about: Grey | Sky**: `Tone::sat_about`,
  the colour the boost pushes away from at each pixel's luminance (RGB ratios, luminance 1);
  "Sky" measures it with `adjust::tone::background_hue` (median ratios of the darker half of
  the boost's range) in the preview rendered without any boost, inside the layer's region (the
  project stretch: the first Sky region), so the export uses the same value. batch03b, Sky at
  keep 0.6 / boost 0.8 about the sky: the blue background stays (mean blue 0.33 → 0.35,
  about grey 0.47), the Milky Way turns warm (red − blue −0.12 → −0.05, about grey −0.23), the
  horizon glow turns strongly yellow-orange. The request was: a colour-preserving
  stretch and saturation boost for the Milky Way core and airglow, applied to the starless
  sky. M4.
- ~~**Redo** for region edits~~ Done (2026-12-02): `undone.json` per region, kept until a new
  edit (and across rebuilds after a stack); Redo button, Cmd/Ctrl+Shift+Z or Ctrl+Y. A redone
  combine is refused if its other region was removed or now uses this one. (user, 2026-12-02): undone edits kept until a new edit, so they
  can be applied again.
- ~~**Manual-changes marker**~~ Done (2026-12-02): "✎ N edits" after the region's kind. In the regions table (user, 2026-12-02): show whether a region has
  hand edits (strokes, fills, gradients, lines, combines) on top of its starting mask.
- ~~**Download all region masks in one bundle**~~ Done (2026-12-02): "Download all masks",
  `GET /api/projects/{id}/regions.zip` (stored ZIP, `<name>-mask.png`). (user, 2026-12-02): e.g. a ZIP of every
  region's full-resolution `mask.png`, named after the regions.
- ~~**Reset button for the brush/fill Tolerance slider**~~ Done (2026-12-02), with the value shown. (user, 2026-12-02): back to the default
  0.10.
- ~~**Flow-style region growing**~~ Done (2026-12-03): **Grow + / Grow −** (`Edit::Grow`,
  `engine::edits::grow`). Worked at ~2000 px wide: brightness, colour relative to brightness
  (opponent colour / (L + 0.05)), hue (only where there is colour) and texture (5x5 brightness
  spread) against the clicked 5x5 patch, weighted 0..1 by the sliders; similarity falls to one
  half at a distance set by Sensitivity; the 8-connected area more than half similar from the
  click, plus partly similar pixels just outside it, feathered, scaled up into the mask. 0.19 s
  a click on batch03b; clicking the bright open water takes it and stops at the dark
  reflection, and also takes the patch between the near bushes that water detection misses.
  (user, 2026-12-02): click to grow a region outward with
  selection sliders for feathering, sensitivity, hue, colour, brightness and texture. Use
  case: the water has light and dark parts; clicking a bright part of the water should add the
  bright water.
- ~~**Collapsible Regions section**~~ Done with the layout reorganisation (2026-12-02): put the regions panel in an expander that
  can be minimised, so the adjustment sliders sit right under the image.
- ~~**Survey other astro editors' tools**~~ Done (2026-12-02): `docs/editor-survey.md`
  (Siril, PixInsight, GHS, GraXpert, Seti Astro Suite Pro, RC Astro, JR macros, AstroWizard,
  Sequator, Starry Landscape Stacker; operations by kind, licences, and an order for M4).
- **Per-slider reset buttons** (user, 2026-12-02): deferred; double-click (in the tooltip)
  resets a slider for now. The default tick is done: a `<datalist>` tick at 0 on every
  adjustment slider.
- ~~**Star reduction slider**~~ Done (M4 stars, 2026-12-02). Asked by the user (2026-12-02), in the spirit of StarXTerminator's star
  reduction: shrink and dim stars by an amount. Builds on the starless/star split above
  (the M1 star detection gives positions and sizes; a morphological or PSF-based shrink, then
  recombine).
- ~~**Colour management of the export**~~ Done (2026-12-02): `imageio::color` (D50 colorants
  from primaries by Bradford, ICC v4 matrix/TRC profiles with the sRGB curve, colorants and
  descriptions read from a source profile). The edited values (sRGB curve in the working
  primaries: sRGB for DNGs, the source TIFFs' profile otherwise) are converted to sRGB
  (default), Display P3 or the source profile, and the profile is embedded in the TIFF and the
  JPEG (`…/export/export.tif?space=srgb|display-p3|source`); `GET …/color` names a usable
  source profile; a select by the export buttons. Checked with LittleCMS: P3 converted back
  to sRGB matches the sRGB export within 8-bit rounding. Still to do: the viewer shows the
  working values as sRGB, so with a wide-gamut source TIFF it is less saturated than the
  export (convert the tiles and the proxy render to sRGB as well).
- ~~**Crop and rotate before exporting**~~ Done (2026-12-02): `adjust::framing` (angle, crop
  on the straightened canvas, the largest centred crop of the image's shape by default, crops
  pulled inside the turned image), `PUT /api/projects/{id}/framing`, applied last by the export
  (Catmull-Rom; a plain crop is copied). "Straighten & crop" panel: angle slider and field,
  Straighten (drag along the horizon; near-vertical lines are made plumb), Draw crop with an
  aspect ratio, the frame with thirds in the viewer. batch03b at 3.2°: 6476 × 4318 (PhotoLab's
  6474 × 4316); export 1.25 s. (user, 2026-12-02): straighten (small-angle rotation)
  and crop, applied by the export (and shown in the viewer as a frame); PLAN's "Export: global
  finishing (crop, straighten, final curve)" step.
- ~~**Show/hide all regions**~~ Done (2026-12-02): "Show all" header row, half-ticked when some show. (user, 2026-12-02): a checkbox in the regions table header that
  ticks or unticks every region's show checkbox.
- **Halo between trees/horizon and sky** (user, 2026-12-02). The edge-aware masks fixed the
  treeline ramp; the rest (the user's export, 2026-12-02: a pale, starless band around every
  branch of the big tree) is wind: the branches moved between frames, so the stack has a
  20–40 px zone of partly-tree, partly-sky pixels (soft matte 0.1–0.9) around them, and Sky
  −1.5 EV next to Ground +0.6 EV lifts the blurred tree almost to the darkened sky. Done:
  a detected **Trees** region (`engine::regions::trees`: the ground above the far skyline,
  fading out over 3% of the height below it, water taken out; `skyline` follows the lowest
  sky seen in each column, through the gaps under the branches). A new layer on Trees starts
  as a copy of the Sky layer; with Ground − Trees, the bands are gone and the distant
  mountain loses its pale outline. Sharper foliage at the source was tried (2026-12-02) and
  dropped: near the skyline, where the frames disagree, the ground was rebuilt from the
  frames agreeing with the one with the most detail (the anchor). On batch03b it barely
  helped (partly-sky matte 2.05% → 1.97% of pixels) and left that area about 2.6 frames deep
  instead of 8 (noisier). The reason (`astro-stack warp --dump`): every frame's branches are
  already as soft as the stack's (blurred within each 25 s exposure; detail 1.22–1.36 across
  frames, no offset between them at the tree), so no choice of frames is sharper. Crisper
  trees need a short exposure for the foreground (e.g. a high-ISO frame through
  `--ground-frame`), or the Trees region at edit time. Done (2026-12-02): a detected Trees
  region is subtracted from every detected Ground region (and a newly detected Ground
  subtracts detected Trees), as an ordinary combine edit that undo takes back; the UI then
  gives the new Trees region a layer from the Sky layer's settings, when there is one. (user, 2026-12-02): improve the transition band where
  the treeline and horizon meet the sky (the soft matte edge shows as a halo after edits).
- ~~**Reorganise the project page layout**~~ Done (2026-12-02): Frames and Stack (with Settings
  inside) are collapsible and fold once a stack is finished (Stack opens again while one
  runs); the result is two columns, the viewer and a collapsible Regions section on the left,
  the adjustments in a sticky side panel on the right with tabs (Stretch, then one per layer
  in the order they apply) and the sliders stacked vertically; one column below 1000 px. The
  request was:
  1. Move Settings into the Stack section, and make that section collapsible.
  2. Make the Frames section collapsible.
  3. Once a stack is complete, collapse the Stack and Frames sections.
  4. Move the adjustments to the right of the result viewer, one tab per adjustment layer,
     with each layer's sliders as a vertical stack in that side panel.
- ~~**Collapsible adjustments panel**~~ Done (2026-12-02): "▶" folds it into a "◀ Adjustments" strip; a fitted image refits to the new width. (user, 2026-12-02): the side panel folds horizontally into
  the right edge, and the image widens to use the space.
- ~~**Wider page**~~ Done (2026-12-02): 1600 px (asked for 1300, then 1600). (user, 2026-12-02): allow the main container up to 1300 px wide (now 1000).
- **Better water and tree detection** (user, 2026-12-02, after the M3 exit check). Water done
  (2026-12-03): the old mirror test compared only brightness with the mirrored point, so
  foliage spanning the waterline (dark mirrors dark) and wind-blurred leaves ("horizontally
  smooth") passed. The mask is now worked out at ~900 px wide from three measures per pixel,
  averaged over 5x5 on the water side: colour against the mirrored point (water shows the
  colour of what it reflects), fine texture (horizontal log-luminance gradient at half
  resolution) and brightness against the mirrored point; a score below 2.2 seeds water,
  smooth areas (texture < 0.005) join it, and pixels up to 3.0 connected to water grow it. On
  batch03b (measured: water ≤ 1.7, foliage, rocks and bushes ≥ 2.5) the big tree, the rocks
  and the bushes are out, the reflection and the rippled strip along the far shore are in
  (15.3% of the image, was 19.4% with the foliage); still missed: the small patch of water
  between the near bushes. A test has a green, textured tree across the waterline that the
  old detector called water. Was: water
  takes in dark foreground (batch03b's bottom-left bushes) and misses rippled or darker
  reflections at some tolerances; trees against the sky are detected now (see the halo item); the matte keys the far-left
  tree's deep canopy gaps as only 0–30% sky.
- ~~**Better edge snapping for the brush.**~~ Done (2026-12-03), measured with
  `cargo run --release -p cli --example snap_eval -- <stack dir>` (snapped strokes along the
  treeline against the stack's matte). Two changes: the colour a stroke takes comes from what
  the region already holds within twice the brush radius (adding; what it leaves out when
  subtracting), so a stroke centred on the edge takes the sky instead of a sky/tree average,
  and when the brush also covers a clearly different colour, pixels between the two take the
  fraction of the way (soft band, sky gaps). batch03b, radius 60: region holding sky above,
  stroke centred on the edge: error 0.377 → 0.086, sky missed 54% → 5%; stroke 0.4 r into the
  sky: error 0.104 → 0.070, soft-band error 0.29 → 0.13. The remaining "sky on ground" is the
  far-left tree, where the matte itself is wrong (its canopy gaps). Same speed. Snapping
  works but needs improvement (user, 2026-12-01).
  Ideas: compare colours in a perceptual space and on a local scale rather than one tolerance;
  take the reference from the start of the stroke or a sampled patch, not only the centre line;
  include the soft transition band at the treetops; use texture as well as colour (dark bushes
  vs dark reflections); a wider guided-filter radius for hair-like edges.
- ~~**Viewing boost while painting.**~~ Done: exposure (−2 to +5 EV) and contrast sliders in
  the viewer, display only (a CSS filter on the image tiles, not on the region overlays).
- ~~**Usage guide with suggested edits**~~ Done (2026-12-03): `docs/guide.md`, also the app's
  **Guide** page (`/guide`: the same file built in, rendered with `pulldown-cmark`; a test
  checks every contents link has its heading). The worked example is batch03b's settings. (user, 2026-12-02): a guide to using the app, covering
  the workflow from frames to export (stack, regions, layers, stretch, stars, straighten and
  crop, export colour space), and suggested edits for a typical nightscape: which regions to
  make, which layers to add, and the slider changes to start from (for example the Sky layer's
  exposure, black point, Keep colour and Colour boost, the Ground and Trees layers, noise
  reduction, star reduction), with the reasons for each.

- **Matching a DxO PhotoLab edit** (user, 2026-12-03): batch03b's stack finished in DxO
  (`A7400472_DxO-mwstack_DxO.tif`) reproduced with the app's own controls, fitted region by
  region (the DxO image warped back onto the stack's grid; our pipeline's exposure, white
  balance, black, contrast, saturation and an 8-point curve fitted per region on starless data
  in display space; stars separated at −0.6 EV; Local contrast matched on the Milky Way's
  8–60 px structure). Result: sky, lake, forest within 1–5% of DxO's brightness, Milky Way
  core structure 0.0188 vs ~0.019, stars' prominence matched; remaining: the twilight band
  ~12% brighter, the deepest forest shadows darker. Needed: Local contrast up to 3 (was 1;
  DxO's look is ~2.7). Possible next: a "match a reference edit" feature doing this fit in
  the app.

- **"Match a reference edit"** (follow-up of the DxO match, 2026-12-03): in the app, take a
  finished image of the same stack (e.g. a DxO PhotoLab export) and set each region's layer to
  match it, ready to fine-tune. The steps exist as scripts (scratch, not in the repo): warp the
  reference back onto the stack's grid (undo the straighten and crop; offset by phase
  correlation against our own export), then per region fit exposure, white balance, black,
  contrast, saturation and an 8-point curve on starless data in display space (robust least
  squares, several starting exposures because a clipped start has no gradient), regions
  inside another fitted on top of it (the horizon band on the sky); star brightness from
  how far stars stand out of the sky, Local contrast from the Milky Way's 8–60 px structure.
  Port the fit to Rust (server side, on the proxy) with an upload and a "Match" button.
- **Fit determinism and the twilight band** (follow-up, 2026-12-03): refitting the Sky layer
  on the same data gave a different curve in a second run (curve points at different
  quantiles), and the Horizon band was then fitted on top of that curve, not the one in the
  project; its curve caps the band's brightest tones at 0.60. The band stays ~12% brighter and
  a little yellower than DxO's. Find why the refit differs, then refit the band on the Sky
  layer as applied.
- **The far-left tree's matte** (follow-up, 2026-12-03): batch03b's matte keys the big tree's
  visible sky gaps as only 0–30% sky, so edits there follow the ground's settings; strong
  Local contrast (2.7, as in the DxO match) then shows pale blotches in those gaps. The brush
  snapping evaluation found the brush correct and the matte wrong there. Improve the matte's
  crown key for canopy gaps against twilight sky (see the soft matte guards in M1).
- **Water patch between the near bushes** (follow-up, 2026-12-03): water detection still
  misses the small patch of open water between batch03b's near bushes (bottom centre); Grow +
  takes it in a click. Possibly: grow detected water into smooth areas whose colour matches
  the water already found, not only the mirror's.
- ~~**Crushed ground shadows**~~ Done (user, 2026-12-03: "the Ground exposure looks too dark"
  in the DxO example): the first step of the adjustments, `n = max(v - 0.9 bg, 0) / top`,
  clipped everything darker than the sky's background to 0 before any layer (batch03b: 20% of
  the Ground pixels had a channel at 0, 14% all three), so no layer could bring that shadow
  detail back. Now not clipped (the stretch clips at the end, so nothing changes without a
  lift), and a layer's Black point goes to −0.2 (lifts the shadows; slider −0.1..0.3).
  Refitted Ground, Water and Trees: Ground's 10th percentile 0.009 → 0.023 (DxO 0.025), Trees'
  0.024 (DxO 0.019); the guide's example updated.
- ~~**UI: region display above the image, side panel fit, layers per region, softening**~~
  Done (user, 2026-12-03): the Tint / Outline / Solo / Hidden buttons moved above the image
  (right); the side panel fits its width (range inputs and rows shrink and wrap; it scrolls
  up and down without a visible scrollbar, nothing sideways); every new region gets a layer
  (Trees from the Sky layer's settings), removed with it; Sharpen −1..2 (below 0 softens the
  1 px detail).
- ~~**Soften slider**~~ Done (user, 2026-12-03): Detail → **Soften** 0..1, toward a 4 px blur
  (`detail::SOFT`) of the brightness and the colour (fields `l_soft`, `chroma_soft`); the
  renderers' margin grows to 3 × 4 px. batch03b's lake at 1.0: fine texture 0.0017 → 0.0007;
  export time unchanged. Tested: a fine checker evened out; tile = export with it on.
- ~~**Push a region's edge**~~ Done (user, 2026-12-03: push the tree/sky boundary into the
  tree so the lightened trees get no halo, limited by a box or a freehand shape):
  `Edit::Push` (`engine::edits::push`: an exact Euclidean distance transform from the
  region's outline, grow or shrink by a distance with a feathered edge, optionally only inside
  a closed outline, computed on the area's bounds). `into` gives other regions a live Subtract
  of the pushed one (skipped if it would loop). UI: **Push edge** tool (Distance, Feather,
  Into, Where: Box / Freehand / Everywhere; a Box tool in the viewer). batch03b: Sky pushed
  6 px into Trees with the trees lightened by 1 EV removed the pale rim along the far
  treeline in 1.4 s; in the big tree's canopy every sky gap grows by the distance, so limit the
  area there.
- ~~**Advanced settings toggle**~~ Done (user, 2026-12-03: simplify the dialogs, show only
  the minimum for a decent edit by default): one checkbox above the image (local storage);
  off, the layers show Exposure, Black point, Temperature, Tint, Contrast, Saturation, Noise,
  Local contrast; the stretch Strength, Keep colour, Colour boost; the stars Brightness,
  Reduce; the regions Pan, Paint ±, Grow ± (Sensitivity), Push edge and the Detect row. Any
  setting away from its default always shows. Ground tab: 27 controls → 8.
- **Mac app** (user, 2026-12-03): started. `crates/desktop` (own workspace, out of CI and
  Docker): Tauri 2 starts the `server` crate on 127.0.0.1 (a free port) with its data in the
  app's data folder and the bundled UI, and opens it in a native window (WebKit); downloads
  (exports, masks) go to Downloads; dropped files reach the page. `cargo tauri build` makes
  the `.app` and `.dmg`, signed ad hoc (runs on the building Mac). Next:
  1. ~~Open frames in place~~ Done (2026-12-03): `Project::source` (a folder read in place:
     listed, stacked, never written or deleted; no raws deadline); `Config::pick_folder` (the
     app's native picker; absent on a server, so Docker stays upload-only); routes
     `GET /api/local`, `POST /api/local/pick`, `PUT /api/projects/{id}/source`; uploads and
     frame deletion refused for folder projects. UI: **Open a folder…** on the projects page,
     **Use a folder in place… / Choose another folder… / Use uploads instead** in Frames.
     Tested: the API test stacks the CI batch from its folder, untouched afterwards.
  2. Native menus (About, Preferences for the data folder, Reveal export in Finder).
  3. Signing for sharing: an Apple Developer ID (the user has none yet, 2026-12-03), then
     `signingIdentity`, hardened runtime, notarisation (`xcrun notarytool`) and stapling, in
     a release script; a universal binary (arm64 + x86_64) if Intel Macs matter.
  4. Check the UI in Safari/WebKit (the app's renderer): viewer, sliders, drag tools. Found
     (2026-12-03): the app's WebKit view shows no JavaScript dialogs (confirm/alert/prompt
     answer no/nothing), so Delete project did nothing; now confirmed in the page. Keep the
     UI free of browser dialogs. Downloads (2026-12-03): the window has no download bar, so
     exports saved silently into Downloads and looked broken (clicked twice: two copies); now
     the page says "Preparing the … export" at once and the app shows "Saving … / Saved to
     Downloads: name" (or a failure) in the window.
  5. The loopback port is open to other local processes: add a per-launch token the page
     must send, before sharing the app.
- ~~**Pinned header and image (editor layout)**~~ Done (user, 2026-12-03): the window's header
  is pinned and holds the project's name, state and Delete (the error banner under it, both
  through portals); Stack moved inside Frames (its downloads too); the Result fills the
  window under the header: the image takes the left column's whole height, the region tools
  float over its top edge (a portal into a toolbar element the viewer hosts outside its own
  pointer handling), and the right panel (Regions, Straighten & crop, Adjustments) scrolls on
  its own. Below 1000 px wide: one column as before.
- ~~**Header and panel tweaks**~~ Done (user, 2026-12-03): the Frames section (with Stack) is
  a menu in the header right of the state badge, its contents a drop-down panel; the zoom
  controls sit over the image's top right; the regions' Show buttons are at the top of the
  Regions section; opening a region's layer in Adjustments selects that region for the tools,
  and the selected region is drawn strongest (Tint 0.45 vs 0.15, Outline 1 vs 0.35).
- ~~**Guide drawer, full-screen image**~~ Done (user, 2026-12-03): **Guide** opens the guide in
  a drawer over the page (the project under it keeps its zoom, tabs and selection; the guide
  keeps its place, also across restarts; contents links scroll the drawer; Esc closes); `/guide`
  stays as a page. **⛶** over the image: the image area fills the window (and the screen where
  the webview allows the Fullscreen API), refitted; Esc or the button leaves.
- ~~**Fine controls on the sliders**~~ Done (user, 2026-12-04, as the user chose: a modifier +
  scroll, and up/down arrows). `ui/src/fine.rs`: Option + scroll over any slider (or its row)
  moves it one of its own steps per 40 px of scroll (a mouse notch; trackpads accumulate),
  Option + Shift ten (Shift turns the wheel sideways on a Mac: the larger axis is taken);
  `Steppers` (▲ ▼) after every range input, one step per press, repeating while held (400 ms,
  then every 60 ms, as fast as the preview redraws). Both fire `input` per step and one
  `change` at the end, so each slider's own handlers apply and save. Still open from the first
  idea: typing an exact value, and finer steps near zero for the sensitive settings.
- ~~**Adjustments folds**~~ Done (user, 2026-12-04): a `details` like the other sections
  (Show edits on the first row inside it).
- ~~**RC Astro tools: StarXTerminator, BlurXTerminator, NoiseXTerminator**~~ Done (user,
  2026-12-04), through RC Astro's own command-line tool (`/Applications/RC-Astro/CLI/rc-astro`,
  v2.6.9, format 6; its integration guide is `README-DEVS.md` beside it). Server `rcastro.rs`:
  `GET /api/rc-astro` lists the products, their licence state (the computer/account part of the
  message cut) and their controls from `rc-astro <tool> --json`; `POST /api/projects/{id}/
  rc-astro` runs the chosen tools in RC Astro's order on the stack's linear data (32-bit float
  TIFF out and back, `--json` events for progress, exit 77 = unlicensed, `--host
  astro-landscape-stacker-<version>`), BlurXTerminator then NoiseXTerminator giving the working
  image and StarXTerminator's `--stars` image (× the matte) the star layer; `adjust::
  rewrite_working` rewrites the result tiles, guide, proxy, linear image and star layer from it.
  `DELETE` goes back (from `stack.tif`, never changed). The server builds every option itself
  from the tool's description (checked type, range, choices, modes, `disabledIf`), so nothing
  from the page reaches the command line as text. State in `Project.rc_astro` (`applied`,
  `version` for tile caches, progress); a new stack clears it; a restart mid-run says so.
  UI `rcastro.rs`: the controls built from the description (groups, `visibleIf`/`disabledIf`,
  modes; options/engine groups under Advanced). Licence terms followed: only the user's own
  installed copy is called (the desktop app finds it; a server only with `ASTRO_RC_ASTRO`, for
  one person's use, §5), nothing of RC Astro's is bundled or shown (no icons, §3, §7), and its
  outputs are never used to tune or compare the app's own separation or denoise (§10).
  Measured on batch03b (33 MP, M-series GPU): all three in 43–46 s; going back 3 s.
- ~~**Rename to astro-landscape-stacker**~~ Done (user, 2026-12-04): the name everywhere (UI title
  and header, guide, README, the desktop crate and app, `astro-landscape-stacker.app`, the
  Docker image's paths, compose service, CI tag, the ICC profiles' descriptions). Kept: the
  `astro-stack` and `astro-server` programs (they never had the full name). Carried over: the
  Mac app's identifier is `app.astrolandscapestacker.desktop`, and on first launch it moves the
  old data folder (`app.astrostacker.desktop`) to the new one; the browser's saved settings are
  read under their old keys once and saved under the new; the Docker volume keeps its old name
  (`astro-stacker_astro-data`, pinned in compose.yaml) so its projects stay whatever the
  checkout's folder is called. Left to the user: the local folder `~/Workspace/astro-stacker`.

- **GraXpert test: done** (2026-12-05). On batch03b at the preview's size (2048 px; GraXpert
  1.0.1 AI model, 9 s per run on the GPU), sky only, the spread of the sky background's level
  across cells (25th percentile per cell, thousandths of the stretch's white; lower is flatter):
  none 154 (near the horizon 187); **ours degree 2: 35 (67); ours degree 4: 23 (46)**;
  GraXpert on the whole image 84–107 (123–140; it reads the dark ground as background,
  under-corrects above the horizon and brightens the lake); GraXpert with the ground filled by
  our fit's surface 35–39 (43–60), best at smoothing 0: 35 overall, 43 near the horizon, and a
  smaller worst range (235 vs our 332). So: not clearly better, and only usable with our mask
  doing the work; not integrated. Its edge near the horizon says a more local surface would
  help there: the next step is our own **RBF (local) option** for Fit, or horizon-aware
  weighting. Tools kept: `crates/adjust/examples/bg_fit.rs` (our fit on raw data); the Python
  harness (prep, fill, compare) was in the session's scratch folder. One image only: worth
  repeating on a light-polluted batch before deciding for good.
- (Original note) **Sky-gradient tools: test GraXpert against our Sky background fit** (user, 2026-12-04; to
  revisit). The question: is GraXpert (or another gradient tool) worth integrating?
  - What we have: **Sky background → Fit** (`adjust::background`): a smooth surface (degree 1
    tilt, 2 bowl) fitted to the sky region only, stars and the Milky Way core ignored, then
    taken out. Because it uses the sky mask, the ground never biases it.
  - GraXpert: free, open source (GPL-3), installed here (`/Applications/GraXpert.app`; also a
    PixInsight script and a Siril script folder). Its AI background model handles irregular
    gradients (a lumpy light-pollution dome, uneven airglow) better than a smooth surface; it
    has a command line (`GraXpert -cli -cmd background-extraction <in> -output <out>`, with
    subtraction/division and smoothing options; check its `--help` first) and reads/writes
    TIFF and FITS, so it could be called like RC Astro (`server/src/rcastro.rs`).
  - The catch for nightscapes: GraXpert (like Siril's and PixInsight's whole-frame tools)
    expects an all-sky deep-sky frame; a landscape foreground tends to be read as background and
    pulls the model down near the horizon, exactly where a nightscape's gradient is strongest.
    It would have to run on the sky layer only (`stack-sky.tif`) and be blended back through
    the matte (`stack-mask.png`). And some gradients (twilight glow) are wanted, not removed.
  - Siril (installed: `/Applications/Siril.app`, `siril-cli`): background extraction by RBF
    or polynomial, the same whole-frame limitation; its RBF mode is the idea most worth
    borrowing for our own fit.
  - **The test (about 30 minutes):** on batch03b, run GraXpert's command line on the sky
    layer (linear float TIFF, as for RC Astro), blend the result through the matte, and
    compare with our Fit (degree 2) at the same stretch, especially along the treeline and the
    horizon glow; look at the residual (original − result) for each. Then:
    - GraXpert clearly better: integrate it like RC Astro (sky layer only, through the matte,
      the user's installed copy, a section in the side panel).
    - Not clearly better: improve our own fit instead: an RBF (more local) surface option and
      horizon-aware weighting; our masks are the advantage the whole-frame tools lack.

- **Export and import a project's settings** (user, 2026-12-04). Save everything that makes an
  edit (stack settings, regions, adjustment layers, stretch, stars, straighten & crop, RC Astro
  choices) to one file, and bring it back into this or another project, whole or by section.
  - Format, suggested: a **zip of JSON and PNG** (`.alsettings` or `.zip`): `manifest.json`
    (format version, app version, source image size, which sections are inside),
    `settings.json` (the `api::Project` fields above, as the API already serialises them), and
    per region its `mask.png` and edit history; optionally the stack itself (`stack.tif`,
    `stack-mask.png`; 100+ MB) for a complete hand-over, as a separate choice. Why not
    msgpack/protobuf: the settings are a few KB, the zip's deflate already shrinks JSON as well
    as msgpack would, JSON stays readable and diffable and is already what serde produces;
    protobuf adds a schema toolchain for no gain here; nanomsg is a messaging library, not a
    file format. The server has a zip writer (`server/src/zip.rs`, stored only: add deflate,
    and a reader).
  - Import, like the guide: an **Import…** button opens a drawer on the left listing the file's
    sections, each with its own **Import** (and the side panel's sections could each get an
    import button that opens the drawer at that section). Questions to settle: regions from an
    image of another size (scale the masks, or re-detect the automatic ones and replay hand
    edits), layers that refer to regions by id (match by name/kind), merging vs replacing.
  - API sketch: `GET /api/projects/{id}/settings.zip`, `POST /api/projects/{id}/settings`
    (multipart: the file and the sections to take).
- **Apply a worked example from the guide** (user, 2026-12-04): beside each worked example's
  settings (the DxO match, the suggested edits, the cheatsheet recipes), a button that copies
  them into the open project, e.g. "Apply to the Sky layer". The guide's Markdown would carry
  them as a fenced block the renderer turns into the button (```` ```astro-settings ````, JSON
  in the same shape as the settings export, with the target: a layer by region kind, the
  stretch, the stars); shown on GitHub as plain JSON. Works in the guide drawer over a project
  (applies to that project, through the import path above); on the `/guide` page without a
  project, the button is off. Ask before replacing a layer's existing values (or apply as a new
  layer).
- **Small pictures in the guide** (user, 2026-12-04): a few small JPEGs (crops of about 600 px,
  50–100 KB each): the Matte view, before/after of the sky colour and star reduction, the
  region tools over the image, the Push edge halo fix. In `docs/images/`, linked relatively so
  they show on GitHub too; trunk copies them into the UI build (a `copy-dir`), served next to
  the guide, not compiled into the wasm (keeps it small). From the user's own photos.

- ~~**Duplicate a region**~~ Done (2026-12-05): **Duplicate** on each regions-table row; `POST …/regions/{rid}/duplicate` copies the region folder under a new id (not auto, no redo), names it "<name> copy" (then "copy 2"…), places it after the original and its earlier copies, and copies its adjustment layers. Original note: a **Duplicate** button on each row of the regions
  table, making "<name> copy" with the same mask (`mask.png`) and edit history, as a custom
  region (so a new stack doesn't re-detect it), with its own adjustment layer. Uses: edit a
  variant of a region without losing the original (a tighter Trees for sharpening), or split a
  region by duplicating then subtracting. Questions: copy the layer's settings too (likely
  yes, as an option), and whether the copy follows the original after a new stack (no: it is
  its own region). Server: `POST /api/projects/{id}/regions/{rid}/duplicate`, copying the
  region's folder under a new id.

- ~~**RC Astro runs open the Frames menu; its log belongs in the Stack log**~~ Done (2026-12-05): Frames/Stack open only for an active stack job; `rcastro::RunLog` appends "RC Astro: …" lines to `stack/log.jsonl` and the project's event channel. Original note:
  - The bug: `api::Project::busy()` includes `rc_astro.running` (so a stack and an RC Astro run
    can't overlap), and the project page opens Frames and Stack whenever the project is busy
    (`ui/src/project.rs`, the effect after "Frames and Stack fold away"), which was meant only
    for a stack in progress. Fix: open them on `p.job` being active, not on `busy()` (and check
    the other `busy()` uses in the UI: the frame checkboxes' disabling during a run is right).
  - The log: send RC Astro's progress to the **Log** expander (Frames → Stack) as lines like the
    stack's (`RC Astro: BlurXTerminator 45 %`, the tool's version, device (GPU/CPU), warnings,
    errors, "done in 43 s"), from the server's run (`server/src/rcastro.rs`: append to
    `stack/log.jsonl`, or its own `rc-astro.log` the UI shows in the same expander) — without
    opening the menu by itself; the RC Astro section's status line stays as it is.

- ~~**Star reduction weaker in exports than on screen**~~ Done (2026-12-05). Confirmed on
  batch03b: at Reduce 1 the preview kept 42 % of the starlight and the export 50 %; seen at the
  preview's scale the export's stars covered 1.6× the preview's area; and bright stars barely
  shrank at all (the curve only fades pixels below about 5 % of white). Now: a fully reduced
  layer `stack/stars-reduced.f16` (+ proxy, made from it reduced in size), made once per star
  layer (`adjust::stars::reduced_layer`: each star narrowed keeping its peak, `(y / peak)^3`
  with the peak within `peak_radius` (4 px at 7000 wide), then the halo fade squared); Reduce
  blends towards it, eased (`w = 1 − (1 − r)²`). The blend is linear, so the preview and the
  export agree (total starlight equal to 4 decimals). Erosion was tried first: too strong (stars
  gone, the starless image's flaws showing as dark rings). Export at 100 %: star pixels 1.03 %
  → 0.69 % at Reduce 1, bright stars visibly smaller. Original note: Likely cause (to
  confirm): **Reduce** isn't a shrink but a curve on each star-layer pixel
  (`adjust::Stars::process`: `x · (x / (x + 0.05))^(4 · reduce)`, normalised linear), which
  fades faint pixels (halos) far more than bright ones (cores). That depends on resolution: the
  preview works on the proxy (about 2400 px wide, `stars-proxy.f16`, area-averaged), where a
  star's light is spread into fewer, dimmer pixels that fall in the faded range, so stars
  shrink a lot on screen; the export works at full size (`stars.f16`), where a star's core
  pixels are bright and mostly kept. The server's adjusted tiles at 1:1 should show the
  export's (weaker) look.
  - Confirm: one project, Reduce 1; compare the preview at Fit, the server-rendered tiles at
    1:1, and the export, on the same crop; measure star sizes (FWHM, or the area above a
    threshold) in each.
  - Fixes to weigh: make the curve scale-aware (evaluate it on the star layer blurred to the
    proxy's scale, or scale the 0.05 knee by the resize factor) so preview and export agree;
    or a real shrink: a morphological erosion (min filter) of the star layer with a radius in
    full-size pixels (scaled for the proxy), blended by Reduce, as PixInsight's star reduction
    does; both on the app's own and on StarXTerminator's star layer.

- ~~**Refresh the folder and restack**~~ Done (2026-12-05): `POST /api/projects/{id}/frames/refresh` (`api::FrameRefresh`: added, removed, changed since the last stack started; the frame metadata follows), **Refresh** under Frames for a folder project with a one-line summary; **Restack** in the header after the state badge, asking first (what a new stack redoes; RC Astro mentioned when used). Checked: outside edits reported right; a restack kept the 7 regions (detected found again, edits replayed, copies kept), the layers and the star settings, and cleared RC Astro. Original note: for a project reading a folder in place
  (`Project.source`), a **Refresh** button that scans the folder again (frames added, removed
  or re-exported, e.g. after editing them in DxO) and shows what changed; and a **Restack**
  button (in the header, beside the state badge) that runs the stack again with the same
  settings without opening the Frames menu. To note in the UI: a new stack starts RC Astro's
  tools over (they ran on the old stack), re-detects the automatic regions and replays hand
  edits on them, and keeps the adjustments.
- **Clean up what development left behind** (user, 2026-12-05). Found on 2026-12-05:
  - Session scratch (`/private/tmp/claude-501/…/scratchpad`, 6 GB: the DxO match files, edge
    and foliage experiments, the test server's data `uidata`, RC Astro test crops): temporary,
    cleared on reboot; delete once nothing in it is needed (the DxO comparison scripts in
    `wscripts` were one-off and are not in the repository).
  - The test server (`target/release/astro-server` on 127.0.0.1:18090, its pid in the scratch
    folder's `uiserver.pid`): stop it at the end of the work.
  - The old Mac app's leftovers, now that the renamed app moved the projects (only
    `~/Library/Application Support/app.astrolandscapestacker.desktop`, 2.2 GB, remains):
    `~/Library/WebKit/app.astrostacker.desktop` (1.4 MB) and
    `~/Library/Caches/app.astrostacker.desktop` (74 MB), safe to delete.
  - Build outputs (regenerable): `target/` 38 GB, `crates/ui/target/` 10 GB,
    `crates/desktop/target/` 7.2 GB (`cargo clean` in each when space is needed); in
    `crates/desktop/target/release/bundle/macos/` a stale `rw.53483.astro-stacker_….dmg` from
    a failed dmg build. The installed app is `/Applications/astro-landscape-stacker.app`.
  - `crates/desktop/gen/` (Tauri's generated schemas, ignored) and `.DS_Store` files (ignored).
  - Test data `testdata/` (5 GB, ignored: batch03b, 06a, 14a, 15a, ci, ci-release): keep what
    the tests and the guide's examples need (`ci` for CI), drop the rest.
  - `~/.cache/uv` (9.8 GB; uv's package cache, numpy/tifffile/pillow for the analysis scripts
    among it): `uv cache prune` or `uv cache clean`; shared with other projects, so the user's
    call.
  - Not ours to touch: RC Astro's own cache (`~/Library/Caches/rc-astro`), GraXpert, Siril.

- ~~**Star size with StarXTerminator**~~ Done (2026-12-05): once StarXTerminator has run, "StarXTerminator's stars" Reduce and Brightness sliders in the RC Astro section, the same settings as Adjustments → Stars (the star settings now live on the project page, shared by both panels); moving them turns on Separate stars. Original note (user, 2026-12-05: "a slider for star size / reduction
  rate?"). StarXTerminator has no such setting (its options: write the stars image, unscreen,
  tile overlap; the app fixes the first two). Star size comes from elsewhere: BlurXTerminator's
  **Sharpen Stars** and **Adjust Star Halos** (negative shrinks halos) make stars smaller in
  the image itself, and the app's **Stars → Reduce** works on StarXTerminator's star layer once
  applied. To do: under StarXTerminator in the RC Astro section, a **Reduce** slider (and
  **Brightness**) that is the same setting as Stars → Reduce, with a note that it applies to
  StarXTerminator's stars, turning on **Separate stars** when moved; depends on fixing
  Reduce's strength in exports first (the item above: a real, scale-aware shrink), so the
  slider means the same on screen and in the export.

- **Cancel a stack** (user, 2026-12-05): **done**. **Cancel stack** in the header (in place
  of Restack while a stack is queued or running) and **Cancel** beside the Stack button.
  `POST /api/projects/{id}/stack/cancel`: a queued stack is cancelled at once (the worker skips
  it); a running one stops at its next log line (`Emitter::line` unwinds with `jobs::Cancelled`,
  told apart from a crash; from the regions' update on, it runs to the end). New
  `JobState::Cancelled`. A stack is now made in `stack-new/` and replaces `stack/` only when it
  succeeds (renamed aside, then removed), so the last stack stays viewable and editable while a
  new one runs and survives a failure, cancel or server restart; `Project.previous` keeps its
  job meanwhile and `Project::stack_job()` is "the stack in place" (viewer, adjust, export, RC
  Astro, regions, frame refresh). RC Astro's state is cleared only when a new stack replaces
  the old. Region edits are still refused while a stack runs (it rebuilds them at the end).
  Needs about twice the stack's disk space during a run. Tested on the CI batch
  (`check_cancel`). RC Astro runs cancel too (2026-12-05): **Cancel** beside the RC Astro
  progress bar, `POST /api/projects/{id}/rc-astro/cancel` kills the tool running (checked on
  the real `rc-astro`: it exits at once, no helper processes left) and the run ends as
  "Cancelled" with the image as it was; refused once the run is writing its result.

- **Rate frames on import** (user, 2026-12-05): when frames are loaded (upload, folder pick,
  Refresh), assess each one and hint whether it belongs in the stack: a rating or badge per
  frame in Frames (e.g. ✓ good / ⚠ suspect, with the reason) and a one-click "exclude the
  flagged frames" that fills `settings.excluded`; the user decides, nothing is excluded
  silently. Port the checks the Python tooling had (`~/.claude/skills/night-sky-batches/
  night_sky_batches.py`, flags described in its SKILL.md): **light** (headlamp, car or
  flashlight: part of the frame ≥ 1.5× the batch's typical level in any channel; catches red
  headlamp spill on dark trees and green/white beams), **twilight** (exposure-normalised sky
  level > 3× the night's dark-sky level), **dark** (lens cap, blocked), **bumped** (framing
  moved > 2 px against the batch's foreground signature). Possible additions from the
  stacker itself: star count and FWHM / trailing per frame (clouds, dew, wind shake), and
  the ground-light excess the stack already logs. Run it on small thumbnails (fast, at
  import, cached in `frame_meta`), compare each frame to the batch median rather than fixed
  thresholds, and show the score in the frame list and the Frames grid.

## Risks and open questions

- **Stars in the preview vs the export** (user, 2026-12-05): stars look bigger and brighter
  in the preview than in the exported image. Measure first: the same stars in the preview at
  Fit and in the export viewed at the same scale. Likely cause: the preview renders from the
  reduced proxy, so it averages the linear data and then applies the stretch and curves. The
  export stretches at full size and is only reduced when viewed. A nonlinear stretch after
  averaging lifts a star's faint wings, so small stars spread over a whole proxy pixel and look
  larger. Options: render stars from a separate proxy (the star layer reduced by max or peak,
  then a size correction); render the preview at a higher resolution when zoomed out; or apply
  the stretch per full-size pixel when making the proxy for the star layer only. The
  star-reduction work (2026-12-05) already matched starlight amounts; this is about apparent
  size.
- **Faint purple/green rings centred on the frame** (user, 2026-12-05, batch05 export):
  concentric colour bands, about ±0.5 % in colour, around the lens axis (near the image
  centre). Measured: they are already in a single DxO DNG decoded with LibRaw, so they come
  from the lens and sensor (colour-dependent vignetting, with what DxO's vignetting correction
  leaves), not from stacking. They show because the stretch and colour boost amplify faint
  chroma. Calibration: darks and bias don't cause or fix this; **flats** do (they record each
  channel's falloff). Options: (1) **flat-frame support**: the user shoots a few flats (same
  lens, aperture and focus; a tablet or a white T-shirt over the lens at dusk), and the frames
  are divided by the flat before stacking. In DxO, Vignetting would then be turned off, or the
  flat taken with the same correction applied. (2) A **synthetic flat**: fit each channel's
  ratio to luminance as a function of the distance from the optical centre (a radial
  polynomial or spline, on clear sky, stars removed) and divide it out; it can follow rings,
  which the x/y polynomial background fit cannot. (3) Check DxO first: export one frame with
  Vignetting off and on, and compare the rings.
- ~~**Fixed port; no Advanced checkbox**~~ Done (user, 2026-12-04): the Mac app's server is on
  127.0.0.1:47820 (another port if taken), so WebKit's per-address storage (the guide's
  place) lasts across launches. The Advanced settings checkbox is gone (not as useful as
  hoped): every setting and tool always shows, and RC Astro's options and engine groups too.
- ~~**Side panel order; guide on the left**~~ Done (user, 2026-12-04): a rule between each of
  the right panel's sections; Export moved out of Adjustments into its own section at the
  bottom; the guide drawer opens over the left (the image) so the right panel stays in reach.
- ~~**Stacked Frames section**~~ Done (user, 2026-12-04): the layer buttons (Result, Sky layer,
  Ground layer, Matte, Sky frames) and the view-only Exposure/Contrast moved from above the
  image into a "Stacked Frames" section first in the right panel (the viewer renders them
  through a portal); the "Result" heading went, so the image starts under the header.
- **RC Astro licence check** (2026-12-05): BlurXTerminator's licence came back "required: RC-Astro
  could not verify your license" (the other two fine, the internet reachable); the app shows it
  greyed out with that message, as designed. The user to check with `rc-astro license`.
- **Halos around bright stars** (user, 2026-12-05, batch05): **fixed** (it was our bug, not
  DxO's). With Reduce 0.81 and Brightness −2 bright stars showed a dark ring and a purple disc,
  still there after re-exporting without sharpening. Traced stage by stage (read only on the
  user's project, then the pipeline rerun on the same DNGs): a single DNG (DxO's and our
  decode) and the combined sky stack fall off smoothly; the ring appeared in the sky layer,
  made by `skyline_strip_fix`. It took every open-sky pixel with fewer than *all* frames as the
  strip above the skyline (`count >= full - 0.5`), but `count` was the clipped mean's kept
  count, which drops 1–3 frames over half the sky and more around bright stars (the star's
  wobble is rejected). There it "corrected" the sky toward the ground stack with the star in
  the (sky − ground) difference: a zero-valued moat 6–12 px out and a blue overshoot at
  16–40 px. Fix: `Combined.coverage` (frames that saw sky, before rejection) feeds
  `decompose_layers`; on batch05 the moat (127 of 188 pixels at 9–12 px were 0) and the
  +21 % blue at 20–28 px are gone, the sky layer matching the stack. The Python reference has
  the same rule. Needs a Restack. The **Halos** prototype (`scratchpad/halo/fix.py`) is
  shelved; revisit only if real optical halos remain.
- **Flaky CI test** (2026-12-04): **settled** (2026-12-05). `stacks_the_ci_batch_through_the_api`
  failed once on Linux at the grow-out check (`custom_mask()[1300 * 1600 + 800]` was 1, not 0)
  and passed on rerun: the grown area's feathered weight can land a hair under 1. The check now
  allows under 8/255.
- **ECC port accuracy** (M1). Ground alignment is what makes tracked shots work. Mitigation:
  the `opencv` crate behind a feature flag, so the rest of M1 isn't blocked.
- **Matte tuning drift.** The soft matte has many tuned constants and guards from real
  failures (batch03b ghosting, far-left tree, bubble rims, the strip above the skyline).
  Port them one-to-one first; improve later, behind parity tests.
- **Memory in Docker Desktop.** Addressed losslessly (see Status): frames and stacks are
  memory-mapped from the data volume, and batch03b runs under a 4 GB container limit; the
  default 8 GB VM is enough. `f16` frame caches stay unused (they would be lossy above ~0.03
  of full scale).
- **Raw quality without DxO** (M5). This may stay "DxO DNG recommended" for a while.
- **Wasm UI tooling.** Leptos is decided (pure Rust). If wasm UI tooling slows M2–M3, a
  TypeScript UI remains a fallback; it wouldn't change the engine, server or `adjust` crate.
- **Segment Anything model size and licence.** It's optional; decide at M3 after trying
  superpixel tools.

**Decided**
- UI framework: **Leptos**, all Rust (2026-12-01).
- Python prototype: **frozen** (2026-12-01). No further changes are planned; the user
  migrates to the Rust version once it is ready. Parity targets are the current
  `reference/python/` and `testdata/*/reference/` outputs.
- Repository: https://github.com/ssosik/astro-landscape-stacker (public).
- Licence: **AGPL-3.0-or-later** (2026-12-01), so nobody can host a closed fork as a
  service. Dependencies are compatible: all permissive except `rawler` (LGPL-2.1); later
  candidates LibRaw (LGPL-2.1 or CDDL), lensfun (LGPL-3; database CC BY-SA 3.0) and Segment
  Anything (Apache-2.0) are compatible too. The UI header links to the source, as AGPL section 13
  requires for a hosted copy.

- Uploads: at most **20 GB** per batch; the original raws are **kept for 2 hours after the stack
  job finishes** (so a re-stack with other settings needs no re-upload), then deleted
  (2026-12-01).

**Open decisions**
2. ~~Where the CI test batch lives~~: a GitHub release asset (decided 2026-12-01).
