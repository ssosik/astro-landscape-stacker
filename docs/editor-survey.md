# Survey: editing tools in other astro image processors

Compiled 2026-12-02 to inform M4's controls (PLAN.md): which operations astrophotography
editors offer, how they are usually controlled, which have source we could learn from, and
which matter for astro-landscape-stacker's nightscapes (a sky over a landscape, not a deep-sky target).

The sources are web pages and community forums (listed at the end). Settings and licences
change between versions, so anything we borrow should be checked against the current
documentation and LICENSE file first.

## The tools

| Tool | What it is | Source | Licence |
|---|---|---|---|
| **Siril** | Free stacker and editor for deep sky, with a processing menu and scripting | Open (C) | GPL-3.0-or-later (verify in the repository) |
| **PixInsight** | The reference commercial editor: "processes" plus JavaScript (PJSR) scripts | Core closed; PCL library and many scripts open (GitLab since 2019) | Core commercial; PCL under PCLL (BSD-like); scripts vary (some MIT) |
| **GHS** (Generalized Hyperbolic Stretch) | A stretch family by its own authors, built into Siril and a PixInsight module | Open (ghsastro repository) | check the repository |
| **GraXpert** | Background (gradient) extraction and AI denoise, stand-alone or from Siril/PixInsight | Open (Python) | stated as free and open; licence not confirmed in our search |
| **Seti Astro Suite Pro** | Open Python toolkit (GHS with preview, statistical stretch, star tools, etc.) | Open (GitHub `setiastro/setiastrosuitepro`) | GPL-3.0 per an older PyPI listing (verify) |
| **RC Astro** (StarXTerminator, NoiseXTerminator, BlurXTerminator) | Commercial AI tools: star removal, noise reduction, deconvolution; plug-ins and a CLI, also usable from Siril | Closed | commercial |
| **JR Astrophotography Macros** (James Ritson) | 100+ macros for Affinity Photo (V20): stretches, colour, live masks, star size reduction, denoise | Closed (paid macros) | commercial |
| **AstroWizard** | New free deep-sky app in open beta: a guided workflow of steps ("spells") | Not found | unknown |
| **Sequator** | Windows nightscape stacker: freeze ground, reduce light pollution, enhance stars, distortion correction | Closed; may be discontinued | freeware |
| **Starry Landscape Stacker** | macOS nightscape stacker: separate sky/ground alignment via a sky mask | Closed | commercial |

AstroWizard, the JR macros and the RC Astro tools are closed: only their ideas and controls
can inform us. Siril, GHS, GraXpert, Seti Astro Suite Pro and PixInsight's open scripts are
places to read actual algorithms. GPL-3.0 code may be combined into this AGPL-3.0 project;
PCLL/MIT code may too (with notices). Anything else: ideas only.

## Operations, by kind

### 1. Background / gradient removal
- **Siril:** background extraction from sample points (polynomial or RBF); GraXpert from
  within Siril.
- **PixInsight:** DBE (Dynamic Background Extraction, user-placed samples) and ABE (Automatic
  Background Extractor); GraXpert as a module.
- **GraXpert:** one-click AI background extraction (a model; CLI flag
  `background-extraction`), or classic sample-based.
- **Affinity / JR macros:** Affinity's own background removal (destructive); the macros add
  live background masks and "reduce background luminosity" steps.
- **Sequator:** "reduce light pollution", analysing only the sky above its detected horizon,
  with a strength (too strong turns the sky an unnatural colour).
- **For astro-landscape-stacker:** our case is Sequator's: fit the background on the sky region only
  (the matte), never across the horizon. A smooth surface (low-order polynomial or RBF on
  samples) fitted to the starless sky, subtracted (light pollution) or divided (vignetting),
  with a strength slider; it maps onto PLAN's "remove the sky gradient" item. Keep the
  twilight glow optional: it is often wanted.

### 2. Colour calibration
- **Siril:** colour calibration (manual or photometric, PCC/SPCC against star catalogues;
  needs a plate solve); "Remove green noise" (SCNR).
- **PixInsight:** SPCC (spectrophotometric colour calibration from real star spectra); SCNR.
  Forum debate: after SPCC, SCNR can undo the calibration.
- **For astro-landscape-stacker:** we have white balance (temperature/tint). A "neutral background"
  button (make the sky background grey from the starless sky) is cheap and common; star-based
  calibration would need a plate solve and is out of scope for now. SCNR (green removal:
  `g = min(g, (r + b) / 2)` style) is a cheap per-region option for airglow/green casts.

### 3. Stretching (linear → display)
- **Siril:** asinh transform, MTF / histogram transformation, and **GHS**, which its
  documentation calls its most capable stretch; an "RGB blend" clipping mode.
- **PixInsight:** HistogramTransformation, ArcsinhStretch (black point and stretch factor),
  MaskedStretch, GHS (module), and statistical stretch scripts.
