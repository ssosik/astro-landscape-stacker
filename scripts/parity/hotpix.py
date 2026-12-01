#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Run the Python reference stages 1 and 3 (discover, load, fix_hot_pixels) on a batch and
print the hot-pixel count, noise and the repaired pixel indices (y * width + x), for
comparison with `astro-stack hotpix`.

    scripts/parity/hotpix.py testdata/batch03b/dxo-dng > py.txt   (or several TIFFs)
"""
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "reference" / "python"))
import milky_way_stack as mws  # noqa: E402

def main():
    found, kind = mws.discover([Path(a) for a in sys.argv[1:]], [], mws.DEFAULT_EXPORT_SUFFIX, "auto")
    specs = [(str(p), "tiff" if p.suffix.lower() in mws.TIFF_EXTS else "raw") for _, p in found]
    with ProcessPoolExecutor(8) as ex:
        frames = [f for f, _, _ in ex.map(mws.load_frame, specs)]

    # same computation as fix_hot_pixels, keeping the mask and noise for the report
    excess = None
    for f in frames:
        g = f.mean(axis=2)
        e = g - mws.cv2.medianBlur(g, 3)
        excess = e if excess is None else np.minimum(excess, e)
    noise = 1.4826 * np.median(np.abs(excess - np.median(excess)))
    hot = excess > max(8.0 * noise, 0.002)
    n = mws.fix_hot_pixels(frames, 8.0)
    assert n == int(hot.sum())
    w = frames[0].shape[1]
    print(f"frames {len(frames)} kind {kind}")
    print(f"noise {noise:.8f} threshold {max(8.0 * noise, 0.002):.8f}")
    print(f"hot {n}")
    ys, xs = np.nonzero(hot)
    for y, x in zip(ys, xs):
        print(y * w + x)


if __name__ == "__main__":
    main()
