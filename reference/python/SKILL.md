---
name: milky-way-stack
description: Stack a batch of RAW Milky Way / nightscape frames (ARW, CR2/CR3, NEF, RAF, DNG, ...), or their per-frame TIFF/DNG exports from DxO PhotoLab or Lightroom, into one low-noise image with a star-aligned sky AND a separately aligned, crisp foreground/horizon, without tree or ridge ghosting. Handles a fixed tripod, star trackers or half-rate tracking (the ground moves between frames), headlamp-lit frames, planes and satellites. Use when the user wants to stack Milky Way frames, wants a sharper horizon than Starry Landscape Stacker or Sequator gives, or has a smeared or ghosted foreground in a stack.
---

# Milky Way stack (sky + ground)

`milky_way_stack.py` (next to this file) is a self-contained `uv` script (deps: rawpy, numpy,
opencv-python-headless, tifffile, scipy).

```
T=~/.claude/skills/milky-way-stack/milky_way_stack.py
$T BATCH_FOLDER [--source auto|raw|export] [--exports DIR] [-o OUT.tif] [--overwrite] [--parts]
   [--ref FILE] [--mask MASK] [--ground-tol 0.2] [--kappa 3] [--linear]
```

It reads every raw in the folder at the top level only, so frames in `flagged/` are left out.
Batches made by the `night-sky-batches` skill are the intended input. A run on 9 frames from a
33 MP camera takes about 2 minutes and needs around 15 GB of RAM.

## Raws or edited exports

Edits in sidecars (DxO `.dop`, Lightroom `.xmp`) are **not** applied: they only reference
proprietary processing (DeepPRIME, DxO lens modules) that only the editor can render. To stack
corrected frames, export them, and the stacker picks the exports up:

- **Where it looks**: the raws' folder, an `exports/` (also `export/`, `dxo/`) subfolder, and any
  `--exports DIR`.
