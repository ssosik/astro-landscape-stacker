# astro-stacker

A self-hosted nightscape stacker with a web UI, in Rust, packaged as a Docker container:
- upload raw frames;
- get a star-aligned sky with a sharp, separately aligned foreground;
- mark and adjust the sky, water, trees and horizon;
- export.

Status: M0 (scaffold) done; M1 (engine parity) next. See [PLAN.md](PLAN.md).

## Quick start

```
cargo build --release
target/release/astro-stack decode frame.dng -o frame.tif            # linear 16-bit, as the Python stacker loads it
target/release/astro-stack decode frame.dng -o frame.tif --encoding srgb16   # for viewing
target/release/astro-stack compare a.tif b.tif --linear             # difference statistics

docker compose up --build                                           # web UI on http://localhost:8080
```

Only demosaiced DNGs (DxO PhotoLab "denoising and optical corrections only" exports) decode so
far; Bayer raws (ARW, ...) need the demosaic planned for M5.

## Layout

- `crates/engine`: stacking algorithms on in-memory buffers (`Image`, statistics so far).
- `crates/imageio`: raw/DNG decode (rawler, LibRaw-matching colour), TIFF read/write, ICC curves.
- `crates/adjust`: region compositing and adjustments (M4; empty for now).
- `crates/server`: axum web server (`astro-server`); landing page and `/api/health` for now.
- `crates/cli`: `astro-stack` command line.
- `scripts/`: `rawpy_decode.py` (reference decode), `check_decode_parity.sh` (M0 check against
  rawpy), `make_ci_batch.py` (downscaled batches for CI). The Python scripts run with `uv`.

- `reference/python/`: the working Python prototype being ported (`milky_way_stack.py`,
  `composite_layers.py`, and `SKILL.md` with the reasoning behind each step).
- `testdata/`: real batches and Python reference outputs; see `testdata/README.md`. Not in
  git.

## Licence

GNU Affero General Public License v3.0 or later; see [LICENSE](LICENSE). If you run a
modified version as a service for other people, you must offer them its source code.
