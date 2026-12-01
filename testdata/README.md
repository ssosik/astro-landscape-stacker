# Test data

Real batches from the ADK 2026-09-11 shoot: Sony A7 IV, FE 24mm F1.4 GM at f/2, ISO 800,
on a tracking mount. The stars stay nearly fixed and the foreground drifts about 10–12 px
per frame. The files are APFS clones of the originals in
`~/Documents/Photography/Astrophotography/ADK 9-11-2026/`. They take no extra disk space
until either copy changes.

Keep this folder out of git (it's about 4.5 GB). See `.gitignore`.

| Set | Contents | What it tests |
|---|---|---|
| `batch03b/` | 8 × 25 s (472–479). `raw/` ARW + `.dop`; `dxo-dng/` DxO "denoising and optical corrections" DNGs; `reference/` Python stacker output (2026-12-01, with the skyline-strip fix) | Hardest case: tracked ground (10.8 px/frame), lake with reflections, twilight on the right, a tree at the far left with sky gaps, a distant hazy ridge. All the batch03b matte guards in `reference/python/SKILL.md` came from this set |
| `batch06a/` | 9 × 25 s (513–522, 519 excluded). `raw/`, `dxo-dng/`, `reference/` (Python output regenerated 2026-12-01 with the frozen prototype; the 2026-11-29 output, from before the batch03b matte changes, is in `reference/2026-11-29/`) | Regression set |
| `batch14a/` | `raw/`: 10 tracked × 30 s (615–625, without 617); `raw-ground-frame/`: A7400613, an untracked exposure with a sharp horizon; `flagged/`: 614, 617, 626 (rejected by `night-sky-batches`); `final-edit-by-hand.tif`: the finished image from the DxO + Python workflow | `--ground-frame` merge (align an untracked frame on the treeline, ECC > 0.9). `WORKFLOW-dxo-python.md` is the step-by-step it should replace. No DxO DNGs (the exports were deleted), so this set also exercises raw decoding |
| `batch15a/` | 4 × 61 s (627–630); `flagged/` 631, 632 | Small, fast smoke test; longer exposure |

**Reference outputs** (`reference/`)
- `*_stacked.tif` / `*-mwstack.tif`: the composite.
- `-sky.tif`, `-ground.tif`: the split layers.
- `-mask.png`: 16-bit soft matte, white = sky.
- `-skycount.png`: how many frames saw sky at each pixel.
- `-preview.jpg`: preview of the composite.
- All are 16-bit, encoded in the input's profile. Decode through the ICC tone curve before
  comparing in linear light; `reference/python/milky_way_stack.py` (`load_tiff`, `icc_trc`)
  shows how.

**Regenerating a Python reference**

Clone the sky and ground TIFFs from the Python run's output folder into the batch's
`reference/` folder.

```
~/.claude/skills/milky-way-stack/milky_way_stack.py testdata/batch03b/dxo-dng --parts \
    -o /tmp/ref/A7400472_stacked.tif
```

For batch14a, add `--ground-frame <decoded A7400613>`. The Python tool expects the ground
frame processed the same way as the stack.

**CI batch** (`ci/`, from `scripts/fetch_ci_data.sh`)

A full-resolution 1600×1600 crop of batch15a's four frames (float16 TIFFs) and the frozen
Python stacker's output on them; `ci/README.txt` says how it was made. It is published as the
asset of the GitHub release `ci-data-v1`; `scripts/fetch_ci_data.sh` downloads it, checks its
SHA-256 and unpacks it here (it uses `ci-release/astro-ci-v1.tar.gz` when present). CI runs
`cargo test` with it; `crates/cli/tests/parity.rs` holds the bars.

**Parity tests**

```
scripts/fetch_ci_data.sh && cargo test -p cli --test parity          # CI batch
cargo test --release -p cli --test parity -- --ignored                # batch03b, batch06a
target/release/astro-stack parity OUT_PREFIX REFERENCE_PREFIX         # any result vs reference
```
