#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "tifffile"]
# ///
"""Make a small copy of a test batch for CI: each frame decoded as the Python stacker does
(rawpy, linear, camera WB, sRGB primaries), optionally cropped and/or box-binned, and saved as
a float TIFF. Float TIFFs are linear by convention, so both the Python stacker (`load_tiff`)
and `astro-stack` read them without a profile.

    scripts/make_ci_batch.py testdata/batch15a/raw ci/frames --crop 1200,4200,1600,1600 --float16

Prefer --crop to --bin: the pipeline's constants are in pixels (median windows, blur sigmas,
borders), so binned frames stop exercising stage 5 (ground ECC fails at 4x, in the Python too).
"""
import argparse
from pathlib import Path

import numpy as np
import rawpy
import tifffile

RAW_EXTS = {".dng", ".arw", ".cr2", ".cr3", ".nef", ".raf", ".orf", ".rw2"}

ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
ap.add_argument("src", type=Path, help="folder of raw/DNG frames")
ap.add_argument("dst", type=Path, help="output folder")
ap.add_argument("--bin", type=int, default=1, help="binning factor (default 1: none)")
ap.add_argument("--crop", help="X,Y,W,H window of the upright frame, applied before binning")
ap.add_argument("--float16", action="store_true", help="store half floats (half the size)")
args = ap.parse_args()

frames = sorted(p for p in args.src.iterdir() if p.suffix.lower() in RAW_EXTS and not p.name.startswith("."))
if not frames:
    raise SystemExit(f"no raw/DNG frames in {args.src}")
args.dst.mkdir(parents=True, exist_ok=True)
b = args.bin
for p in frames:
    with rawpy.imread(str(p)) as r:
        rgb = r.postprocess(gamma=(1, 1), no_auto_bright=True, output_bps=16, use_camera_wb=True,
                            fbdd_noise_reduction=rawpy.FBDDNoiseReductionMode.Off)
    img = rgb.astype(np.float32) / 65535.0
    if args.crop:
        x, y, cw, ch = map(int, args.crop.split(","))
        img = img[y:y + ch, x:x + cw]
    h, w = (img.shape[0] // b) * b, (img.shape[1] // b) * b
    small = img[:h, :w].reshape(h // b, b, w // b, b, 3).mean(axis=(1, 3), dtype=np.float64).astype(np.float32)
    out = args.dst / f"{p.stem}.tif"
    tifffile.imwrite(out, small.astype(np.float16) if args.float16 else small, photometric="rgb",
                     compression="zlib")
    print(f"{p.name} -> {out} {small.shape[1]}x{small.shape[0]}")
