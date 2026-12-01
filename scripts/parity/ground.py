#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Run the Python reference through stage 5 (discover, load, hot pixels, auto sky mask,
ground_homographies) and print, per frame, the ground shift, ECC score and homography, in
the format `astro-stack ground` prints.

    scripts/parity/ground.py testdata/batch03b/dxo-dng
"""
import sys
import time
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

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
    sky = mws.auto_sky_mask(frames[ref])
    t = time.time()
    lines = []
    Gs = mws.ground_homographies(frames, ref, sky, lines.append)
    print(f"ground registration {time.time() - t:.1f}s", file=sys.stderr)
    h, w = sky.shape
    for j in sorted(Gs):
        H = Gs[j] / Gs[j][2, 2]
        c = mws.apply_h(Gs[j], np.array([[w / 2, h * 0.75]]))[0] - [w / 2, h * 0.75]
        cc = next((ln.split("ecc ")[1].rstrip(")") for ln in lines if ln.startswith(f"  ground {j:2d}:")), "ref")
        print(f"{j:2d} shift {np.hypot(*c):7.3f} ecc {cc} H " + " ".join(f"{v:.7g}" for v in H.ravel()))


if __name__ == "__main__":
    main()
