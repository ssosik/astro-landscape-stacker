# astro-landscape-stacker

A self-hosted nightscape stacker with a web UI, in Rust, packaged as a Docker container:
- upload raw frames;
- get a star-aligned sky with a sharp, separately aligned foreground;
- mark and adjust the sky, water, trees and horizon;
- export.

Status: M0–M4 (engine, server and UI, regions, adjustments) done; M5 (raw development without
DxO) postponed. See [PLAN.md](PLAN.md).

**Using it:** [docs/guide.md](docs/guide.md) walks through a batch from upload to export, with
suggested edits; the app shows the same guide under **Guide**.

## Quick start

```
cargo build --release
target/release/astro-stack stack testdata/batch03b/dxo-dng --parts     # stack a batch
target/release/astro-stack stack frames/*.tif --ground-frame untracked.tif -o out/stack.tif
target/release/astro-stack stack --help                                # all options

docker compose up --build                                              # web UI on http://localhost:8080

cd crates/ui && trunk build --release                                  # the UI for a local astro-server

cargo install tauri-cli --version "^2" --locked                        # once
cd crates/ui && trunk build --release && cd ../desktop && cargo tauri build   # the Mac app
```

The **Mac app** (`crates/desktop`, Tauri) runs the same server inside the app on a private
local port and shows the UI in a native window; projects live in
`~/Library/Application Support/app.astrolandscapestacker.desktop`, exports go to Downloads. The build
writes `crates/desktop/target/release/bundle/macos/astro-landscape-stacker.app` and a `.dmg`. It is
signed ad hoc, which runs on the Mac that built it; giving it to others needs an Apple
Developer ID and notarisation (see PLAN.md). When RC Astro's command-line tool is installed
(`/Applications/RC-Astro/CLI/rc-astro`), the app also runs your own licensed BlurXTerminator,
NoiseXTerminator and StarXTerminator on a stack (see the guide).

`stack` does what `reference/python/milky_way_stack.py` does, with the same options and outputs:
`<first>-mwstack.tif` (16-bit, encoded like the input exports, or sRGB) and `-preview.jpg`;
with `--parts` also `-sky.tif`, `-ground.tif`, `-mask.png` (16-bit sky fraction) and
`-skycount.png`. Debug commands for each stage (`decode`, `discover`, `hotpix`, `skymask`,
`ground`, `stars`, `warp`, `compare`, `mask-diff`) print what `scripts/parity/*.py` print for the
Python version.

Raw input: demosaiced DNGs (DxO PhotoLab "denoising and optical corrections only" exports) and
TIFFs decode today; Bayer raws (ARW, ...) need the demosaic planned for M5.

## Layout

- `crates/engine`: the stacking pipeline on in-memory buffers (`engine::pipeline::run`).
- `crates/imageio`: raw/DNG decode (rawler, LibRaw-matching colour), TIFF/PNG/JPEG output, ICC curves.
- `crates/adjust`: region compositing and adjustments (M4; empty for now).
- `crates/server`: axum web server (`astro-server`): projects, resumable uploads, stacking jobs
  with live progress over a WebSocket, results and viewer tiles (API in `crates/server/src/api.rs`).
- `crates/api`: the API's JSON types, shared by the server and the UI.
- `crates/ui`: the browser UI (Leptos, wasm32; its own workspace, built with `trunk`).
- `crates/cli`: `astro-stack` command line.
- `scripts/`: `rawpy_decode.py` (reference decode), `check_decode_parity.sh` (M0 check against
  rawpy), `make_ci_batch.py` (downscaled batches for CI), and `parity/` (each stage of the Python
  version, and `compare_reference.py` for the M1 check against `testdata/*/reference/`). The
  Python scripts run with `uv`.

- `reference/python/`: the working Python prototype being ported (`milky_way_stack.py`,
  `composite_layers.py`, and `SKILL.md` with the reasoning behind each step).
- `testdata/`: real batches and Python reference outputs; see `testdata/README.md`. Not in
  git.

## Licence

GNU Affero General Public License v3.0 or later; see [LICENSE](LICENSE). If you run a
modified version as a service for other people, you must offer them its source code.
