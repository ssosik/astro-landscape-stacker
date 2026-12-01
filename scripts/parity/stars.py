#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Run the Python reference through stage 6 (stars and sky warps) and print, per frame, the
star count, kept matches, residual rms, centre shift and the warp (homography, then the 10 x
and 10 y residual coefficients), in the format `astro-stack stars` prints.

    scripts/parity/stars.py testdata/batch03b/dxo-dng
"""
import sys
import time
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import cv2
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "reference" / "python"))
import milky_way_stack as mws  # noqa: E402


def main():
    found, _ = mws.discover([Path(a) for a in sys.argv[1:]], [], mws.DEFAULT_EXPORT_SUFFIX, "auto")
    specs = [(str(p), "tiff" if p.suffix.lower() in mws.TIFF_EXTS else "raw") for _, p in found]
    with ProcessPoolExecutor(8) as ex:
        frames = [f for f, _, _ in ex.map(mws.load_frame, specs)]
    mws.fix_hot_pixels(frames)
    ref = len(frames) // 2
    sky_ref = mws.auto_sky_mask(frames[ref])
    h, w = sky_ref.shape
    Gs = mws.ground_homographies(frames, ref, sky_ref, lambda s: None)
    sky_masks = [sky_ref if i == ref else
                 cv2.warpPerspective(sky_ref.astype(np.uint8), Gs[i], (w, h), flags=cv2.INTER_NEAREST,
                                     borderMode=cv2.BORDER_REPLICATE).astype(bool)
                 for i in range(len(frames))]
    t = time.time()
    stars = []
    for i, f in enumerate(frames):
        region = cv2.erode(sky_masks[i].astype(np.uint8), np.ones((61, 61), np.uint8)).astype(bool)
        region[:40] = region[-40:] = False
        region[:, :40] = region[:, -40:] = False
        stars.append(mws.detect_stars(f, region))
    Hs = {ref: np.eye(3)}
    for direction in (1, -1):
        i = ref
        while 0 <= i + direction < len(frames):
            j = i + direction
            H0 = mws.translation_guess(stars[i], stars[j], (h, w))
            Hs[j] = mws.fit_homography(stars[i], stars[j], H0, tols=(30, 8, 3)) @ Hs[i]
            i = j
    out = []
    for i in range(len(frames)):
        if i == ref:
            out.append(f"{i:2d} stars {len(stars[i])} ref")
            continue
        H = mws.fit_homography(stars[ref], stars[i], Hs[i], tols=(6, 2.5))
        wp = mws.Warp(H, (h, w))
        a_, b_ = mws.match(stars[ref], stars[i], H, 2.5)
        rms, n = wp.fit_residual(a_, b_)
        shift = np.hypot(*(mws.apply_h(H, np.array([[w / 2, h / 2]])) - [w / 2, h / 2])[0])
        vals = list((H / H[2, 2]).ravel()) + list(wp.cx) + list(wp.cy)
        out.append(f"{i:2d} stars {len(stars[i])} kept {n} rms {rms:.4f} shift {shift:.3f} W "
                   + " ".join(f"{v:.9e}" for v in vals))
    print(f"stars stage {time.time() - t:.1f}s", file=sys.stderr)
    print("\n".join(out))


if __name__ == "__main__":
    main()