- **What counts as an export**: a `.tif`, `.tiff` or `.dng` named `<raw stem>`, `<raw stem>_DxO` or
  `<raw stem>_DxO-N` (PhotoLab's naming); change this with `--export-suffix REGEX`. If a frame has
  several exports, the newest is used. Anything containing `mwstack`, and derived files such as
  `A7400513-mwstack_DxO.tif`, is ignored.
- **`--source auto` (default)**: uses the exports when every frame has one, otherwise the raws. If
  only some frames have exports, it stops with an error, because mixing rendered and raw frames
  mismatches tone and geometry. `--source export` stacks only the frames that have an export;
  `--source raw` ignores exports.
- **TIFFs** are linearised through their embedded ICC tone curve (sRGB, Display P3, Adobe RGB,
  ProPhoto and others; with no profile, sRGB is assumed; float TIFFs are treated as linear). The
  output is encoded with the same curve and carries the same ICC profile. 8-bit TIFFs work but
  lose precision.
- **DNG exports** (DxO "denoising and optical corrections only") are developed through LibRaw like
  raws. Verified 2026-11-28 on real PhotoLab 10.3 DNGs (batch03b): they load, the size is 7008×4672
  (PhotoLab crops the raw's 7028×4688), and registration and stacking work as with raws.
- The output is named `<first>-mwstack-export.tif` when it was made from exports. No existing file is
  ever overwritten unless you pass `--overwrite`.

What makes a good export for stacking:
- The same settings on every frame: DeepPRIME, lens corrections (vignetting, distortion, chromatic
  aberration) and white balance.
- **No style or preset tone curve** (for example "DxO Style – Natural"), no contrast, no Smart
  Lighting or ClearView, no local edits. These clip the faint sky and make the frames non-linear.
- 16-bit TIFF, or a DNG with optical corrections only. Do the creative edits on the stacked result.

Tested 2026-11-28: simulated 16-bit sRGB TIFF exports of the batch06a frames stacked to within
0.00003 (mean, 0–1 scale) of the raw-based stack. The ICC parsing was checked against the macOS
system profiles.

## What it does (and why it beats SLS on a tracked or moving foreground)

1. Develops every frame identically with LibRaw (camera WB, linear, no auto-brightening), turns
   it upright from its orientation tag (portrait frames; TIFF exports via the TIFF Orientation
   tag), and repairs hot pixels (pixels hot in every frame). Upright matters: the sky is
   found by connection to the top edge, and in a portrait frame stored sideways a bright lake
   reflection touching the side was taken for sky (batch14a, fixed 2026-11-30). Outputs are
   upright too, so don't rotate the layers in the editor. If you do, `composite_layers.py`
   detects the rotation and turns the mask to match.
2. **Sky mask** of the reference frame (the middle one, unless `--ref` is given). Bright
   regions connected to the top are sky. Branches and tree tops much darker than the
   *local* sky background are then carved out at full resolution, but only near the ground, so
   Milky Way dust lanes stay sky. Small, sky-bright gaps in the canopy near the open sky count
   as sky too. A lake below the ridge stays ground: it's large and far from the skyline. `--mask`
   overrides this (white = sky, aligned to the reference frame).
3. **Ground registration**: ECC on the horizon silhouettes, coarse to fine: affine at the coarse
   levels, homography only at the fine ones. The band is sized by the image's short side and is
   shallow on the ground side, because a lake's reflection of the sky stays still on a tracker
   and would pull the fit. Each frame is fitted from several starting guesses, including the
   tracker's steady drift extrapolated from the last step. Among fits that score about equally,
   the one closest to that drift wins, because a wrong fit can score nearly as well. Fixed
   2026-11-30 after batch14a (portrait, thin treeline over a lake) jumped by hundreds of pixels
   with ECC still above 0.93.
   This handles star trackers and half-rate tracking, where the foreground drifts every
   frame, and small bumps. On a still tripod it comes out as the identity.
4. **Sky registration**: about 2,500 stars per frame, matched by chaining neighbour frames and
   then fitted directly to the reference with a homography plus a cubic polynomial (lens
   distortion). Typical residual is about 0.3 px.
5. **Sky combine**: each frame contributes only where *that frame* saw sky, using its own mask
   moved with its ground and grown by `--edge` px. This removes the tree and ridge ghosts that SLS
   and Sequator leave above the horizon. Robust mean: samples more than `--kappa` robust sigmas
   from the per-pixel median in any channel are rejected (planes, satellites).
   Before this, each frame's smooth sky background is **matched to the per-pixel median of all
   frames** (`--level-scale`, 32 px; 0 = off). Twilight, airglow and light-pollution glow are fixed
   to the ground, not the stars, and they fade during a sequence. Without matching, the changing
   set of frames near the skyline shows up as contour bands that follow the ridge. On batch03b
   (twilight fading, a tracker moving the ground about 12 px per frame) the matching removed the
   bands, and fine sky detail changed by only about 5 % of its own variation.
   The target is a median, not the reference frame. An earlier version matched to the
   reference frame alone, and on batch05a a trail in that frame was spread into every frame as
   a broad, faint band that no rejection could remove. The difference field is also
   median-filtered, so thin lines can't enter it. The corrections are made to average zero across
   frames, so the stacked background stays the mean of the frames. Without this, the median of
   faint, skewed sky came out slightly low and cooled the colour, by about 4 % in blue on batch05a.
   **Trails** (satellites, planes, meteors) are removed by the rejection by default.
   `--keep-streaks` keeps them instead: the bright samples rejected in each frame are grouped,
   and only long, thin groups (at least `--streak-min-len` px, 150 by default, and at most about
   10 px wide) are lightened back into the sky, as recorded in that frame. The log lists the
   frames that contributed trails.
6. **Ground combine**: the ground-aligned frames are robustly averaged. Light only ever adds,
   so only frames whose ground is within `--ground-tol` (20 %) of the darkest are used (at
   least 3). The ground is measured *relative to that frame's sky*, so fading twilight (ground
   and sky dim together) does not count as light. This drops headlamp-lit foregrounds even when
   most frames are lit. The log prints the excess for each frame, and `*` marks the frames used.
7. **Soft matte and clean layers**: a luminance key on the ground stack, between the local sky
   level and the dark tree level, gives each pixel its sky fraction. It's used along the skyline
   and in canopy gaps, so needle edges and sky seen through the trees blend as they really are;
   elsewhere the binary mask decides. The scene is then split into a **sky layer**, holding
   stacked sky plus a smooth continuation of the sky behind the trees with no silhouettes in it,
   and a **ground layer**, holding the trees. In partly transparent pixels (needle edges, crown
   glow) the ground layer holds the tree's own brightness, solved from
   `pixel = matte × sky + (1 − matte) × tree`, with its hue taken from the nearby trees. A smooth
   fill there would show up as flat, pale globs once the ground is edited. In open sky the
   ground layer holds a smooth local tree colour. The result is `matte × sky + (1 − matte) ×
   ground`. Large bright areas well below the skyline (at least 20 px, so the thin strip of glow
   in the treetops doesn't count), such as a lake and its broken-up reflections, are kept as pure
   ground. Grouped together they are far bigger than any canopy gap, so they
   are never keyed as sky; if they were, the sky edit would blow them out.
   Guards added for batch03b (2026-11-30); each fixed a visible fault after editing:
   - **Faint key on crowns is ignored** (under about 0.06–0.12). A distant ridge in haze or
     twilight is a little brighter than the darkest trees. Keyed as a few % sky, its ground
     layer was flattened and sky-tinted, which looked like a ghosted second treeline with a
     red haze.
   - **Colour check**: a pixel counts as partly sky only if all channels move toward the sky
     colour together (median over channels). Lit green foliage doesn't, so it no longer glows
     through the tree after a sky edit.
   - **Gaps far from open sky** (a big tree filling one side of the frame) count when they lie
     above the typical skyline height, and the needles around any gap are keyed too (tracker
     smear). Left as ground, a shadow lift made them shine.
   - **Continuous matting solve**: the sky is subtracted for every partly-sky pixel, and the
     tree-colour step fades in over matte 0–0.05. Both a hard switch (contour lines) and
     leaving faint edges raw (bright rims around gaps) showed after a ground lift.
   - Sky seen through gaps the sky stack doesn't cover comes from the ground stack itself,
     and the smooth fills blend between scales without steps.
   - Strip above the skyline (2026-12-01): with a tracker, only some frames see the sky just
     above the ridge, and the glow there sits at a different height for them. The strip came
     out up to 7% brighter, in steps that copy the ridge: a pale halo and ghost ridges after
     editing. Where the count drops, and in the crown edge up to 40 px from open sky, the sky
     layer's smooth (sky − ground) offset is set to the one carried from fully covered sky. The
     ground stack sees that sky with every frame. Stars stay from the sky stack.
   Red near the horizon is real twilight colour, not a stacking artefact. In batch03b the sky
   turns from R/G 0.87 at 600 px above the ridge to 1.10 just above it, and the ground-aligned
   stack (glow in the right place) has the same colours. Taking the horizon's smooth background
   from that stack was tried (2026-12-01) and changed nothing, so it was dropped. Saturation,
   vibrance and warmth edits on the sky layer turn the gradient into a red band. Tame it in the
   editor with a local adjustment on the sky layer's lowest part (graduated filter or control
   line: lower saturation, cooler white balance), or lower red/orange saturation in HSL.
   `--hard-mask` goes back to a binary mask with a `--feather` px edge.

Output: `<first>-mwstack.tif` (16-bit, sRGB-encoded; `--linear` writes a linear file) and
`-preview.jpg` (an asinh stretch, for checking only). `--parts` also writes `-sky.tif`,
`-ground.tif`, `-mask.png` and `-skycount.png` (frames per sky pixel; darker near the horizon is
expected).

## Editing sky and ground separately (masks for DxO PhotoLab)

As far as its documentation shows, PhotoLab can't import a mask image: its masks are Control
Points and Lines, brushes, and AI and depth masks. A global edit that suits the sky (contrast,
ClearView, dehaze, noise reduction) leaves halos and smeared edges on a tree skyline. So keep
masking out of the editor:

1. Stack with `--parts`. It writes `<name>-sky.tif`, `<name>-ground.tif` and `<name>-mask.png`
   (a 16-bit soft matte, white = sky). Each layer holds only its own subject: the sky layer
   has no trees in it, and the ground layer has no bright sky behind the treeline. So contrast,
   dehaze or sharpening on one layer has no edge to put a halo on.
2. Edit each layer in PhotoLab as a whole image: the sky for gradient, colour, contrast and noise;
   the ground for shadows and sharpening. Export each as a 16-bit TIFF. Don't crop, rotate,
   straighten or apply distortion correction to them, because the layers must stay
   pixel-aligned with the matte. Crop the final result instead.
   To regenerate layers that already have edits, write them to a new folder, then copy the old
   `<name>-sky.tif.dop` and `<name>-ground.tif.dop` beside them so PhotoLab reapplies the settings.
3. Recombine:
   ```
   ~/.claude/skills/milky-way-stack/composite_layers.py SKY_EDITED.tif GROUND_EDITED.tif <name>-mask.png -o RESULT.tif
   ```
   If the layers were rotated in the editor, the mask is rotated to match. The direction is
   found by matching the mask against the sky layer's stars; `--mask-rotate 90|180|270` (counter-
   clockwise) forces it. A soft matte is used as-is (no feather). An old black/white mask gets a 1.5 px edge
   (`--feather`). `--grow N` pushes the ground layer N px further into the sky, or pulls it back
   with a negative N. The blend is done in linear light, the output carries the sky layer's
   colour profile, and sizes are checked, so a cropped layer is refused.

