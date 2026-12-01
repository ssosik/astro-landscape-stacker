# Example: tracked sky + untracked ground frame (batch14a, 2026-11-30)

A worked end-to-end workflow from a real shoot (Sony A7 IV, FE 24mm F1.4 GM, star tracker,
DxO PhotoLab), kept for reference. Frame names are from that batch.

`A7400613.ARW` has a clean horizon but fuzzy stars (shot without tracking).

The remaining images (`A7400615.ARW` onwards) have a fuzzy horizon but clean stars (tracked).

The plan: stack 615 onwards for the sky, and take the ground from 613 alone. The stacker does
the merge with `--ground-frame`: it aligns 613 to the stack on the treeline and builds the
sky/ground mask from it, so no hand masking is needed.

# Steps

1. Open `A7400613.ARW` and `A7400615.ARW` in DxO PhotoLab. Apply DeepPRIME 3, lens
   corrections and chromatic aberration correction.

2. Copy the correction settings from `A7400615.ARW` and paste them onto **all** the other
   images, **including `A7400613.ARW`**. 613 needs the same lens corrections (distortion,
   vignetting) as the stacked frames, or its treeline won't line up with the stack across the
   whole frame.

3. Export as DNG ("denoising and optical corrections only"):
   - `A7400615.ARW` through the end → `export/`
   - `A7400613.ARW` → a **separate** folder, `export-ground/`, so it isn't stacked with the rest

   The exposure, white balance and tone settings are not baked into DNG exports; set them on
   the stacked layers in step 5.

4. Run the stack, pointing at `export/`. The DNGs are named `_corrected`, which the stacker
   doesn't recognise as exports of the ARWs. Run on the batch folder, it would stack the raw
   ARWs, including 613, instead.
   ```
   ~/.claude/skills/milky-way-stack/milky_way_stack.py export --parts \
       --ground-frame export-ground/A7400613_corrected.dng \
       -o export/upright/A7400615-gf-mwstack.tif
   ```
   `-o` picks a new folder and name, because the stacker never overwrites existing files.
   The outputs come out **upright (portrait)**: the stacker turns the frames upright from the
   camera's orientation tag. Before 2026-11-30 it stacked them sideways, which made the lake
   count as sky. That's why the earlier `export/A7400615-gf-mwstack*` files are wrong.
   Check the log line `ground frame A7400613_corrected.dng: shift ... (ecc ...)`. An ECC
   above about 0.9 means 613 aligned well; the shift is the tracker's drift between 613 and the
   reference frame. The log also prints 613's brightness compared with the stacked ground; it
   is not adjusted.

5. Open `export/upright/A7400615-gf-mwstack-sky.tif` and
   `export/upright/A7400615-gf-mwstack-ground.tif` in PhotoLab and edit each as a whole image:
   the sky for exposure, colour and contrast; the ground (613) for exposure and shadows. Judge
   each only on its own subject; the rest is filler the mask hides.
   - No rotation is needed; they're already upright. Don't crop, straighten or apply distortion
     correction to the layers. A rotation alone is tolerated: `composite_layers.py` turns the
     mask to match.
   - To reuse earlier edits, apply them as a preset rather than copying the old `.dop` files.
     Those include the rotation, which would now turn the layers sideways.

   Export both as 16-bit TIFF, then recombine:
   ```
   ~/.claude/skills/milky-way-stack/composite_layers.py \
       export/upright/A7400615-gf-mwstack-sky_DxO.tif \
       export/upright/A7400615-gf-mwstack-ground_DxO.tif \
       export/upright/A7400615-gf-mwstack-mask.png \
       -o export/upright/A7400615-processed.tif
   ```
   Use the `_DxO` (edited) files here, not the unedited `-sky.tif` and `-ground.tif`.

6. Open `export/upright/A7400615-processed.tif` in PhotoLab for the final global edit (levels,
   colour, crop), and export as TIFF. The ground from 613 is already in place, so this is
   the only final pass needed.

## Fallback: merging 613 by hand in Affinity

Only if `--ground-frame` doesn't align 613 well (low ECC in the log, or a doubled treeline):

- Use the exported `export-ground/A7400613_corrected.dng` (or a TIFF exported with the same
  settings), not the raw `A7400613.ARW`. Affinity would develop the raw without DxO's lens
  corrections and denoising.
- Align on the **treeline**, not the stars. The camera was tracking, so the ground drifts
  between frames, and 613's stars are trailed.
- Place 613 above the composite, aligned to it, and use `export/upright/A7400615-gf-mwstack-mask.png`
  (white = sky) inverted as 613's layer mask, instead of hand-made selections.
- Merge before the final edit (step 6), so the tonal pass covers both.