- **GHS parameters:** stretch factor **D** (strength), local intensity **b** (how tightly the
  added contrast is focused), symmetry point **SP** (the brightness that gets the most
  contrast, usually in the histogram peak), shadow protection **LP** (0 ≤ LP ≤ SP) and
  highlight protection **HP** (SP ≤ HP ≤ 1, default 1). Usually applied in several gentle
  passes; overstretching bloats stars.
- **JR macros:** tone-stretch macros (they no longer denoise as a side effect).
- **For astro-landscape-stacker:** our display curve is a fixed `asinh(8n)/asinh(8)` after normalising
  to a measured background and white. Expose it as a "Stretch" section of the global layer:
  black point and stretch factor (ArcsinhStretch-like) first; GHS (D, b, SP, LP, HP) second,
  as the curve family to offer once the basics work. Colour-preserving stretch (stretch the
  luminance, keep RGB ratios: "RGB blend") answers PLAN's "stretch the sky colours" item.

### 4. Stars: separation, recombination and reduction
- **Removal:** StarNet++ (open source; integrated in Siril and PixInsight) and RC Astro
  StarXTerminator (commercial AI). Both produce a starless image.
- **The star layer:** "unscreen": `stars = 1 − (1 − original) / (1 − starless)`, so that
  screening it back, `1 − (1 − starless)(1 − stars)`, restores the original. Recombine late,
  after processing each layer (Siril's Star Recomposition tool previews both, with GHS on the
  starless and modified asinh on the stars).
- **Reduction:** stretch the stars-only layer less (or partially) before screening it back;
  Bill Blanshan's star reduction scripts and EZ Star Reduction in PixInsight; morphological
  transformation (erosion) through a star mask; JR macros' "star size reduction". Forum
  warning: too much reduction looks wrong, and repeated non-linear passes look bad.
- **Other:** Siril's unclip stars and star resynthesis (repair badly shaped stars); Seti Astro
  Star Stretch (stretch stars-only, boost star colour, remove green); Sequator's "enhance
  star".
- **For astro-landscape-stacker:** we can skip AI star removal for nightscapes: our sky is a stack with
  known star positions and sizes (M1's star detection), and a starless sky can be made by
  replacing star discs with a local background estimate (morphological opening or a median
  per star footprint). Then: process the starless sky (gradient, stretch, colour), process the
  stars (reduction = shrink and dim through their masks, plus colour), screen them back. This
  covers PLAN's "remove stars temporarily", "star reduction slider" and "auto-resolve the
  stars" items with one mechanism.

### 5. Noise reduction
- **Siril:** wavelet-based options, GraXpert denoise, and RC Astro NoiseXTerminator from
  within Siril.
- **PixInsight:** MultiscaleLinearTransform, TGVDenoise; NoiseXTerminator. Its manual says to
  denoise only after any deconvolution.
- **NoiseXTerminator controls:** separate strength for high- and low-frequency noise, each for
  intensity and colour (four sliders); AI3 model.
- **GraXpert:** AI denoise with a 0–1 strength.
- **For astro-landscape-stacker:** stacking already removes most noise. A gentle, per-region denoise
  with separate luminance and colour strengths, and a frequency split (fine/coarse), matches
  NoiseXTerminator's controls without AI: e.g. à trous wavelet thresholding (as Siril and
  PixInsight's MLT do). Most useful on the ground (shadow lifts) and on dim sky.

### 6. Sharpening and deconvolution
- **Siril:** deconvolution; à trous wavelets for detail.
- **PixInsight:** Deconvolution, MLT; BlurXTerminator with stellar and non-stellar sharpening
  amounts and "correct only" (fix guiding, coma, chromatic aberration without sharpening).
- **For astro-landscape-stacker:** unsharp mask / wavelet detail boost per region (ground texture,
  Milky Way structure), protected from stars. Deconvolution can wait.

### 7. Local contrast and HDR
- **PixInsight:** LocalHistogramEqualization, HDRMultiscaleTransform; **Siril:** wavelets.
- **For astro-landscape-stacker:** a "local contrast" slider (large-radius unsharp mask on luminance,
  i.e. clarity), per region; especially for the Milky Way core against the starless sky.

### 8. Masks and workflow
- **PixInsight:** masks are images applied to processes (star masks, range masks).
- **JR macros:** live, non-destructive masks (background, stars), reused by later macros.
- **Starry Landscape Stacker:** a hand-drawn sky mask; **Sequator:** an automatic horizon.
- **AstroWizard:** a guided sequence of steps ("spells") instead of a blank toolbox.
- **For astro-landscape-stacker:** our regions already cover masks (live, combinable). Two ideas to
  borrow: masks derived from image content inside a layer (a luminance or colour range mask,
  like PixInsight range masks: "only the bright part of this region"), and a guided default
  pipeline (detect regions → neutral background → gradient → stretch → colour → stars) that
  a beginner can accept step by step, AstroWizard-style.

## What this suggests for M4

Steps 4 and 5 of M4, reordered by how much a nightscape edit needs them:

1. **Stretch controls** on the global layer: black point and stretch factor of the asinh curve
   we already use, then GHS (D, b, SP, LP, HP) as the advanced curve; colour-preserving mode.
2. **Sky background:** neutral-background button, then a gradient fit on the sky region only
   (polynomial/RBF on automatic samples) with strength and "keep twilight glow".
3. **Starless / stars split** from our own star detection, with star reduction (amount),
   star colour, and screen recombination: one mechanism for three PLAN items.
4. **Per-region tone curve** and **HSL by hue band** (already planned); SCNR as a checkbox.
5. **Noise reduction** with luminance and colour strengths and a fine/coarse split (wavelets).
6. **Sharpening and local contrast** (unsharp mask / clarity), protected from stars.

Open sources to read when implementing: Siril (background extraction, GHS, asinh, star
recomposition, wavelets), the GHS authors' repository (exact GHS equations), GraXpert (classic
background fit), StarNet++ (only if we ever want AI star removal), Seti Astro Suite Pro.

