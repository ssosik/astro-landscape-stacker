# astro-landscape-stacker guide

astro-landscape-stacker turns a batch of night-sky frames into one low-noise image. It aligns the sky on
the stars and the ground on the horizon separately, joins them with a soft matte, and gives you
region-based adjustments for finishing. This guide walks through one batch from upload to
export, then suggests edits to start from.

## Contents

1. [Before you shoot](#before-you-shoot)
2. [Preparing frames in DxO PhotoLab](#preparing-frames-in-dxo-photolab)
3. [Create a project and add frames](#create-a-project-and-add-frames)
4. [Stack](#stack)
5. [Look at the result](#look-at-the-result)
6. [Regions](#regions)
7. [Adjustment layers](#adjustment-layers)
8. [The stretch and sky colour](#the-stretch-and-sky-colour)
9. [Stars](#stars)
10. [RC Astro tools](#rc-astro-tools)
11. [Straighten and crop](#straighten-and-crop)
12. [Export](#export)
13. [Cheatsheet: recipes by goal](#cheatsheet-recipes-by-goal)
14. [Suggested edits: a worked example](#suggested-edits-a-worked-example)
15. [Example: matching a DxO PhotoLab edit](#example-matching-a-dxo-photolab-edit)
16. [Troubleshooting](#troubleshooting)

## Before you shoot

- **Frames:** 6–20 exposures of the same composition, on a tripod or a tracker. Raws (ARW, CR2,
  CR3, NEF, RAF, ORF, RW2, PEF, SRW), DNGs, or 16-bit TIFFs exported from a raw developer.
  DxO PhotoLab's DNGs with "denoising and optical corrections only" work best today; raws that
  need demosaicing (an ARW straight from the camera) are not supported yet.
- **Keep the settings the same** across the batch (shutter, ISO, aperture, focal length).
- **Wind:** branches that move during an exposure are soft in every frame, so stacking can't
  sharpen them. For crisp trees, also shoot one short exposure of the foreground (2–5 s at high
  ISO, on a calm moment) and use it as the **Ground frame** (see [Stack](#stack)).
- **Lights:** frames with a headlamp or a car on the foreground are fine; the stacker leaves
  them out of the ground (they still count for the sky).
- File names may use letters, digits, `.`, `_` and `-` only.

## Preparing frames in DxO PhotoLab

The app can't develop camera raws yet, so each frame goes through a raw developer first. DxO
PhotoLab's DNG export is the best route today: its DeepPRIME denoise on every frame, before
stacking, adds to what stacking does (8 frames alone cut noise by about 2.8×), and its lens
corrections keep the frames aligning well. What matters is to correct the frames, not to
**edit** them: the look comes later, in this app, on the stack.

**Turn on** (every frame of the batch, the same settings):

- **Denoising: DeepPRIME** (DeepPRIME 3 is a good default; XD3 keeps a little more fine
  detail and takes longer). The default Luminance strength is fine.
- **Optical corrections: Distortion** (keeps stars and ground aligning across the frame),
  **Vignetting** and **Chromatic aberration** with **Lateral chromatic aberration** (the
  coloured fringes on bright stars). **Crop** on **Auto** is fine: it only trims the edges
  that distortion correction leaves, the same on every frame. **Purple fringing** is
  optional: it can tame purple glows around bright stars, but it can also desaturate magenta
  parts of the Milky Way; compare on one frame first.

**Turn off:**

- **Lens Sharpness Optimization** (Optical corrections) and any **Unsharp mask**. This one
  matters most: it is an optical correction, so the DNG export below bakes it in. Sharpening
  each frame
  leaves a dark ring around every bright star (the sharpening's undershoot). It is hidden
  under the star at first, then shows as a dark, often greenish ring once **Reduce** shrinks
  the star, and nothing later removes it. Sharpen the stack instead (BlurXTerminator, or
  **Sharpen** in a layer).
- **Everything in the Light and Colour tabs:** Exposure, Smart Lighting, Selective Tone,
  ClearView Plus, Contrast and Microcontrast, Tone Curve, Color Grading and styles, plus
  local adjustments, a manual crop, Horizon, Perspective and watermarks. The DNG export below leaves the Light and Colour settings out
  anyway (they only affect DxO's own preview and its JPEG/TIFF exports), but untick them so
  DxO's preview shows what the stacker gets, and so a TIFF export wouldn't carry them.
  Keeping the camera's white balance is fine; set the colour in this app.

**Export:**

1. Select all the frames of the batch, apply the settings above to all of them (copy and
   paste the corrections from the first).
2. **Export to disk** as **DNG — Denoising and optical corrections only** (the "linear DNG"
   option), to one folder per batch.
3. In this app, add that folder (**Use a folder in place…** in the Mac app, or upload the
   files), then **Stack**.

**Exporting again** (to change a setting, e.g. sharpening left on by mistake):

1. Export the frames again from DxO **to the same folder with the same names** (replace the
   old files).
2. Under **Frames**, click **Refresh**: it lists them as "changed since the last stack"
   (for an upload project, add the new files instead).
3. **Restack** (in the bar at the top). Your regions (with your hand edits replayed),
   adjustments and star settings stay.
4. If you used RC Astro's tools, run them again: a new stack starts them over.

## Create a project and add frames

1. On **Projects**, type a name (one project per batch, e.g. "Lake, 11 Sep, batch 3") and
   click **New project**.
2. Open **Frames** (in the bar at the top, next to the project's name), click **Add files…**
   or **Add a folder…**, or drop files on it.
   Uploads go in 16 MB pieces; if one is interrupted, add the same files again and it resumes.
3. The table lists each frame's time, exposure, ISO, aperture and focal length. Untick
   **Stack this frame** to leave a frame out (a test shot, a bumped frame).
4. **Check** compares each frame with the rest of the batch as soon as the frames are in
   (about 10 seconds for 30 frames; again after **Refresh** or new uploads). ✓ means nothing
   stands out; ⚠ says what does, with the numbers in its tooltip:
   - **light**: a headlamp, car or flashlight lit part of the frame. **light?** is fainter
     spill, only a note: look at the frame before leaving it out.
   - **twilight**: the sky is over 3× as bright as the night's darkest frames (dusk, dawn or
     moonrise).
   - **dark**: nearly black (lens cap, or the lens covered).
   - **moved**: the framing shifted against the frames either side (the tripod was bumped).
   - **few stars**: under 80 % of the batch's stars (clouds, dew, haze, or focus).

   **Leave them out** unticks every frame with a ⚠ (not **light?**); tick any back to keep
   it. Nothing is left out unless you choose to. Frames are only judged against each other,
   so a batch that is all twilight shows no twilight flags.

The raw files are kept for 2 hours after a stack, then deleted to save space; the results stay.
Upload them again to restack.

**In the Mac app**, a project can instead read its frames from a folder on your Mac, where
they are: **Open a folder…** on the projects page (a project named after the folder), or
**Use a folder in place…** under **Frames**. Nothing is copied, nothing in the folder is
changed or deleted, and you can restack any time; **Use uploads instead** switches back.
After editing the frames elsewhere (exported again from DxO, some added or deleted), **Refresh**
under **Frames** looks at the folder again and says what changed: frames added, removed, and
changed since the last stack. Then **Restack**.

## Stack

**Stack** is inside **Frames** (in the bar at the top). Click **Stack**. The log shows each
stage; a batch of 8 full-size frames takes about a minute.

**Restack** (in the bar at the top, after the first stack) stacks again with the same settings,
after asking: the detected regions are found again on the new stack (your edits on them
replayed; duplicated and custom regions stay as they are), the adjustments are kept, and RC
Astro's tools, if used, need running again.

While a new stack runs, the last one stays on screen: you can keep adjusting it and exporting
(drawing on regions waits until the stack finishes). It is replaced only when the new stack
succeeds. **Cancel stack** (in the bar at the top, in place of Restack) or **Cancel** (beside
**Stack**) stops a queued or running stack within a few seconds, and the last stack and its
RC Astro results stay as they were. The same happens if a stack fails or the app quits
mid-stack.

The defaults under **Settings** suit most batches:

| Setting | Default | What it does |
|---|---|---|
| Reference | the middle frame | Everything is aligned to this frame. |
| Rejection (σ) | 3 | Samples further than this from the median are dropped: planes, satellites, noise spikes. Lower removes more, but also real detail. |
| Ground light tolerance (%) | 20 | Frames whose ground is more than this much brighter than the darkest frame's are left out of the ground. |
| Skyline margin (px) | 6 | How far a frame's ground is grown before its sky is used, so no ground leaks into the sky. |
| Background matching scale (px) | 32 | Evens out each frame's sky background before combining; 0 turns it off. |
| Keep trails | off | Puts satellite, plane and meteor trails back in instead of removing them. |
| Hard mask | off | Joins sky and ground with a sharp mask instead of the soft matte. Use it only if the soft matte fails. |
| Ground frame | none | Takes the whole ground from one frame, aligned on the horizon: a short exposure with sharp trees. |

The log line **Ground light excess** lists each frame's ground brightness; frames marked `*`
were used for the ground.

## Look at the result

The project opens on the stacked image, which fills the window: the image on the left (it
stays put), the region tools over its top edge, the zoom over its top right, and on the right
the panels **Stacked Frames**, **Regions**, **RC Astro** (when installed), **Straighten &
crop**, **Adjustments** and, at the bottom, **Export**; each folds away. Scroll over the image
to zoom, drag to pan; **Fit** shows the whole image and **1:1** one image pixel per screen
pixel; **⛶** shows the image alone, filling the window (or the screen; **Esc** leaves).

**Guide** (in the bar at the top) opens this guide in a drawer over the left of the window: the
right panel stays in reach, so you can follow along in the adjustments while reading; the
project stays as it is, and the guide reopens where you left it.

**Stacked Frames** switches the image between the stack and its parts:

- **Result**: the joined stack, with your edits (the one you work on).
- **Sky layer** and **Ground layer**: the two stacks before they are joined.
- **Matte**: how much of each pixel is sky (white) or ground (black). Grey is partly both:
  edges, gaps in the canopy, blurred branches.
- **Sky frames**: how many frames saw sky at each pixel (fewer near the horizon).

Its **View only** sliders, **Exposure** and **Contrast**, only brighten what you see, to paint
in dark areas; they don't change the image.


## Regions

Regions are masks that adjustment layers apply through. The **Detect** row under the regions
table adds an automatic one in one click: **Sky**, **Ground**, **Water**, **Horizon band** or
**Trees** (a button greys out once its kind is there); **Add all** adds every one not yet
there, in that order. For anything else, choose a kind and what it starts from (detection,
empty or the whole image), then **Add region**.

| Kind | Detected as |
|---|---|
| Sky | the stack's matte |
| Ground | everything that isn't sky |
| Water | the reflection of the sky in a lake (light below the horizon that mirrors it) |
| Horizon | a band of sky just above the skyline (twilight glow, light pollution) |
| Trees | ground that stands against the sky, above the far skyline (with its soft, wind-blurred edges) |
| Custom | nothing: start **empty** or **full** and paint it |

**Adding Trees** also takes the trees out of a detected Ground region, and when there is a Sky
layer it gives Trees a layer with the Sky layer's settings (see the
[worked example](#suggested-edits-a-worked-example)). Undo on Ground puts the trees back.

Detected regions are detected again after every new stack. Each region's row has **Show**,
its colour, its mask as a PNG, **Duplicate** and **Remove**; "✎ N edits" marks hand edits.
**Duplicate** makes "⟨name⟩ copy": the same mask and edits, with a copy of its adjustment layer,
as a region of its own (a new stack doesn't detect it again), to edit a variant without losing
the original, or to split a region (duplicate, then subtract). **Show all**
toggles every region; **Download all masks** gets a ZIP. How regions are drawn over the image
is chosen at the top of the Regions section: **Show: Tint**, **Outline**, **Solo** (only the
selected region, the rest darkened) or **Hidden**. The selected region is drawn strongest, the
others faintly. Opening a region's layer under **Adjustments** selects that region, so the
tools then edit it.

A new region gets an adjustment layer (its own tab) at once, and removing a region removes its
layers.

### Editing a region

Select a region, then a tool:

- **Paint + / Paint −:** a brush; `[` and `]` change its size. With **Snap to edges**, it only
  takes pixels like the ones the region already holds nearby (Paint +) or already leaves out
  (Paint −), so you can paint right along an edge: painting the sky down to a treeline takes
  the sky and stops at the trees, with the soft band of blurred branches taken partly. Where
  the region holds nothing nearby, it compares with the colour under the brush's centre.
  **Tolerance** sets how alike (**Reset** goes back to 0.10). **Sample at start** compares with the colour where the
  stroke starts: start on a sky gap and paint over the canopy to add only the gaps.
- **Fill + / Fill −:** click to add or remove the connected area of similar colour.
- **Grow + / Grow −:** click to grow outward through the connected pixels like the clicked
  spot, with a soft edge. Its sliders set what "like" means: **Brightness**, **Colour**
  (whatever its brightness), **Hue** and **Texture** (smooth water vs leaves) are weights from
  0 to 1, **Sensitivity** sets how far it reaches, **Feather** the edge's softness in pixels.
  Clicking the bright part of a lake adds the bright water and stops at the dark reflection;
  with Brightness at 0, colour alone takes the dark water too. Each click is one edit (undo
  takes it back).
- **Push edge:** moves the selected region's edge out by a **Distance** (negative moves it
  in), following its outline, the new edge fading over **Feather** pixels. **Into** names a
  region that gives up what this one gains (it gets a live Subtract of this region). **Where:**
  **Box** (drag a box on the image) or **Freehand** (draw around the part to change) limits
  the push to that area; **Everywhere** pushes the whole outline (press **Push**). Use it to
  hand the soft, partly-sky band around trees to the sky: select Sky, push 4–8 px into Trees,
  and the trees can then be lightened without a pale rim. Where the sky shows through a
  canopy in many small gaps, push with a box or freehand area that leaves the canopy out (or a
  smaller distance there): every gap grows by the distance.
- **Gradient:** drag from full strength to none, **Linear** or **Radial**, to add, subtract or
  intersect (e.g. keep only the lower part of the sky).
- **Line:** click points along the horizon, double-click or Enter to finish; the band fades out
  over **Above** and **Below** pixels.
- **Combine with** another region: **Subtract** (Ground minus
  Water), **Add** or **Intersect**.
  The combination stays up to date when the other region changes.

**Undo** (Cmd/Ctrl+Z) and **Redo** (Cmd/Ctrl+Shift+Z) work per region; a new edit ends the
redo. Shift+drag pans while painting.

Masks are refined at the image's edges before adjustments use them, so a rough mask still
gives a clean treeline.

## Adjustment layers

Each region gets a layer when it is added; for another (or one on the **Whole image**), pick
it under **Adjustments** and click **+ Layer**. Each layer has its own tab; layers apply in order, first tab first (**Move up / Move down**).
**Solo** shows only that layer's effect, **On / off** disables it, and **Show edits** compares
before and after. **Adjustments** folds away like the other sections.

Every slider:

- resets on double-click;
- moves one step at a time with **Option + scroll** over it (or anywhere on its row), ten with
  **Option + Shift + scroll** (plain scrolling still scrolls the panel);
- moves one step with its **▲ ▼** buttons, repeating while held (as fast as the preview
  redraws; a setting that changes the whole image takes a moment per step).

| Setting | What it does |
|---|---|
| Exposure | Brightness in stops. |
| Black point | Sets the faintest part to black; lifts haze. Below 0 it lifts the shadows instead: ground darker than the sky's background keeps its detail and can be brought up. |
| Temperature, Tint | White balance: blue to amber, green to magenta. |
| Contrast, Pivot | Contrast around a brightness (0.18 by default), colours kept. |
| Saturation, Vibrance | Colour; vibrance favours dull colours. |
| Curve | A tone curve on the brightness: drag points, click to add, double-click to remove. |
| Colour by hue | Hue, saturation and luminance for eight colour bands. |
| Remove green | Caps green at the mean of red and blue (SCNR): green casts from airglow or light pollution. |
| Sky background | **Fit** a smooth surface to the region (stars and the Milky Way core ignored) and take it out: light-pollution gradients and twilight glow. **Smoothness** 1 is a tilt, 2 a bowl; **Strength** below 1 keeps some glow; **Neutral** also greys the background. Best on a Sky layer. |
| Detail | **Noise** and **Colour noise** reduction, **Sharpen** (see it at 1:1; below 0 it softens the fine detail instead, down to −1), **Soften** (blurs the region by about 4 px, brightness and colour, to fuzz it: rippled water, a dreamy foreground; separated stars stay sharp, and its edges are blurred too), **Local contrast** (structure in the Milky Way, up to 3). |

## The stretch and sky colour

The **Stretch** tab turns the stack's linear light into display brightness, after the layers.
A layer can have its **Own stretch**, which replaces the global one inside its region.

- **Black point / White point:** where black and white fall.
- **Asinh** (default, **Strength** 8) lifts faint light and compresses bright; **GHS** puts the
  contrast where you choose (**SP**, at the sky background), with shadow (**LP**) and highlight
  (**HP**) protection.
- **Keep colour** (0–1): at 0 each channel is stretched on its own, so colours wash out as
  they brighten; at 1 the brightness is stretched and each pixel's colour kept.
- **Colour boost** (−1 to 2): more colour in the mid-tones (the Milky Way, airglow), keeping
  the brightness. The dark background, the highlights and separated stars are spared, so the
  noise and the stars don't turn colourful.
- **Boost about: Grey | Sky:** what the boost pushes colours away from. With **Grey**, a blue
  twilight sky gets bluer along with everything else. **Sky** measures the sky background's
  colour (the swatch); then the background keeps its colour and only what differs from it
  gains colour: the Milky Way's dust turns warm, airglow and the horizon glow come out. Click
  **Sky** again to measure again after changing other settings.

## Stars

In the **Stars** tab, **Separate stars** takes the stars out before the layers and adds them back
after, so sky edits (background removal, colour, stretch) leave them alone. Then:

- **Reduce** shrinks the stars: each star gets narrower (its peak kept, so bright and faint stars
  shrink alike) and its halo fades; 1 is about half the width. Faint stars stay as pinpoints.
  What you see on screen is what the export gets.
- **Brightness** in stops, **Colour** for their saturation.
- **Show:** **Both**, **Starless** or **Stars only**, to check the split.

## RC Astro tools

If you own RC Astro's **BlurXTerminator**, **NoiseXTerminator** or **StarXTerminator** and have
its command-line tool installed (RC Astro's installer puts it in `/Applications/RC-Astro/CLI`),
the Mac app offers them in the **RC Astro** section of the right panel. The app only calls your
own installed, licensed copy; it doesn't include them, and a tool that isn't licensed on this
computer is shown greyed out.

Tick the tools to use and click **Run** (about a minute for a 30-megapixel stack); **Cancel**
beside the progress bar stops it and leaves the image as it was. They run on the stack's linear
data, always in RC Astro's order:

- **BlurXTerminator** sharpens: smaller, rounder stars (**Sharpen Stars**, **Adjust Star Halos**)
  and finer detail in the Milky Way (**Sharpen Nonstellar**).
- **NoiseXTerminator** reduces noise (**Denoise**; or, with **Intensity/Color Separation**,
  separate intensity and colour strengths).
- **StarXTerminator** separates the stars: its star layer replaces the app's own under
  **Stars**, so **Separate stars**, **Reduce** and the rest work on its cleaner split. Once it
  has run, **Reduce** and **Brightness** for its stars show in the RC Astro section too (the
  same settings as under Stars; moving them separates the stars).

The result replaces the image every edit works from: the viewer, the adjustments, the regions'
edges and the export. Your regions and adjustments stay as they are. The stack itself is kept:
**Use the stack as made** goes back to it, and **Run again** runs with new settings (always from
the original stack, never on top of the last run). A new stack starts without them. The
settings are the tools' own; double-click a slider to reset it to the tool's default.

Each run is written to the stack's **Log** (Frames → Stack → Log): the tools and their
settings, GPU or CPU, progress, warnings and how long each took.

A server (the Docker image) doesn't offer them: RC Astro's licence is for your own use, not for
processing images for others. On a computer you alone use, a server started with
`ASTRO_RC_ASTRO=/Applications/RC-Astro/CLI/rc-astro` offers them too.

## Straighten and crop

Open **Straighten & crop**:

- **Straighten:** drag along the horizon in the image (or along something plumb); the angle is
  set so it's level. Or use the **Angle** slider and field (positive turns clockwise).
- **Draw crop:** drag a rectangle; choose an aspect (**Free**, **Original**, 3:2, 16:9, 4:5,
  1:1, …). A crop is kept inside the turned picture, so there are no empty corners.
- **Full crop** is the largest crop of the image's shape; **Reset** undoes both.

The viewer shows the crop as a frame with thirds lines; the export applies it.

## Export

Open **Export** at the bottom of the right panel, choose the colour space, then **JPEG** or
**16-bit TIFF**. Both are full resolution with every
saved adjustment, straightened and cropped.

- **sRGB** (default): for the web and sharing.
- **Display P3:** for wide-gamut screens (recent Macs and phones).
- **Source:** the source TIFFs' own profile (shown only when the frames were TIFFs with one).

The profile is embedded, so editors and browsers read the colours correctly. Use the TIFF for
further editing elsewhere.

## Cheatsheet: recipes by goal

Where to go for a given look. Values are starting points; judge by eye, and use **Show
edits** to compare before and after.

**Getting started (every image)**
1. **Detect → Add all** (Regions): Sky, Ground, Water, Horizon band, Trees, each with its
   own layer tab.
2. **Stars → Separate stars** on: sky edits then leave the stars alone.
3. **Straighten & crop → Straighten**: drag along the horizon.

**Make the Milky Way's colours pop**
1. Clean background first (Sky layer,): **Sky background → Fit** (degree 2),
   **Neutral** on; **Black point** 0.01–0.03. A colour cast drowns the Milky Way's colour.
2. **Stretch → Keep colour** 0.5–0.8: the stretch keeps each pixel's colour instead of
   washing it towards white.
3. **Stretch → Colour boost** 0.3–0.6, **Boost about: Sky**: colour in the mid-tones (the
   Milky Way), the background, highlights and stars spared; about Sky, so a blue sky doesn't
   just get bluer.
4. Sky layer **Local contrast** 1–2.5: dark dust lanes, a brighter core.
5. Sky layer **Colour by hue**: Saturation +0.3 to +0.6 on Red, Orange, Magenta
   (dust, hydrogen glow); Luminance a little up on Orange; Blue left alone or a little down.
6. Only the Milky Way: a Custom region (add it empty,), **Grow +** on the core, its
   own layer with the colour and contrast; the Sky layer stays gentle.

**Darker, deeper sky**
Sky layer **Exposure** −1 to −2; **Black point** 0.01–0.03; **Contrast** a little up. Keep
**Stars → Brightness** at about −0.5 so the stars don't stand out too much from the darkened
sky.

**Remove light pollution or a twilight gradient**
Sky layer **Sky background → Fit**: degree 2 (a bowl) or 1 (a tilt); **Strength**
below 1 keeps some twilight glow; **Neutral** greys the background.

**Green or magenta cast**
**Tint** on the layer (green −, magenta +); **Remove green** for airglow green.

**Brighter foreground, with detail in the shadows**
Ground (and Trees) layer **Exposure** up; **Black point** below 0 lifts
detail darker than the sky's background; **Contrast** −0.3 to −0.5 opens the shadows;
**Noise** 0.5 (the ground is darker, so noisier).

**No pale halo around trees**
After lightening the trees: Sky selected, **Push edge** 4–8 px **Into** Trees (a **Box** or
**Freehand** area around the main skyline; a smaller distance in a canopy with sky gaps).
Or start the Trees layer from the Sky settings (automatic when Trees is added).

**Smaller, quieter stars**
**Stars → Reduce** 0.2–0.5; **Brightness** −0.5 to −1.5.

**Smooth noisy sky or water**
**Noise** 0.5, **Colour noise** 0.5; for a fuzzier look, **Soften** (about
4 px; stars stay sharp when separated).

**Water: brighter or darker reflection**
Water layer **Exposure** and **Contrast**; missed water: **Grow +** on it; bushes taken in:
**Grow −** or **Paint −** with **Snap to edges**.

**Warmer twilight on the horizon**
Horizon band layer: **Temperature** +0.2 to +0.5, **Saturation** up, **Exposure** a little
down to keep it from washing out.

**Export for the web or wide-gamut screens**
**Export → sRGB** (web, sharing) or **Display P3** (recent Macs, phones), **JPEG** or
**16-bit TIFF** (further editing).

## Suggested edits: a worked example

A lake at dusk: Milky Way above a treeline, twilight on the horizon, a big tree on the left,
the sky reflected in the water. These are the settings that matched a careful DxO PhotoLab edit
of the same stack; use them as a starting point and adjust by eye.

1. **Regions:** **Detect → Add all** (Sky, Ground, Water, Horizon band, Trees). Subtract
   Water from Ground (Ground → Combine with Water → Subtract). Trees is taken out of Ground for
   you.
2. **Stars:** **Separate stars** on, **Brightness** −1.5 (the stars stay pinpoints while the sky is
   brightened), **Reduce** 0–0.3 to taste.
3. **Sky layer:**
   - **Sky background → Fit** (smoothness 2), strength 1: takes out the light-pollution
     gradient.
   - Exposure −1.5: a dark sky, so the Milky Way stands out.
   - Black point 0.03: removes the haze floor.
   - Contrast −0.1: keeps the twilight from clipping.
   - Saturation −0.14 and Vibrance +0.4: tames the strong blue, lifts the dull colours.
   - Detail: Noise 0.5, Colour noise 0.5, Local contrast 0.75 (Milky Way structure).
   - Own stretch: **Keep colour** 0.6, **Colour boost** 0.3–0.5 **about Sky**: a warm Milky
     Way core without turning the sky bluer.
4. **Ground layer:** Exposure +0.6 (shows the forest), Tint −0.3 (removes a magenta cast),
   Contrast −0.17, Saturation +0.4, Vibrance +0.2, Noise 0.5, Colour noise 0.5. The ground is
   much darker than the sky, so it needs more noise reduction for the same look.
5. **Water layer:** Exposure +0.4, Contrast −0.12, Saturation +0.3: a reflection a little
   brighter than the treeline above it.
6. **Horizon layer:** Exposure −0.1, Saturation +0.3: brings out the twilight band.
7. **Trees layer:** starts with the Sky settings, so the soft edges of wind-blurred branches
   darken with the sky instead of showing a pale halo. The tree then looks nearly black; raise
   its **Exposure** until it reads as a tree again.
8. **Straighten:** drag along the lake's far shore (3.2° here), keep the full crop.
9. **Export** a 16-bit TIFF in sRGB.

Why this order: regions first (layers need them), stars before the sky layer (so sky edits see
the starless sky), the background fit before exposure and colour (it changes what they act
on), the stretch and colour last.

## Example: matching a DxO PhotoLab edit

The same lake stack (batch03b, 8 × 25 s), edited to look like a finished DxO PhotoLab version
of it: a deep blue sky, a strongly structured Milky Way with warm dust and dark lanes, many
crisp stars, a dim lake and dark forest, clean tree edges. These values were fitted region by
region to the DxO image, then checked by exporting from the app: sky, lake and forest come
within a few percent of DxO's brightness, and the Milky Way's structure and the stars match.
On another batch, use them as a starting point and adjust by eye.

1. **Stack** with the default settings.
2. **Regions:** **Detect → Add all** (Sky, Ground, Water, Horizon band, Trees; adding Trees
   takes it out of Ground for you). Then take the water
   out of the ground: select Ground → **Combine with** Water →
   **Subtract**. Optionally
   **Grow +** on Water to add open water that detection missed (the patch between the near
   bushes).
3. **Stars:** **Separate stars** on, **Brightness** −0.6; Reduce and Colour at 0. Processing
   the sky without its stars and adding them back is what gives the many crisp stars.
4. **Stretch:** the default (Asinh, Strength 8, Keep colour 0, Colour boost 0).
5. **Layers**, in this order (all other sliders at 0):

   | Layer | Exposure | Temperature | Tint | Contrast | Saturation | Also |
   |---|---|---|---|---|---|---|
   | Sky | −2.10 | +0.04 | −0.07 | +0.24 | +1.00 | Curve (below); Detail: Noise 0.5, Colour noise 0.5, **Local contrast 2.7** |
   | Ground | −1.42 | −0.04 | −0.22 | −0.39 | +0.12 | |
   | Water | −2.05 | −0.04 | −0.05 | −0.47 | −0.16 | |
   | Horizon band | +0.57 | +0.18 | +0.14 | +1.02 | −0.48 | Black point 0.06; curve (below) |
   | Trees | −1.31 | −0.25 | −0.58 | −0.31 | +0.47 | |

   - **Sky curve:** lift the black end, otherwise nearly straight: (0, 0.26), (0.32, 0.35),
     (0.38, 0.41), (0.46, 0.48), (1, 1). The darkest sky stays off black while the Milky Way's
     dust lanes keep their contrast.
   - **Horizon band curve:** (0, 0.48), (0.46, 0.48), (0.55, 0.51), (0.6, 0.54), (1, 0.60).
     This is the least certain part of the fit and it caps the band's brightest tones; try the
     layer without it first and judge the twilight glow by eye.
   - The order matters for the Horizon band: its values assume the Sky layer has already
     applied (the band lies inside the sky).
6. **Straighten & crop:** angle 3.2° (or **Straighten** along the far shore), **Full crop**.
7. **Export:** sRGB, 16-bit TIFF.

What makes the look: separated stars at −0.6 EV; the sky darkened by two stops with full
saturation; strong local contrast (2.7) for the Milky Way's structure; and the ground, water
and trees each darkened by 1.3–2.1 stops with less contrast, which keeps the lake dim and the
forest dark green (not black, its shadow detail kept) without a pale band at the tree edges.
Still a little different from DxO's: the twilight band (about 12% brighter here) and the very
darkest corner under the big tree (up to ~20% darker here).

## Troubleshooting

- **A pale band around trees after editing:** sky and ground layers that are far apart in
  brightness show the soft matte edge. **Push edge** the Sky a few pixels into Trees (or
  Ground), add the Trees region (above), or make the two layers' exposures closer.
- **Ghosted or doubled trees:** check the **Ground light excess** line and the
  **Matte** view; a bumped frame can be left out under **Frames**.
- **Water region takes in dark bushes, or misses some water:** **Grow −** on the bushes or
  **Grow +** on the missed water; **Paint −** (Snap to edges on) for small bits.
- **Trails left in the sky:** lower **Rejection (σ)** to 2.5 and stack again.
- **Dark rings with a purple disc around bright stars**, showing once **Reduce** shrinks
  them: stacks made before 2026-12-05 had a bug that carved them around the brightest stars.
  **Restack** to fix it. If dark rings remain after that, the frames were probably sharpened
  in the raw developer: export them again with **Lens Sharpness Optimization** and any
  unsharp mask off, then Refresh and Restack (see
  [Preparing frames in DxO PhotoLab](#preparing-frames-in-dxo-photolab)).
- **A faint purple or blue glow around bright stars:** an optical halo (lens colour
  fringing), left in the starless image even by StarXTerminator. **Chromatic aberration**
  correction in DxO reduces it; a lower **Colour boost** in the stretch keeps it from being
  emphasised.
- **The colour boost turns the sky too blue:** use **Boost about: Sky**.
- **Preview and export differ slightly:** the preview is a reduced copy; noise reduction and
  sharpening show their true effect when zoomed in, where the viewer renders full-resolution
  tiles.
