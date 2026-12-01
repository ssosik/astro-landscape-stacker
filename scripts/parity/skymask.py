#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Run the Python reference up to stage 4 (discover, load, fix_hot_pixels, reference frame,
auto_sky_mask) and save, into OUT_DIR:

  ref-frame.tif   the reference frame after hot-pixel repair (float32), so the Rust side can
                  build its mask from exactly the same pixels (`astro-stack skymask --frame`)
  coarse.tif      top-connected sky before refine_branches (8-bit, 255 = sky)
  sky.tif         the final auto sky mask

    scripts/parity/skymask.py testdata/batch03b/dxo-dng OUT_DIR
"""
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import numpy as np
import tifffile

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "reference" / "python"))
import milky_way_stack as mws  # noqa: E402


def main():
    inputs, out = [Path(a) for a in sys.argv[1:-1]], Path(sys.argv[-1])
    out.mkdir(parents=True, exist_ok=True)
    found, kind = mws.discover(inputs, [], mws.DEFAULT_EXPORT_SUFFIX, "auto")
    specs = [(str(p), "tiff" if p.suffix.lower() in mws.TIFF_EXTS else "raw") for _, p in found]
    with ProcessPoolExecutor(8) as ex:
        frames = [f for f, _, _ in ex.map(mws.load_frame, specs)]
    mws.fix_hot_pixels(frames)
    ref = len(frames) // 2
    print(f"frames {len(frames)}, reference {found[ref][0]}", file=sys.stderr)
    tifffile.imwrite(out / "ref-frame.tif", frames[ref].astype(np.float32), photometric="rgb")

    seen = {}
    orig = mws.refine_branches

    def spy(img, sky, *a, **k):
        seen["coarse"] = sky.copy()
        return orig(img, sky, *a, **k)

    mws.refine_branches = spy
    sky = mws.auto_sky_mask(frames[ref])
    for name, m in (("coarse", seen["coarse"]), ("sky", sky)):
        tifffile.imwrite(out / f"{name}.tif", (m.astype(np.uint8) * 255))
    print(f"sky {sky.mean() * 100:.3f}%  coarse {seen['coarse'].mean() * 100:.3f}%")


if __name__ == "__main__":
    main()
