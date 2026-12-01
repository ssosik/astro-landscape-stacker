#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "tifffile"]
# ///
"""Compare `astro-stack stack` output (sky.tif, ground.tif) with the Python stage 10 results
dumped by scripts/parity/combine_dump.py, with the PLAN.md parity metrics: median and 99th
percentile absolute difference (full scale = 1), over the sky and over the ground of the
Python reference sky mask, plus the same relative to the local level.

    scripts/parity/compare_stack.py RUST_OUT_DIR PYTHON_DUMP_DIR
"""
import sys
from pathlib import Path

import numpy as np
import tifffile

rs, py = Path(sys.argv[1]), Path(sys.argv[2])
n, h, w, _ = map(int, (py / "dims.txt").read_text().split())
sky = np.fromfile(py / "sky_ref.u8", np.uint8).reshape(h, w).astype(bool)
for name, region_name, region in (("sky", "sky", sky), ("ground", "ground", ~sky)):
    a = tifffile.imread(rs / f"{name}.tif").astype(np.float32)
    b = np.fromfile(py / f"{name}_img.f32", np.float32).reshape(h, w, 3)
    d = np.abs(a - b)[region].ravel()
    lvl = np.median(b[region])
    print(f"{name:6s} over the {region_name:6s} ({region.mean() * 100:5.1f}% of pixels): |diff| median {np.median(d):.2e}  "
          f"p99 {np.percentile(d, 99):.2e}  max {d.max():.2e};  median level {lvl:.2e} "
          f"(p99 = {np.percentile(d, 99) / lvl * 100:.2f}% of it)")