Unedited, the layers recombine to the stack exactly. Tested on batch06a with a strong simulated
edit (sky local contrast, ground shadow lift): the old binary-mask layers produced bright halos
around every tree, while the clean layers produced none. The tree edges came out darker and
crisper, and the canopy gaps read as sky. The matte PNG also works as a layer mask in Affinity
Photo or Photoshop.

## Workflow

1. Run it into the scratchpad first, with `--parts`.
2. Check the log:
   - Ground shifts that grow steadily mean a tracker. Shifts near 0 mean a fixed tripod.
     An ECC score below about 0.9 means the ground alignment is doubtful.
   - Sky residuals should be under 0.5 px.
   - Ground light excess shows which frames were lit.
3. Look at horizon crops at 100 % (stretch them; the TIFF looks dark). Check for:
   - ghost branches above trees (raise `--edge`, or pass a hand-made `--mask`);
   - contour bands following the skyline (lower `--level-scale`, e.g. 16; check that it isn't 0);
   - a trail left in the result: fewer than 3 frames cover that spot, which happens near the
     horizon or with very short batches, so nothing can be rejected there;
   - a smeared ground (the ECC alignment failed; try `--ref` with an unlit frame);
   - leftover light tint (lower `--ground-tol`).
4. Copy the result into the batch folder and tell the user where it is. Never overwrite their
   existing files.

## Ground from a single sharp frame (`--ground-frame`)

A complete worked example (DxO export, stacking, layer edits, recombining) is in
`examples/tracked-sky-untracked-ground.md`.

With a tracker, the stacked ground is motion-blurred. If one frame was shot untracked, or is
otherwise sharp on the foreground, `--ground-frame FILE` takes the ground from that frame instead:
```
$T export --parts --ground-frame export-ground/A7400613_corrected.dng -o export/NAME-gf-mwstack.tif
```
- **Process it like the stacked frames:** same DxO export settings and type, so the same lens
  corrections and the same size. Export it to a separate folder so it isn't stacked too.
- **Alignment:** it is aligned on the horizon (ECC homography) to the reference frame, starting
  from no shift and from the nearest end frame of the batch (trackers drift steadily). The log
  prints the shift and the ECC score; below about 0.9 is doubtful. The stack fills only the thin
  border the frame doesn't cover after alignment.
- **Soft matte and layers** are built from that frame, so its own treeline sets the mask.
- **Not brightness-matched:** the log prints its brightness relative to the stacked ground; adjust
  it on the ground layer. Its noise is a single frame's (DeepPRIME helps), and it gets hot-pixel
  repair together with the stack.

## Things to know

- Trees moving in the wind can't be aligned. Their ground comes from a few frames, and the
  sky between their branches comes from the frames where it was clear.
- With a tracker, each frame's ground is motion-blurred *within* the exposure (ground shift per
  interval × exposure/interval). Stacking can't remove that. For a pin-sharp foreground, shoot
  separate untracked foreground frames and stack them as their own batch.
- A Starry Landscape Stacker `-mask.tif` (sky mask in its alpha channel) works with `--mask` if
  `--ref` names the same reference frame that SLS used.
- Processing afterwards: gradient removal (GraXpert, Siril) on the sky, then a normal edit.
  A stack made from raws is noise-reduced only by the stacking and has no lens corrections
  applied. Stack from exports to get DeepPRIME and lens corrections.
