# astro-stacker

A self-hosted nightscape stacker with a web UI, in Rust, packaged as a Docker container:
- upload raw frames;
- get a star-aligned sky with a sharp, separately aligned foreground;
- mark and adjust the sky, water, trees and horizon;
- export.

Status: planning. See [PLAN.md](PLAN.md).

- `reference/python/`: the working Python prototype being ported (`milky_way_stack.py`,
  `composite_layers.py`, and `SKILL.md` with the reasoning behind each step).
- `testdata/`: real batches and Python reference outputs; see `testdata/README.md`. Not in
  git.
