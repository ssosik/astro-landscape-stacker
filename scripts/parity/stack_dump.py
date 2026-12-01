#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Stage 7 parity on identical inputs: run the Python reference through the sky warps, then
dump, for frame INDEX (not the reference), its input frame, sky warp, ground homography and
sky mask, and the Python stage 7 outputs (sky/ground stack layers and weights), as raw
little-endian arrays plus params.txt. `cargo run --example stack_debug -p engine -- OUT_DIR`
recomputes stage 7 from the dumped inputs and compares.

    scripts/parity/stack_dump.py INDEX OUT_DIR frames-or-folder...
"""
import sys
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import cv2
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "reference" / "python"))
import milky_way_stack as mws  # noqa: E402


def main():
    idx, out, inputs = int(sys.argv[1]), Path(sys.argv[2]), [Path(a) for a in sys.argv[3:]]
    out.mkdir(parents=True, exist_ok=True)
    found, _ = mws.discover(inputs, [], mws.DEFAULT_EXPORT_SUFFIX, "auto")
    specs = [(str(p), "tiff" if p.suffix.lower() in mws.TIFF_EXTS else "raw") for _, p in found]
    with ProcessPoolExecutor(8) as ex:
        frames = [f for f, _, _ in ex.map(mws.load_frame, specs)]
    mws.fix_hot_pixels(frames)
    ref = len(frames) // 2
    assert idx != ref
    sky_ref = mws.auto_sky_mask(frames[ref])
    h, w = sky_ref.shape
    Gs = mws.ground_homographies(frames, ref, sky_ref, lambda s: None)
    sky_masks = [sky_ref if i == ref else
                 cv2.warpPerspective(sky_ref.astype(np.uint8), Gs[i], (w, h), flags=cv2.INTER_NEAREST,
                                     borderMode=cv2.BORDER_REPLICATE).astype(bool) for i in range(len(frames))]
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
            Hs[j] = mws.fit_homography(stars[i], stars[j], mws.translation_guess(stars[i], stars[j], (h, w)),
                                       tols=(30, 8, 3)) @ Hs[i]
            i = j
    H = mws.fit_homography(stars[ref], stars[idx], Hs[idx], tols=(6, 2.5))
    wp = mws.Warp(H, (h, w))
    a_, b_ = mws.match(stars[ref], stars[idx], H, 2.5)
    wp.fit_residual(a_, b_)

    # stage 7 for frame idx, exactly as main() does it (edge = 6)
    f = frames[idx]
    k = np.ones((13, 13), np.uint8)
    own_sky = cv2.erode(sky_masks[idx].astype(np.uint8), k).astype(np.float32)
    mx, my = wp.maps()
    sky_img = cv2.remap(f, mx, my, cv2.INTER_LANCZOS4, borderMode=cv2.BORDER_CONSTANT, borderValue=0).astype(np.float16)
    sky_w = (cv2.remap(own_sky, mx, my, cv2.INTER_LINEAR, borderMode=cv2.BORDER_CONSTANT, borderValue=0) > 0.999)
    gimg = cv2.warpPerspective(f, Gs[idx], (w, h), flags=cv2.INTER_LANCZOS4 | cv2.WARP_INVERSE_MAP,
                               borderMode=cv2.BORDER_CONSTANT).astype(np.float16)
    cov = cv2.warpPerspective(np.ones((h, w), np.float32), Gs[idx], (w, h),
                              flags=cv2.INTER_LINEAR | cv2.WARP_INVERSE_MAP, borderMode=cv2.BORDER_CONSTANT)
    f.astype(np.float32).tofile(out / "frame.f32")
    sky_masks[idx].astype(np.uint8).tofile(out / "skymask.u8")
    sky_img.tofile(out / "sky.f16")
    sky_w.astype(np.uint8).tofile(out / "sky_w.u8")
    gimg.tofile(out / "ground.f16")
    (cov > 0.999).astype(np.uint8).tofile(out / "ground_w.u8")
    with open(out / "params.txt", "w") as fp:
        fp.write(f"{w} {h}\n")
        for arr in (H, wp.cx, wp.cy, Gs[idx]):
            fp.write(" ".join(f"{v:.17g}" for v in np.ravel(arr)) + "\n")
    print(f"dumped frame {idx} ({w}x{h}) to {out}")


if __name__ == "__main__":
    main()
