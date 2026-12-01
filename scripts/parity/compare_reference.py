#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["numpy", "tifffile", "opencv-python-headless"]
# ///
"""M1 parity check (PLAN.md "Testing"): compare an `astro-stack stack --parts` result with a
Python reference set in testdata/*/reference/.

  - composite, sky layer, ground layer: median and 99th-percentile |diff| in linear light
    (full scale = 1), over the sky and over the ground (the reference matte > 0.5 / < 0.5);
  - matte: mean |diff| and the share of pixels differing by more than 0.1
    (Python-vs-Python regressions were held to < 0.001 and < 0.01%).

Exit status 1 if the matte misses those bars or a composite p99 exceeds --max-p99.

    scripts/parity/compare_reference.py RUST_PREFIX REFERENCE_PREFIX [--max-p99 0.002]
e.g. RUST_PREFIX = /tmp/out/A7400472_corrected-mwstack
     REFERENCE_PREFIX = testdata/batch03b/reference/A7400472_stacked
"""
import argparse
import sys

import cv2
import numpy as np
import tifffile

ap = argparse.ArgumentParser()
ap.add_argument("rust")
ap.add_argument("ref")
ap.add_argument("--max-p99", type=float, default=0.002)
a = ap.parse_args()


def srgb_decode(x):
    return np.where(x <= 0.04045, x / 12.92, ((x + 0.055) / 1.055) ** 2.4)


def load(path):
    # both sides are 16-bit sRGB-encoded without a profile for DNG inputs
    return srgb_decode(tifffile.imread(path).astype(np.float64) / 65535.0).astype(np.float32)


ma = cv2.imread(a.rust + "-mask.png", cv2.IMREAD_UNCHANGED).astype(np.float64) / 65535
mb = cv2.imread(a.ref + "-mask.png", cv2.IMREAD_UNCHANGED).astype(np.float64) / 65535
dm = np.abs(ma - mb)
ok = True
mean_d, share = dm.mean(), (dm > 0.1).mean() * 100
print(f"matte: mean |diff| {mean_d:.2e}, > 0.1 at {share:.4f}% of pixels   "
      f"({'pass' if mean_d < 1e-3 and share < 0.01 else 'FAIL'}: bar < 1e-3 and < 0.01%)")
ok &= mean_d < 1e-3 and share < 0.01
sky = mb > 0.5
for name, suffix in (("composite", ".tif"), ("sky layer", "-sky.tif"), ("ground layer", "-ground.tif")):
    ia, ib = load(a.rust + suffix), load(a.ref + suffix)
    for region, m in (("sky", sky), ("ground", ~sky)):
        d = np.abs(ia - ib)[m].ravel()
        p99 = np.percentile(d, 99)
        lvl = np.median(ib[m])
        print(f"{name:12s} over the {region:6s}: |diff| median {np.median(d):.2e}  p99 {p99:.2e}  "
              f"max {d.max():.2e}  (median level {lvl:.2e})")
        if name == "composite":
            ok &= p99 <= a.max_p99
print("PASS" if ok else "FAIL")
sys.exit(0 if ok else 1)