## Sources

- Siril: [Star Recomposition](https://siril.readthedocs.io/en/1.2/processing/stars/star-recomp.html),
  [StarNet++ integration](https://siril.org/tutorials/integrated-starnet/),
  [GHS tutorial](https://siril.org/tutorials/ghs),
  [Image stretching](https://siril.readthedocs.io/en/stable/processing/stretching.html),
  [1.2.0-rc1 notes](https://siril.org/download/2023-06-01-siril-1.2.0-rc1),
  [Image processing menu (1.0 guide)](https://free-astro.org/siril_doc-en/co/ImageProcessingMenu.html),
  [GraXpert interface](https://siril.readthedocs.io/de/stable/processing/graxpert.html),
  [RC-Astro tools available in Siril](https://siril.org/2026/06/rc-astro-tools-available-in-siril/)
- PixInsight: [developer / open source](https://pixinsight.com/developer),
  [PJSR on GitLab](https://gitlab.com/pixinsight/PJSR/-/forks),
  [GHS process module thread](https://app.astrobin.com/forum/topic/49835/stretching/generalizedhyperbolicstretch-precess-module-for-pixinsight),
  [basic post-processing tutorial](https://www.highpointscientific.com/astronomy-hub/post/basic-post-processing-tutorial-with-pixinsight),
  [workflow discussion](https://ssr.app.astrobin.com/forum/topic/62374/improvements-to-my-pixinsight-workflow),
  [EZ Processing Suite archive](https://awesome.ecosyste.ms/projects/github.com%2Farkatufus%2Fez-processing-suite),
  [DeepSkyWorkflow scripts](https://www.github.com/DeepSkyWorkflows/DeepSkyWorkflowScripts)
- GHS parameters: [pixls.us discussion](https://discuss.pixls.us/t/generalized-hyperbolic-stretch/45827)
- GraXpert: [GitHub](https://github.com/Steffenhir/GraXpert), [PyPI](https://pypi.org/project/graxpert/)
- Seti Astro Suite Pro: [PyPI](https://pypi.org/project/setiastrosuitepro/),
  [releases](https://github.com/setiastro/setiastrosuitepro/releases),
  [review](https://www.diyphotography.net/enhance-your-deep-sky-workflow-with-seti-astro-suite/)
- RC Astro: [site](https://www.rc-astro.com), [NoiseXTerminator manual](https://rc-astro.com/noisexterminator-2-ai3-user-manual-pixinsight),
  [BlurXTerminator](https://www.rc-astro.com/product/bxt/),
  [BlurXTerminator process](https://telescope.live/blog/pixinsight-blur-xterminator-process),
  [StarXTerminator workflow](https://telescope.live/tutorials/starxterminator-workflow)
- Star separation and reduction: [StarXTerminator process thread](https://astrobin.com/forum/c/astrophotography/deep-sky-processing-techniques/starxterminator-process),
  [blending RGB stars](https://www.astrobin.com/forum/c/astrophotography/deep-sky-processing-techniques/an-excellent-method-of-blending-rgb-stars-with-a-narrowband-image/?page=1),
  [best star minimization techniques](https://app.astrobin.com/forum/topic/154048/best-star-minimization-techniques),
  [star bloat after StarXTerminator](https://ssr.app.astrobin.com/forum/topic/60229/looking-for-guidance-on-controlling-star-bloat-when-stretching-a-stars-only-image-after-using-starxterminator)
- JR macros: [Gumroad](https://jamesritson.gumroad.com/l/jr_astrophotography_macros),
  [AstroBin thread](https://ssr.app.astrobin.com/forum/topic/20365/processing/affinity-astrophotography-macros),
  [Sky at Night review of Affinity Photo 2](https://www.skyatnightmagazine.com/reviews/software/serif-affinity-photo-2-software)
- AstroWizard: [comparison with Siril and PixInsight](https://www.zelpio.com/blog/astro-wizard-vs-siril-vs-pixinsight-2026/)
  (includes a product link, possibly promotional)
- Nightscape stackers: [Sequator manual](https://sites.google.com/view/sequator/manual),
  [Starry Landscape Stacker](https://apps.apple.com/app/id550326617),
  [Sequator listing](https://alternativeto.net/software/sequator/about/)
