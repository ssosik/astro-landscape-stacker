#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "tifffile"]
# ///
"""Decode a raw or DNG exactly as reference/python/milky_way_stack.py `develop_raw` does
(LibRaw: linear, camera WB, sRGB primaries, no auto-brightening) and save a 16-bit TIFF.

This is the reference that `astro-stack decode` is checked against (milestone M0).

    scripts/rawpy_decode.py IN.dng OUT.tif
"""
import sys

import numpy as np
import rawpy
import tifffile

src, dst = sys.argv[1], sys.argv[2]
with rawpy.imread(src) as r:
    rgb = r.postprocess(gamma=(1, 1), no_auto_bright=True, output_bps=16, use_camera_wb=True,
                        fbdd_noise_reduction=rawpy.FBDDNoiseReductionMode.Off)
    print("rgb_xyz_matrix", r.rgb_xyz_matrix[:3].round(4).tolist())
    print("color_matrix", r.color_matrix.round(4).tolist())
    print("camera_whitebalance", r.camera_whitebalance, "daylight", r.daylight_whitebalance)
    print("black", r.black_level_per_channel, "white", r.white_level, "sizes", r.sizes)
tifffile.imwrite(dst, rgb, photometric="rgb")
print(dst, rgb.shape, rgb.dtype, "max", rgb.max())
