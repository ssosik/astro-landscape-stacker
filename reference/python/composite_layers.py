#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Recombine separately edited sky and ground layers with the stacker's mask.

DxO PhotoLab (and Lightroom) can't import a mask image, so instead of masking inside the editor:

  1. milky_way_stack.py ... --parts   writes  <name>-sky.tif, <name>-ground.tif, <name>-mask.png
  2. Edit <name>-sky.tif and <name>-ground.tif in PhotoLab as whole images (sky: noise,
     contrast and colour for the sky; ground: shadows, sharpening), and export each as a 16-bit TIFF.
     Do not crop, rotate, straighten or apply distortion corrections: the layers must stay
     pixel-aligned with the mask.
  3. composite_layers.py SKY_EDITED.tif GROUND_EDITED.tif MASK.png -o RESULT.tif

The mask is white = sky. A soft matte (grey values: partial sky at needle edges and canopy
gaps, as the stacker now writes by default) is used as-is; an old black/white mask is
feathered. The blend happens in linear light (each layer is decoded through
its ICC tone curve, or sRGB if it has none), so the edge carries no dark or bright fringe. The
result is encoded with the sky layer's profile, which is embedded. --feather sets extra edge
softness in px (default 1.5 for a black/white mask, 0 for a soft matte); --grow moves the edge into the sky (positive)
or into the ground (negative), in px.
"""
from __future__ import annotations

import argparse
import importlib.util
import sys
from pathlib import Path

import cv2
import numpy as np
import tifffile

# reuse the stacker's ICC handling (tone curve parsing, encoding, TIFF writing)
_spec = importlib.util.spec_from_file_location("mws", Path(__file__).with_name("milky_way_stack.py"))
mws = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(mws)


def _star_energy(img: np.ndarray, size: tuple[int, int]) -> np.ndarray:
    """Fine detail (mostly stars) per block: the sky layer has it only where the stack saw sky,
    and is smooth behind the trees, so this map has the shape of the mask."""
    g = img.mean(axis=2).astype(np.float32)
    hp = np.abs(g - cv2.GaussianBlur(g, (0, 0), 3))
    return cv2.resize(hp, size, interpolation=cv2.INTER_AREA)


def orient_mask(alpha: np.ndarray, sky: np.ndarray, forced: int | None) -> tuple[np.ndarray, int]:
    """Rotate the mask to match layers that were rotated in the editor. Returns (mask, degrees CCW).
    The direction is found by matching the mask against the sky layer's star map."""
    if forced is not None:
        return np.ascontiguousarray(np.rot90(alpha, forced // 90)), forced
    ks = [k for k in range(4) if np.rot90(alpha, k).shape == sky.shape[:2]]
    if not ks:   # not a rotation: the size check reports it
        return alpha, 0
    small = (max(sky.shape[1] // 16, 8), max(sky.shape[0] // 16, 8))
    e = _star_energy(sky, small).ravel()
    e = (e - e.mean()) / (e.std() + 1e-12)
    scores = {}
    for k in ks:
        m = cv2.resize(np.ascontiguousarray(np.rot90(alpha, k)), small, interpolation=cv2.INTER_AREA).ravel()
        scores[k] = float(np.mean(e * (m - m.mean()) / (m.std() + 1e-12)))
    best = max(scores, key=scores.get)
    others = [s for k, s in scores.items() if k != best]
    if best != 0 and (scores[best] < 0.2 or (others and scores[best] - max(others) < 0.1)):
        sys.exit("The layers look rotated relative to the mask, but the direction is unclear "
                 f"(match scores {', '.join(f'{k * 90}°: {s:.2f}' for k, s in scores.items())}). "
                 "Pass --mask-rotate 90 (counter-clockwise), 180 or 270 (clockwise).")
    return np.ascontiguousarray(np.rot90(alpha, best)), best * 90


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("sky", type=Path, help="edited sky layer (TIFF)")
    ap.add_argument("ground", type=Path, help="edited ground layer (TIFF)")
    ap.add_argument("mask", type=Path, help="mask image, white = sky (the stacker's -mask.png)")
    ap.add_argument("-o", "--output", type=Path, required=True)
    ap.add_argument("--feather", type=float, default=None,
                    help="edge softness, px (default 1.5 for a black/white mask, 0 for a soft matte)")
    ap.add_argument("--grow", type=int, default=0, help="move the edge into the sky (+) or ground (-), px")
    ap.add_argument("--mask-rotate", type=int, choices=(0, 90, 180, 270),
                    help="rotate the mask counter-clockwise by this many degrees to match layers rotated "
                         "in the editor (default: detected automatically)")
    ap.add_argument("--overwrite", action="store_true")
    a = ap.parse_args()

    if a.output.exists() and not a.overwrite:
        sys.exit(f"Refusing to overwrite {a.output} (use --overwrite)")
    sky, sky_icc, sky_kind = mws.load_tiff(str(a.sky))
    ground, _, ground_kind = mws.load_tiff(str(a.ground))
    m = cv2.imread(str(a.mask), cv2.IMREAD_UNCHANGED)
    if m is None:
        sys.exit(f"Cannot read mask {a.mask}")
    if m.ndim == 3:
        m = m[..., :3].mean(axis=2)
    alpha = m.astype(np.float32) / (65535.0 if m.dtype == np.uint16 else 255.0)
    soft = bool(np.mean((alpha > 0.02) & (alpha < 0.98)) > 0.0005)  # a matte, not black/white
    if not soft:
        alpha = (alpha > 0.5).astype(np.float32)
    feather = a.feather if a.feather is not None else (0.0 if soft else 1.5)
    if ground.shape != sky.shape:
        sys.exit(f"Sky and ground layers differ in size: sky {sky.shape[1]}x{sky.shape[0]}, "
                 f"ground {ground.shape[1]}x{ground.shape[0]} (rotate or crop both the same way)")
    alpha, rot = orient_mask(alpha, sky, a.mask_rotate)
    if rot:
        print(f"Layers are rotated relative to the mask: mask rotated {rot}° counter-clockwise to match")

    shapes = {"sky": sky.shape[:2], "ground": ground.shape[:2], "mask": alpha.shape}
    if len(set(shapes.values())) > 1:
        sys.exit("Layers and mask differ in size (was something cropped or distortion-corrected?): "
                 + ", ".join(f"{k} {v[1]}x{v[0]}" for k, v in shapes.items()))
    if a.grow:
        # +grow: the ground layer reaches further into the sky (sky shrinks); -grow: the reverse.
        # Grey-level erode/dilate, so a soft matte keeps its partial edges.
        k = np.ones((2 * abs(a.grow) + 1,) * 2, np.uint8)
        alpha = cv2.erode(alpha, k) if a.grow > 0 else cv2.dilate(alpha, k)
    if feather > 0:
        alpha = cv2.GaussianBlur(alpha, (0, 0), feather)
    out = sky * alpha[..., None] + ground * (1 - alpha[..., None])
    space = mws.OutSpace(False, sky_icc)
    mws.save_tiff(a.output, out, space)
    print(f"sky: {sky_kind}; ground: {ground_kind}; wrote {a.output} ({space.name})")


if __name__ == "__main__":
    main()
