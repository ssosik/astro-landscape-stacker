#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Stack a batch of nightscape frames: star-aligned sky + separately aligned, crisp ground.

  1. Raws are developed identically (LibRaw, camera WB, linear, no auto-brightness).
     Hot pixels are found from the frames (still bright in every frame) and repaired.
  2. Sky / ground mask from the unaligned median: bright regions connected to the top of the
     frame are sky. Tree tops, ridgelines and a reflecting lake below the ridge stay ground.
     Or pass --mask (any image where white = sky, e.g. a Starry Landscape Stacker -mask.tif).
  3. Stars are detected in each frame's sky. Frames are matched to the reference (middle)
     frame by chaining neighbour-to-neighbour matches, then fitted directly with a homography
     plus a cubic polynomial residual (absorbs lens distortion at the frame edges).
  4. Sky: each frame is warped onto the reference sky. A pixel is used only where that frame
     itself saw sky there (its own trees and ridge are excluded, so silhouettes do not ghost
     into the sky near the horizon). Combined by a sigma-clipped mean (removes planes and
     satellites).
  5. Ground: registered separately by ECC on the horizon silhouettes (handles star trackers,
     half-rate tracking and small bumps; identity for a still tripod), then sigma-clipped mean.
  6. Composite with a narrow feather along the reference horizon.

Inputs: camera raws, or per-frame exports from a raw editor (16-bit TIFF, or linear DNG such as
DxO PhotoLab's "denoising and optical corrections only"), found automatically next to the raws
or in an exports/ subfolder. TIFFs are linearised through their ICC tone curve before stacking.

Output: 16-bit TIFF (sRGB-encoded from raws; from TIFF exports, encoded with and tagged by the
exports' own ICC profile; --linear for linear), plus sky-only and ground-only TIFFs (--parts)
and a stretched JPEG preview. Existing files are never overwritten without --overwrite.
"""
from __future__ import annotations

import argparse
import os
import sys
import time
import warnings
from concurrent.futures import ProcessPoolExecutor
from pathlib import Path

import cv2
import numpy as np
import rawpy
import tifffile
from scipy.spatial import cKDTree

RAW_EXTS = {".arw", ".cr2", ".cr3", ".nef", ".raf", ".orf", ".rw2", ".dng", ".pef", ".srw"}
TIFF_EXTS = {".tif", ".tiff"}
EXPORT_EXTS = TIFF_EXTS | {".dng"}
EXPORT_DIRS = ("exports", "export", "dxo", "DxO")
# default export names: <raw stem>.ext, <raw stem>_DxO.ext, <raw stem>_DxO-2.ext (PhotoLab's naming)
DEFAULT_EXPORT_SUFFIX = r"(_DxO(-\d+)?)?"


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", file=sys.stderr, flush=True)


# ------------------------------------------------------------------ input discovery
def _short_id(fid: str) -> str:
    """Last 3 digits of the frame number for compact logs (A7400472_corrected -> 472)."""
    import re
    d = re.findall(r"\d+", fid)
    return d[-1][-3:] if d else fid[-3:]


def discover(inputs: list[Path], export_dirs: list[Path], suffix_re: str, source: str):
    """Return (frames, kind) where frames is a list of (frame_id, path).

    A frame is a camera raw; its export is a TIFF/DNG named <raw stem><suffix> in the raw's
    folder or an exports/ subfolder (or --exports DIR). With source 'auto', exports are used
    when every frame has one, raws when none do; a partial set is an error (mixing rendered
    and raw frames would mismatch tone and geometry)."""
    import re
    raws: dict[str, Path] = {}
    explicit_exports: dict[str, Path] = {}
    folders: list[Path] = []
    for p in inputs:
        if p.is_dir():
            folders.append(p)
            for q in sorted(p.iterdir()):
                if q.is_file() and q.suffix.lower() in RAW_EXTS:
                    raws.setdefault(q.stem, q)
        elif p.suffix.lower() in TIFF_EXTS:
            explicit_exports[p.stem] = p
        else:
            raws[p.stem] = p
            folders.append(p.parent)
    if explicit_exports and not raws:  # TIFFs named directly: stack exactly those
        return sorted(explicit_exports.items()), "export"

    search = []
    for f in dict.fromkeys(folders):
        search.append(f)
        search += [f / d for d in EXPORT_DIRS if (f / d).is_dir()]
    search += export_dirs
    candidates = [q for d in dict.fromkeys(search) for q in d.iterdir()
                  if q.is_file() and q.suffix.lower() in EXPORT_EXTS and not q.name.startswith(".")]

    exports: dict[str, list[Path]] = {}
    for stem in raws:
        pat = re.compile(rf"^{re.escape(stem)}{suffix_re}$", re.IGNORECASE)
        for q in candidates:
            if q == raws[stem] or "mwstack" in q.stem.lower():
                continue
            if pat.match(q.stem):
                exports.setdefault(stem, []).append(q)
    # a .dng that is itself the frame's raw (camera DNG) is not an export of it
    for stem, lst in exports.items():
        exports[stem] = sorted((q for q in lst if q.resolve() != raws[stem].resolve()),
                               key=lambda q: q.stat().st_mtime, reverse=True)
    exports = {k: v for k, v in exports.items() if v}

    have = [s for s in raws if s in exports]
    missing = [s for s in raws if s not in exports]
    if source == "auto":
        if have and missing:
            sys.exit(f"Exports found for {len(have)} of {len(raws)} frames; missing: {', '.join(missing)}.\n"
                     "Export the rest, or choose --source raw (ignore exports) or --source export "
                     "(stack only frames that have one).")
        source = "export" if have else "raw"
    if source == "export":
        if missing:
            log(f"No export for {', '.join(missing)}: left out")
        frames = []
        for s in have:
            if len(exports[s]) > 1:
                log(f"  {s}: {len(exports[s])} exports, using newest {exports[s][0].name}")
            frames.append((s, exports[s][0]))
        return sorted(frames), "export"
    return sorted(raws.items()), "raw"


# ------------------------------------------------------------------ develop / load
def develop_raw(path: str) -> np.ndarray:
    """Camera raw, or a linear DNG export (DxO 'denoising and optical corrections only').
    Turned upright from the file's orientation tag: the sky detection relies on the sky being at
    the top, and a portrait frame stored sideways lets a bright lake reach the 'top' edge."""
    with rawpy.imread(path) as r:
        rgb = r.postprocess(gamma=(1, 1), no_auto_bright=True, output_bps=16, use_camera_wb=True,
                            fbdd_noise_reduction=rawpy.FBDDNoiseReductionMode.Off)
    return rgb.astype(np.float32) / 65535.0


def icc_trc(icc: bytes | None):
    """Tone curve (encoded -> linear) of an ICC RGB profile's red channel, or None."""
    if not icc or len(icc) < 132:
        return None
    n = int.from_bytes(icc[128:132], "big")
    tags = {}
    for k in range(n):
        o = 132 + 12 * k
        off = int.from_bytes(icc[o + 4:o + 8], "big")
        size = int.from_bytes(icc[o + 8:o + 12], "big")
        tags[icc[o:o + 4]] = icc[off:off + size]
    t = tags.get(b"rTRC") or tags.get(b"kTRC")
    if not t:
        return None
    if t[:4] == b"curv":
        cnt = int.from_bytes(t[8:12], "big")
        if cnt == 0:
            return lambda x: x
        if cnt == 1:
            g = int.from_bytes(t[12:14], "big") / 256.0
            return lambda x: np.power(x, g)
        tbl = np.frombuffer(t[12:12 + 2 * cnt], ">u2").astype(np.float64) / 65535.0
        xs = np.linspace(0, 1, cnt)
        return lambda x: np.interp(x, xs, tbl)
    if t[:4] == b"para":
        ft = int.from_bytes(t[8:10], "big")
        npar = {0: 1, 1: 3, 2: 4, 3: 5, 4: 7}.get(ft)
        if npar is None:
            return None
        p = [int.from_bytes(t[12 + 4 * i:16 + 4 * i], "big", signed=True) / 65536.0 for i in range(npar)]
        p += [0.0] * (7 - npar)
        g, a, b, c, d, e, f = p
        if ft == 0:
            return lambda x: np.power(x, g)
        if ft == 1:
            return lambda x: np.where(x >= -b / a, np.power(np.maximum(a * x + b, 0), g), 0)
        if ft == 2:
            return lambda x: np.where(x >= -b / a, np.power(np.maximum(a * x + b, 0), g) + c, c)
        if ft == 3:
            return lambda x: np.where(x >= d, np.power(np.maximum(a * x + b, 0), g), c * x)
        return lambda x: np.where(x >= d, np.power(np.maximum(a * x + b, 0), g) + e, c * x + f)
    return None


def srgb_decode(x):
    return np.where(x <= 0.04045, x / 12.92, np.power((x + 0.055) / 1.055, 2.4))


def load_tiff(path: str):
    """16-bit (or 8-bit / float) RGB TIFF -> linear float32, plus its ICC profile and curve name."""
    with tifffile.TiffFile(path) as tf:
        page = tf.pages[0]
        img = page.asarray()
        tag = page.tags.get(34675)
        icc = bytes(tag.value) if tag is not None else None
        ot = page.tags.get(274)
        orient = int(ot.value) if ot is not None else 1
    if img.ndim == 2:
        img = np.repeat(img[..., None], 3, axis=2)
    img = img[..., :3]
    # upright, as viewers show it (TIFF Orientation: 3 = 180°, 6 = turn 90° CW, 8 = turn 90° CCW)
    k = {3: 2, 6: -1, 8: 1}.get(orient, 0)
    if k:
        img = np.ascontiguousarray(np.rot90(img, k))
    if img.dtype.kind == "f":  # float TIFFs are linear by convention
        return img.astype(np.float32), icc, "linear (float)"
    maxv = float(np.iinfo(img.dtype).max)
    trc = icc_trc(icc)
    name = "ICC tone curve" if trc else "sRGB (no ICC profile)"
    lut = (trc or srgb_decode)(np.arange(int(maxv) + 1, dtype=np.float64) / maxv).astype(np.float32)
    return lut[img], icc, name + (", 8-bit: precision loss" if img.dtype == np.uint8 else "")


def load_frame(spec):
    path, kind = spec
    if kind == "tiff":
        return load_tiff(path)
    return develop_raw(path), None, "raw (LibRaw)"


def develop(path: str) -> np.ndarray:  # kept for callers expecting the old name
    return develop_raw(path)


def fix_hot_pixels(frames: list[np.ndarray], k: float = 8.0) -> int:
    """Pixels far above their 3x3 neighbourhood in every frame are sensor defects: replace them
    by the neighbourhood median in each frame. Stars move between frames, so they never qualify."""
    excess = None
    for f in frames:
        g = f.mean(axis=2)
        e = g - cv2.medianBlur(g, 3)
        excess = e if excess is None else np.minimum(excess, e)
    noise = 1.4826 * np.median(np.abs(excess - np.median(excess)))
    hot = excess > max(k * noise, 0.002)
    if hot.any():
        ys, xs = np.nonzero(hot)
        for f in frames:
            for c in range(3):
                med = cv2.medianBlur(np.ascontiguousarray(f[..., c]), 3)
                f[ys, xs, c] = med[ys, xs]
    return int(hot.sum())


# ------------------------------------------------------------------ mask
def auto_sky_mask(median_img: np.ndarray) -> np.ndarray:
    """Sky = bright (Otsu on log brightness, stars filtered out) and connected to the top edge."""
    h, w = median_img.shape[:2]
    s = 4
    g = cv2.resize(median_img.mean(axis=2), (w // s, h // s), interpolation=cv2.INTER_AREA)
    g = cv2.medianBlur(np.log(np.maximum(g, 1e-5)).astype(np.float32), 5)
    lo, hi = np.percentile(g, 0.5), np.percentile(g, 99.5)
    g8 = np.clip((g - lo) / (hi - lo) * 255, 0, 255).astype(np.uint8)
    _, bright = cv2.threshold(g8, 0, 1, cv2.THRESH_BINARY + cv2.THRESH_OTSU)
    bright = cv2.morphologyEx(bright, cv2.MORPH_OPEN, np.ones((3, 3), np.uint8))
    n, lab = cv2.connectedComponents(bright, connectivity=4)
    top = set(np.unique(lab[0, :])) - {0}
    sky = np.isin(lab, list(top)).astype(np.uint8)
    # fill small dark specks inside the sky (bright stars' dark rings, noise), keep real gaps
    inv = 1 - sky
    n2, lab2, stats, _ = cv2.connectedComponentsWithStats(inv, connectivity=4)
    for i in range(1, n2):
        if stats[i, cv2.CC_STAT_AREA] < 40 and stats[i, cv2.CC_STAT_TOP] + stats[i, cv2.CC_STAT_HEIGHT] < h // s:
            sky[lab2 == i] = 1
    # refine edge at full resolution: per-pixel threshold inside a band around the coarse edge
    sky_full = cv2.resize(sky, (w, h), interpolation=cv2.INTER_NEAREST)
    band = cv2.dilate(sky_full, np.ones((15, 15), np.uint8)) - cv2.erode(sky_full, np.ones((15, 15), np.uint8))
    gf = cv2.medianBlur(median_img.mean(axis=2), 5)
    thr_val = np.exp(lo + (hi - lo) * (_otsu_level(g8) / 255))
    refined = np.where(band > 0, (gf > thr_val).astype(np.uint8), sky_full)
    # keep only what is connected to the top
    n3, lab3 = cv2.connectedComponents(refined, connectivity=4)
    top3 = set(np.unique(lab3[0, :])) - {0}
    sky_mask = np.isin(lab3, list(top3))
    return refine_branches(median_img, sky_mask)


def _large_bright(bright: np.ndarray, max_area: float, merge_px: int = 24) -> np.ndarray:
    """Pixels of `bright` belonging to a large bright area (a lake, a lit foreground), even when it
    is broken into many small pieces (reflections broken up by ripples or shoreline rocks): pieces
    within `merge_px` of each other are grouped, and groups holding more than `max_area` bright
    pixels are returned. Canopy gaps are scattered and small, so they stay out."""
    b = bright.astype(np.uint8)
    h, w = b.shape
    s = 4
    bs = cv2.resize(b, (w // s, h // s), interpolation=cv2.INTER_AREA)
    r = max(merge_px // s, 1)
    merged = cv2.dilate((bs > 0).astype(np.uint8),
                        cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * r + 1, 2 * r + 1)))
    n, lab = cv2.connectedComponents(merged, connectivity=8)
    if n < 2:
        return np.zeros((h, w), bool)
    sizes = np.bincount(lab.ravel(), weights=bs.ravel().astype(np.float64), minlength=n) * s * s
    big = sizes > max_area
    big[0] = False
    labf = cv2.resize(lab.astype(np.int32).astype(np.float32), (w, h), interpolation=cv2.INTER_NEAREST).astype(np.int32)
    return big[labf] & bright.astype(bool)


def _water(level: np.ndarray, bg: np.ndarray, sky: np.ndarray, max_area: float,
           frac: float = 0.4, min_dist: float = 20) -> np.ndarray:
    """A lake (or other large bright area) below the skyline, including slivers right under the far
    shore. Water reflecting the sky is dimmer than the sky, so it is found at `frac` of the local sky
    level: groups well below the skyline (> min_dist px) that are large are water, and so is every
    moderately bright patch connected to them."""
    weak = (level > frac * bg) & ~sky
    dist = cv2.distanceTransform((~sky).astype(np.uint8), cv2.DIST_L2, 3)
    seed = _large_bright(weak & (dist > min_dist), max_area)
    if not seed.any():
        return seed
    n, lab = cv2.connectedComponents(weak.astype(np.uint8), connectivity=8)
    ids = np.unique(lab[seed])
    keep = np.zeros(n, bool)
    keep[ids[ids > 0]] = True
    return keep[lab]


def refine_branches(img: np.ndarray, sky: np.ndarray, ratio: float = 0.75, reach: float = 0.25,
                    hole_ratio: float = 0.82, hole_max_area: float = 0.003, hole_reach: float = 0.05) -> np.ndarray:
    """Thin branches and tree tops poking into the sky: pixels much darker than the local sky
    background (modelled from sky pixels only, so vignetting and glow gradients cancel) are ground."""
    h, w = sky.shape
    s = 8
    g = img.mean(axis=2)
    gs = cv2.resize(g, (w // s, h // s), interpolation=cv2.INTER_AREA)
    ms = cv2.resize(sky.astype(np.float32), (w // s, h // s), interpolation=cv2.INTER_AREA)
    ms = (ms > 0.99).astype(np.float32)
    gs = cv2.medianBlur(gs, 5)
    sig = max(w // s // 40, 3)
    num = cv2.GaussianBlur(gs * ms, (0, 0), sig)
    den = cv2.GaussianBlur(ms, (0, 0), sig)
    bg = num / np.maximum(den, 1e-4)
    # extend into the ground by repeated wider blurs where the estimate is unsupported
    for k in (3, 9, 27):
        num2 = cv2.GaussianBlur(gs * ms, (0, 0), sig * k)
        den2 = cv2.GaussianBlur(ms, (0, 0), sig * k)
        bg = np.where(den < 0.05, num2 / np.maximum(den2, 1e-6), bg)
        den = np.maximum(den, den2)
    bg = cv2.resize(bg.astype(np.float32), (w, h), interpolation=cv2.INTER_LINEAR)
    gf = cv2.medianBlur(g.astype(np.float32), 5)  # stars removed, branch edges kept
    dark = (gf < ratio * bg).astype(np.uint8)
    # only near the ground (trees reach up from it); dust lanes high in the Milky Way stay sky
    ground = (~sky).astype(np.uint8)
    r = int(reach * h)
    near = cv2.dilate(cv2.resize(ground, (w // s, h // s), interpolation=cv2.INTER_NEAREST),
                      cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * (r // s) + 1, 2 * (r // s) + 1)))
    dark &= cv2.resize(near, (w, h), interpolation=cv2.INTER_NEAREST)
    # drop isolated specks (noise, dark-nebula pixels)
    n, lab, stats, _ = cv2.connectedComponentsWithStats(dark, connectivity=8)
    small = stats[:, cv2.CC_STAT_AREA] < 40
    small[0] = False
    dark[small[lab]] = 0
    # sky seen through gaps in the canopy: enclosed by branches, so not connected to the top, but
    # as bright as the local sky. Kept small and close to the open sky, so a lake or a lit
    # foreground below the skyline stays ground.
    sky_now = sky & ~dark.astype(bool)
    bright = ((gf > hole_ratio * bg) & ~sky_now).astype(np.uint8)
    bright = cv2.morphologyEx(bright, cv2.MORPH_OPEN, np.ones((2, 2), np.uint8))
    n, lab, stats, _ = cv2.connectedComponentsWithStats(bright, connectivity=8)
    holes = np.zeros(h * w, bool).reshape(h, w)
    if n > 1:
        from scipy import ndimage
        dist = cv2.distanceTransform((~sky_now).astype(np.uint8), cv2.DIST_L2, 3)
        mind = ndimage.minimum(dist, lab, index=np.arange(1, n))
        area = stats[1:, cv2.CC_STAT_AREA]
        ok = np.zeros(n, bool)
        ok[1:] = (area >= 4) & (area <= hole_max_area * h * w) & (mind <= hole_reach * h)
        water = _large_bright(bright, hole_max_area * h * w) | \
            _water(gf, bg, sky_now, hole_max_area * h * w, min_dist=max(0.004 * h, 20))
        holes = ok[lab] & ~water
    dark = cv2.dilate(dark, np.ones((3, 3), np.uint8))  # catch the soft edges of twigs
    return (sky | holes) & ~dark.astype(bool)


def _local_level(g: np.ndarray, mask: np.ndarray, s: int = 8, sig_px: float | None = None) -> np.ndarray:
    """Smooth map of g's level, estimated only from pixels in mask and extended everywhere.
    sig_px: smoothing scale in full-resolution px (default about 1/40 of the width)."""
    h, w = g.shape
    gs = cv2.resize(g, (w // s, h // s), interpolation=cv2.INTER_AREA)
    ms = (cv2.resize(mask.astype(np.float32), (w // s, h // s), interpolation=cv2.INTER_AREA) > 0.99)
    ms = ms.astype(np.float32)
    gs = cv2.medianBlur(gs.astype(np.float32), 5)
    sig = max(w // s // 40, 3) if sig_px is None else max(sig_px / s, 1.0)
    return cv2.resize(_extend(gs, ms, sig).astype(np.float32), (w, h), interpolation=cv2.INTER_LINEAR)


def _extend(gs: np.ndarray, ms: np.ndarray, sig: float) -> np.ndarray:
    """Normalised smoothing of gs over mask ms, continued into unmasked areas at growing scales.
    Each coarser scale blends in smoothly where the finer one runs out of support, so the
    continuation has no visible steps (they showed through gaps in a tree after editing)."""
    num = cv2.GaussianBlur(gs * ms, (0, 0), sig)
    den = cv2.GaussianBlur(ms, (0, 0), sig)
    lv = num / np.maximum(den, 1e-6)
    for k in (3, 9, 27, 81):
        num2 = cv2.GaussianBlur(gs * ms, (0, 0), sig * k)
        den2 = cv2.GaussianBlur(ms, (0, 0), sig * k)
        t = np.clip(den / 0.1, 0.0, 1.0)
        t = t * t * (3 - 2 * t)
        lv = t * lv + (1 - t) * (num2 / np.maximum(den2, 1e-6))
        den = np.maximum(den, den2)
    return lv


def soft_matte(ground_img: np.ndarray, sky: np.ndarray, full_sky: float = 1.0, edge_px: int = 6,
               hole_reach: float = 0.08, hole_max_area: float = 0.003, reach: float = 0.25,
               crown_reach: float = 0.08) -> np.ndarray:
    """Per-pixel sky fraction (0..1) for compositing, from a luminance key on the ground-aligned stack.

    A silhouette against sky mixes linearly: pixel = a * sky + (1 - a) * tree. With the local sky
    level (measured on sky pixels) and the dark tree level (measured on the canopy just below the
    skyline), a = (g - tree) / (sky - tree); `full_sky` < 1 would count pixels above that
    fraction of the sky level as fully sky. The key is used only along the binary skyline
    (within `edge_px`), and in small bright gaps in the
    canopy close to the open sky. Elsewhere the binary mask decides, so a lake or a lit
    foreground below the skyline stays ground."""
    h, w = sky.shape
    g = ground_img.mean(axis=2).astype(np.float32)
    g = cv2.medianBlur(g, 3)
    sky_core = cv2.erode(sky.astype(np.uint8), np.ones((5, 5), np.uint8)).astype(bool)
    bg = _local_level(g, sky_core)
    dist_from_sky = cv2.distanceTransform((~sky).astype(np.uint8), cv2.DIST_L2, 3)
    canopy = (~sky) & (dist_from_sky > 4) & (dist_from_sky < 0.03 * h)
    tree = float(np.percentile(g[canopy], 30)) if canopy.any() else 0.0
    key = np.clip((g - tree) / np.maximum(full_sky * bg - tree, 1e-6), 0, 1)

    # Large bright areas below the skyline (a lake and its broken-up reflections, lit ground) are
    # ground, never sky: neither gaps nor keyed crown. Sky edits on them would blow them out.
    # Only pixels well below the skyline count: the thin strip of glow mixed into the treetops
    # runs along the whole skyline, and grouped as one it would look like a lake.
    water = _large_bright((key > 0.3) & (dist_from_sky > max(0.008 * h, 20)), hole_max_area * h * w) | \
        _water(g, bg, sky, hole_max_area * h * w, min_dist=max(0.008 * h, 20))
    water = cv2.dilate(water.astype(np.uint8), np.ones((9, 9), np.uint8)).astype(bool) & ~sky
    # Colour check: sky mixed into dark needles raises every channel by the same fraction of
    # the way to the sky colour; lit foliage (green) or a warm-lit trunk doesn't. Without
    # this, lit foliage reads as sky and the sky edit makes it glow through the tree.
    # The per-channel fraction is noisy (blue at night), hence the median filter, the median
    # over channels (a minimum would underestimate real edges, leaking sky glow into the ground
    # layer) and the slack.
    if canopy.any():
        ac = []
        for c in range(3):
            gc = cv2.medianBlur(np.ascontiguousarray(ground_img[..., c]).astype(np.float32), 5)
            bc = _local_level(gc, sky_core)
            tc = np.minimum(float(np.percentile(gc[canopy], 30)), 0.9 * bc)
            ac.append((gc - tc) / np.maximum(full_sky * bc - tc, 1e-6))
        key = np.minimum(key, np.clip(np.median(np.stack(ac), axis=0) + 0.1, 0, 1))
        del ac, gc, bc, tc
    # small bright gaps in the canopy near the open sky
    gap = ((key > 0.5) & ~sky & ~water).astype(np.uint8)
    n, lab, stats, _ = cv2.connectedComponentsWithStats(gap, connectivity=8)
    holes = np.zeros((h, w), bool)
    if n > 1:
        from scipy import ndimage
        mind = ndimage.minimum(dist_from_sky, lab, index=np.arange(1, n))
        area = stats[1:, cv2.CC_STAT_AREA]
        # A gap may also be far from the open sky (a big tree filling one side of the frame) if it
        # lies clearly above the skyline: water and lit ground are below it. The skyline height
        # is the typical (median over columns) lowest open-sky row.
        has = sky.any(axis=0)
        bottom = stats[1:, cv2.CC_STAT_TOP] + stats[1:, cv2.CC_STAT_HEIGHT]
        if has.sum() > 0.2 * w:
            sky_row = float(np.median((h - 1 - np.argmax(sky[::-1], axis=0))[has]))
            above = bottom < sky_row - 0.02 * h
        else:
            above = np.zeros(n - 1, bool)
        ok = np.zeros(n, bool)
        ok[1:] = (area >= 3) & (area <= hole_max_area * h * w) & ((mind <= hole_reach * h) | above)
        holes = ok[lab]
    region = (sky | holes).astype(np.uint8)
    k = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * edge_px + 1, 2 * edge_px + 1))
    band = cv2.dilate(region, k).astype(bool) & ~cv2.erode(region, k).astype(bool)
    alpha = region.astype(np.float32)
    alpha[band] = key[band]
    # Tree crowns near the skyline: sky glow through the needles (often smeared by a tracker's
    # motion during the exposure) is partial sky, not ground. Left as ground, a shadow lift on
    # the ground layer turns it into pale blotches. Large bright areas (water, lit ground)
    # are excluded.
    # A faint key (under ~0.1) on a crown is not glow through needles: it's a distant ridge in
    # haze or twilight, a little brighter than the darkest trees. Counted as a few % sky, the
    # ground layer there got flattened and tinted with sky colour; it fades out instead.
    crown = (~sky) & (dist_from_sky <= crown_reach * h) & ~water
    # likewise around every accepted gap: the sky seen through it is smeared over the needles
    # around it (tracker motion), further than the edge band reaches
    if holes.any():
        r = int(max(0.01 * h, 20))
        kr = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * r + 1, 2 * r + 1))
        crown |= cv2.dilate(holes.astype(np.uint8), kr).astype(bool) & ~sky & ~water
    kc = key[crown]
    alpha[crown] = np.maximum(alpha[crown], kc * np.clip((kc - 0.06) / 0.06, 0.0, 1.0))
    alpha[water] = 0.0
    # open sky well away from any ground stays fully sky (no keying of dark nebulae up there)
    d_to_ground = cv2.distanceTransform(sky.astype(np.uint8), cv2.DIST_L2, 3)
    alpha[d_to_ground > reach * h] = 1.0
    return cv2.GaussianBlur(alpha, (0, 0), 0.6)


def _fill(img: np.ndarray, valid: np.ndarray, s: int = 8, sig_px: float | None = None) -> np.ndarray:
    """Smooth per-channel continuation of img from the valid pixels into everything else."""
    return np.stack([_local_level(np.ascontiguousarray(img[..., c]), valid, s, sig_px) for c in range(3)],
                    axis=-1)


def _skyline_strip_fix(S, ground_img, count, alpha, sig_px: float = 3.0):
    """Even out the strip just above the skyline that only some frames saw.

    With a tracker the ground moves between star-aligned frames, so the sky right above the
    ridge comes from a shrinking subset of frames (those whose horizon sat lower). Sky glow is
    tied to the ground, so that subset sees the strip at a different height above its own
    horizon, and the strip comes out brighter or darker in steps that copy the ridge: a pale
    halo and ghost ridges once the sky is edited. The ground stack sees that sky with all its
    frames and in the right place. So where the frame count drops, the sky's smooth background
    is moved to match the ground stack's, carrying over the (sky - ground) offset from nearby
    fully covered sky; stars and fine detail stay from the sky stack."""
    full = float(count.max())
    if full < 2:
        return S
    open_sky = alpha > 0.98
    good = open_sky & (count >= full - 0.5)
    low = open_sky & ~good
    if low.sum() < 100 or good.sum() < 1000:
        return S
    # only the strip's neighbourhood matters: work on its bounding rows
    ys = np.nonzero(low.any(axis=1))[0]
    pad = 200
    r0, r1 = max(int(ys.min()) - pad, 0), min(int(ys.max()) + pad + 1, S.shape[0])
    s_, g_, ok, gd = S[r0:r1], ground_img[r0:r1], open_sky[r0:r1], good[r0:r1]
    # Where the correction applies: every pixel that isn't fully covered open sky, up to `reach`
    # px from open sky. That includes the partly transparent crown edge, whose sky comes from the
    # same few frames and would otherwise keep a bright rim; deep inside the trees nothing changes.
    reach = 40
    dist_in = cv2.distanceTransform((~ok).astype(np.uint8), cv2.DIST_L2, 3)  # px from open sky
    wl = cv2.GaussianBlur((~gd & (dist_in <= reach)).astype(np.float32), (0, 0), sig_px)
    wl = np.clip(wl * 2.0, 0.0, 1.0) * (dist_in <= reach)
    # (S - G) in open sky only (tree pixels would darken its edge), stars (sharp in S, trailed
    # in G) removed with a median filter. OpenCV's float median is limited to 5 px: filter at
    # half size (~10 px).
    hh, ww = s_.shape[:2]
    diff = (s_ - g_).astype(np.float32)
    diff = np.where(ok[..., None], diff, _fill(diff, ok, s=2, sig_px=8))
    d2 = cv2.resize(diff, (ww // 2, hh // 2), interpolation=cv2.INTER_AREA)
    d2 = np.stack([cv2.medianBlur(np.ascontiguousarray(d2[..., c]), 5) for c in range(3)], -1)
    diff = cv2.resize(d2, (ww, hh), interpolation=cv2.INTER_LINEAR)
    del d2
    # what the offset is locally (from open sky, carried into the edge) and what it should be
    # (carried from the fully covered sky, at a larger scale)
    lp = _fill(diff, ok, s=2, sig_px=2 * sig_px)
    target = _fill(diff, gd, s=2, sig_px=24)
    S = S.copy()
    S[r0:r1] = np.maximum(s_ + wl[..., None] * (target - lp), 0.0)
    return S


def decompose_layers(sky_img, ground_img, count, alpha, near_px: float = 0.08):
    """Split the scene into a sky layer and a ground layer that each contain only their subject,
    so that editing one (contrast, dehaze, shadow lift, sharpening) can't put halos, outlines or
    blotches on the other.

      sky layer:    stacked sky where known; behind trees and in unseen gaps, a continuation of
                    the local sky level, blended into the stacked sky over a few px (no seam).
      ground layer: the ground stack well inside solid ground; elsewhere (edges, canopy glow,
                    open sky) the local tree colour, built only from interior tree pixels with
                    bright specks (stars through needles, glints) capped, so nothing bright can
                    spread; blended into the real pixels over a few px (no outline).

    The matte comes from a luminance key between local sky and tree levels, so
    alpha*sky + (1-alpha)*ground closely reproduces the ground stack."""
    h, w = alpha.shape
    # --- sky layer
    known = (count > 0).astype(np.uint8)
    # Gaps in a tree far from the open sky aren't in the sky stack (count 0), but the ground
    # stack saw the sky through them: use that, not a level carried over from distant open
    # sky (often brighter twilight near the horizon, which made the gaps glow once edited).
    src = np.where(known[..., None] > 0, sky_img, ground_img)
    sky_fill = _fill(src, alpha > 0.98, s=4, sig_px=48)
    del src
    wk = cv2.GaussianBlur(cv2.erode(known, np.ones((5, 5), np.uint8)).astype(np.float32), (0, 0), 1.5)
    S = sky_fill + wk[..., None] * (sky_img - sky_fill)
    del sky_fill
    S = _skyline_strip_fix(S, ground_img, count, alpha)
    # --- ground layer
    core = cv2.erode((alpha < 0.02).astype(np.uint8), np.ones((5, 5), np.uint8)).astype(bool)
    near = cv2.distanceTransform((alpha < 0.5).astype(np.uint8), cv2.DIST_L2, 3) <= near_px * h
    ref = core & near
    if ref.sum() < 1000:
        ref = core
    cap = 3.0 * np.median(ground_img[ref], axis=0) if ref.any() else np.full(3, np.inf)
    ground_fill = _fill(np.minimum(ground_img, cap), core, s=4, sig_px=48)
    # In partly transparent pixels (needles, crown glow) the ground layer holds the real tree colour,
    # solved from the matting equation  I = a*S + (1-a)*F  ->  F = (I - a*S) / (1 - a). A smooth
    # fill there would show through as flat discs once the ground layer is edited (shadow lift,
    # clarity). Near a = 1 the solve is unstable and the pixel is nearly all sky anyway, so it
    # fades to the fill.
    # The sky subtracted is the ground stack's OWN sky level (it comes from other frames than the
    # sky stack, and near the horizon is often brighter with twilight glow); subtracting the sky
    # stack instead leaves a bright rim along the whole skyline that a shadow lift turns white.
    a3 = alpha[..., None]
    sky_g = _fill(ground_img, alpha > 0.98, s=4, sig_px=48)
    F_raw = np.clip((ground_img - a3 * sky_g) / np.maximum(1.0 - a3, 0.15), 0.0, None)
    del sky_g
    # Keep only the solved brightness, and never brighter than the nearby trees (an edge pixel
    # can't be lighter than the tree it belongs to, only noisier); take the hue from the local
    # tree colour, or small sky errors leave coloured fringes that a saturation edit amplifies.
    lum_f = F_raw.mean(axis=2, keepdims=True)
    lum_fill = np.maximum(ground_fill.mean(axis=2, keepdims=True), 1e-6)
    F = np.minimum(ground_fill * np.minimum(lum_f / lum_fill, 1.25), cap)
    # The raw solve is continuous in a (it is the pixel itself at a = 0, so pure ground and water
    # are untouched); the tree-colour step fades in over a = 0..0.05. A hard switch draws contour
    # lines around faintly keyed patches; keeping the raw pixel at small a leaves the sky glow
    # in it, a bright outline around every gap once the ground is lifted.
    t = np.clip(a3 / 0.05, 0.0, 1.0)
    F = F_raw + t * (F - F_raw)
    del F_raw
    wf = np.clip((0.85 - alpha) / 0.25, 0.0, 1.0)
    G = ground_fill + wf[..., None] * (F - ground_fill)
    return S.astype(np.float32), G.astype(np.float32)


def _otsu_level(g8):
    t, _ = cv2.threshold(g8, 0, 1, cv2.THRESH_BINARY + cv2.THRESH_OTSU)
    return t


def load_mask(path: Path, shape) -> np.ndarray:
    m = tifffile.imread(str(path)) if path.suffix.lower() in (".tif", ".tiff") else cv2.imread(str(path), cv2.IMREAD_UNCHANGED)
    if m.ndim == 3:
        m = m[..., 3] if m.shape[2] == 4 and m[..., 3].min() != m[..., 3].max() else m[..., :3].mean(axis=2)
    m = m.astype(np.float32)
    m = m / m.max()
    if m.shape != shape:
        m = cv2.resize(m, (shape[1], shape[0]), interpolation=cv2.INTER_LINEAR)
    return m > 0.5


# ------------------------------------------------------------------ stars
def detect_stars(img: np.ndarray, region: np.ndarray, n_max: int = 2500) -> np.ndarray:
    """(N, 3) array of x, y, flux for the brightest point sources inside `region`."""
    g = img.mean(axis=2)
    h, w = g.shape
    small = cv2.resize(g, (w // 16, h // 16), interpolation=cv2.INTER_AREA)
    bg = cv2.resize(cv2.medianBlur(small, 5), (w, h), interpolation=cv2.INTER_LINEAR)
    d = cv2.GaussianBlur(g - bg, (0, 0), 1.2)
    sig = 1.4826 * np.median(np.abs(d[region][::7]))
    peaks = (d > 5 * sig) & (d >= cv2.dilate(d, np.ones((7, 7), np.uint8))) & region
    ys, xs = np.nonzero(peaks)
    if len(xs) == 0:
        return np.zeros((0, 3), np.float32)
    flux = d[ys, xs]
    order = np.argsort(-flux)[: n_max * 2]
    ys, xs = ys[order], xs[order]
    out = []
    r = 3
    for x, y in zip(xs, ys):
        if x < r or y < r or x >= w - r or y >= h - r:
            continue
        p = np.maximum(d[y - r:y + r + 1, x - r:x + r + 1], 0)
        s = p.sum()
        if s <= 0:
            continue
        gy, gx = np.mgrid[-r:r + 1, -r:r + 1]
        out.append((x + (p * gx).sum() / s, y + (p * gy).sum() / s, s))
        if len(out) >= n_max:
            break
    return np.array(out, np.float32)


def apply_h(H, pts):
    p = np.c_[pts, np.ones(len(pts))] @ H.T
    return p[:, :2] / p[:, 2:3]


def match(src, dst, H0, tol):
    """Pairs (src_i, dst_j) whose predicted position H0(src) lies within tol px of a dst star."""
    pred = apply_h(H0, src[:, :2])
    dist, j = cKDTree(dst[:, :2]).query(pred, distance_upper_bound=tol)
    ok = np.isfinite(dist)
    return src[ok, :2], dst[j[ok], :2]


def translation_guess(a_stars, b_stars, shape):
    """Phase-correlate rendered star maps to get the initial shift a -> b."""
    h, w = shape
    s = 4
    def render(st):
        im = np.zeros((h // s, w // s), np.float32)
        xs = np.clip((st[:, 0] / s).astype(int), 0, w // s - 1)
        ys = np.clip((st[:, 1] / s).astype(int), 0, h // s - 1)
        np.add.at(im, (ys, xs), np.log1p(st[:, 2]))
        return cv2.GaussianBlur(im, (0, 0), 1.5)
    (dx, dy), _ = cv2.phaseCorrelate(render(a_stars), render(b_stars))
    return np.array([[1, 0, dx * s], [0, 1, dy * s], [0, 0, 1]], np.float64)


def fit_homography(src, dst, H0, tols=(25, 8, 3)):
    H = H0
    for tol in tols:
        a, b = match(src, dst, H, tol)
        if len(a) < 12:
            raise RuntimeError(f"only {len(a)} star matches at tol {tol}px")
        H, inl = cv2.findHomography(a, b, cv2.RANSAC, max(1.5, tol / 4))
    return H


class Warp:
    """ref -> frame mapping: homography + cubic polynomial residual."""

    def __init__(self, H, shape):
        self.H, self.h, self.w = H, *shape
        self.cx = np.zeros(10)
        self.cy = np.zeros(10)

    def _basis(self, x, y):
        u = x / self.w * 2 - 1
        v = y / self.h * 2 - 1
        return np.stack([np.ones_like(u), u, v, u * u, u * v, v * v, u ** 3, u * u * v, u * v * v, v ** 3], -1)

    def fit_residual(self, src, dst):
        pred = apply_h(self.H, src)
        B = self._basis(src[:, 0], src[:, 1])
        r = dst - pred
        keep = np.ones(len(src), bool)
        for _ in range(3):
            self.cx, *_ = np.linalg.lstsq(B[keep], r[keep, 0], rcond=None)
            self.cy, *_ = np.linalg.lstsq(B[keep], r[keep, 1], rcond=None)
            e = np.hypot(r[:, 0] - B @ self.cx, r[:, 1] - B @ self.cy)
            keep = e < max(3 * np.median(e[keep]) * 1.4826, 0.5)
        return float(np.sqrt(np.mean(e[keep] ** 2))), int(keep.sum())

    def maps(self):
        ys, xs = np.mgrid[0:self.h, 0:self.w].astype(np.float32)
        mx = np.empty((self.h, self.w), np.float32)
        my = np.empty((self.h, self.w), np.float32)
        step = 256
        H = self.H
        for y0 in range(0, self.h, step):
            x = xs[y0:y0 + step].ravel().astype(np.float64)
            y = ys[y0:y0 + step].ravel().astype(np.float64)
            den = H[2, 0] * x + H[2, 1] * y + H[2, 2]
            px = (H[0, 0] * x + H[0, 1] * y + H[0, 2]) / den
            py = (H[1, 0] * x + H[1, 1] * y + H[1, 2]) / den
            B = self._basis(x, y)
            mx[y0:y0 + step] = (px + B @ self.cx).reshape(-1, self.w)
            my[y0:y0 + step] = (py + B @ self.cy).reshape(-1, self.w)
        return mx, my


# ------------------------------------------------------------------ combine
def nan_median0(x: np.ndarray) -> np.ndarray:
    """Median over axis 0 ignoring NaNs (much faster than np.nanmedian for small N)."""
    xs = np.sort(x, axis=0)  # NaNs sort last
    k = (~np.isnan(xs)).sum(0)
    lo = np.clip((k - 1) // 2, 0, None)[None]
    hi = np.clip(k // 2, 0, x.shape[0] - 1)[None]
    m = 0.5 * (np.take_along_axis(xs, lo, 0)[0] + np.take_along_axis(xs, hi, 0)[0])
    return np.where(k > 0, m, np.nan)


def _norm_conv(val, wt, sigma):
    """Gaussian blur of val that only counts pixels where wt > 0 (normalised convolution)."""
    num = cv2.GaussianBlur(val * wt[..., None], (0, 0), sigma)
    den = cv2.GaussianBlur(wt, (0, 0), sigma)
    return num / np.maximum(den, 1e-6)[..., None], den


def level_match(sky_stack, sky_w, ref, scale_px, log_fn, s=4):
    """Bring every star-aligned frame's smooth sky background to a common, robust target.

    Twilight, airglow and light-pollution glow are fixed to the ground and the atmosphere, not
    to the stars, and they change over the sequence. After star alignment every frame carries
    a slightly different, shifted glow; near the horizon, where the set of contributing frames
    changes from pixel to pixel, that shows up as contour bands following the skyline.

    Target: the per-pixel median of all frames (the reference frame where fewer than 3 frames
    see sky), so a satellite, plane or meteor in any one frame - including the reference - can
    not leak into the target. Each frame's difference to it (star residuals clipped, median
    filtered so thin lines vanish, blurred at `scale_px`, extended outwards with wider scales)
    is added to that frame. Stars and Milky Way detail finer than the scale are untouched."""
    n, h, w = sky_w.shape
    hs, ws = h // s, w // s

    def down(img, wt):
        num = cv2.resize(img.astype(np.float32) * wt[..., None], (ws, hs), interpolation=cv2.INTER_AREA)
        den = cv2.resize(wt.astype(np.float32), (ws, hs), interpolation=cv2.INTER_AREA)
        return num / np.maximum(den, 1e-6)[..., None], (den > 0.999)

    Fs, Ws = [], []
    for i in range(n):
        F, W = down(sky_stack[i], sky_w[i].astype(np.float32))
        Fs.append(F)
        Ws.append(W)
    Fst = np.stack(Fs)
    Wst = np.stack(Ws)
    T = nan_median0(np.where(Wst[..., None], Fst, np.nan))
    cnt = Wst.sum(0)
    T = np.where((cnt >= 3)[..., None], T, np.where(Ws[ref][..., None], Fs[ref], np.nan))
    Tv = np.isfinite(T).all(axis=-1)
    T = np.nan_to_num(T)
    sig = scale_px / s
    Ds: dict[int, np.ndarray] = {}
    for i in range(n):
        both = (Ws[i] & Tv).astype(np.float32)
        if both.sum() < 100:
            continue
        diff = (T - Fs[i]) * both[..., None]
        mad = np.median(np.abs(diff[both > 0]), axis=0) * 1.4826 + 1e-6
        diff = np.clip(diff, -5 * mad, 5 * mad)  # stars and planes must not leak into the field
        diff = np.stack([cv2.medianBlur(np.ascontiguousarray(diff[..., c]), 5) for c in range(3)], -1)
        D, den = _norm_conv(diff, both, sig)
        for k in (4, 16, 64):  # extend into regions the frame shares little with the target
            D2, den2 = _norm_conv(diff, both, sig * k)
            weak = (den < 0.2)[..., None]
            D = np.where(weak, D2, D)
            den = np.maximum(den, den2)
        Ds[i] = D.astype(np.float32)
    # Zero-mean corrections: the frames are made consistent with each other, but the stacked
    # background stays the average of the frames (the median of faint, skewed sky is slightly low
    # and would shift its colour).
    if len(Ds) >= 2:
        wsum = np.zeros((hs, ws), np.float32)
        dsum = np.zeros((hs, ws, 3), np.float32)
        for i, D in Ds.items():
            wsum += Ws[i]
            dsum += D * Ws[i][..., None]
        dmean = dsum / np.maximum(wsum, 1)[..., None]
        for i in Ds:
            Ds[i] = Ds[i] - dmean
    for i, D in Ds.items():
        both = (Ws[i] & Tv)
        Dfull = cv2.resize(D, (w, h), interpolation=cv2.INTER_LINEAR)
        for y0 in range(0, h, 512):
            sl = slice(y0, y0 + 512)
            on = sky_w[i, sl] > 0
            blk = sky_stack[i, sl].astype(np.float32)
            blk[on] += Dfull[sl][on]
            sky_stack[i, sl] = blk
        rng = np.percentile(np.abs(D[both > 0]).max(axis=-1), 99)
        log_fn(f"  frame {i}: background differs by up to {rng * 1000:.2f} (x1e-3) from the median")


def find_streaks(cand: np.ndarray, min_len: int, max_width: float = 10.0) -> np.ndarray:
    """Keep only long, thin connected groups of rejected-bright pixels (satellite, plane and
    meteor trails); random noise outliers and star residuals are short or compact."""
    m = cv2.morphologyEx(cand.astype(np.uint8), cv2.MORPH_CLOSE, np.ones((3, 3), np.uint8))
    n, lab, stats, _ = cv2.connectedComponentsWithStats(m, connectivity=8)
    keep = np.zeros(n, bool)
    for j in range(1, n):
        bw, bh, area = stats[j, cv2.CC_STAT_WIDTH], stats[j, cv2.CC_STAT_HEIGHT], stats[j, cv2.CC_STAT_AREA]
        length = float(np.hypot(bw, bh))
        if length >= min_len and area / length <= max_width:
            keep[j] = True
    out = keep[lab]
    return cv2.dilate(out.astype(np.uint8), np.ones((5, 5), np.uint8)).astype(bool) if keep.any() else out


def clipped_mean(stack: np.ndarray, weight: np.ndarray | None, kappa: float, want_rejected: bool = False):
    """Per-pixel robust mean over axis 0. stack (N,H,W,3), weight (N,H,W) (0 = unusable) or None.
    Samples further than kappa * 1.4826 * MAD from the per-pixel median in ANY channel are
    rejected (a headlamp lighting a minority of frames, planes, satellites), then the rest
    are averaged. Falls back to a plain mean where fewer than 3 samples exist."""
    valid = np.ones(stack.shape[:3], bool) if weight is None else weight > 0
    x = np.where(valid[..., None], stack, np.nan)
    med = nan_median0(x)
    mad = nan_median0(np.abs(x - med)) * 1.4826
    # floor the scale with the noise expected from neighbouring pixels so flat areas do not over-clip
    with np.errstate(all="ignore"), warnings.catch_warnings():
        warnings.simplefilter("ignore", RuntimeWarning)  # all-NaN rows (no sky in this chunk)
        floor = np.nan_to_num(np.nanmedian(mad, axis=(0, 1), keepdims=True)[0], nan=1e-5)
    dev = np.abs(x - med) / np.maximum(mad, np.maximum(floor, 1e-5))
    keep = valid & ~np.any(dev > kappa, axis=3)
    cnt = valid.sum(0)
    keep |= valid & (cnt < 3)[None]
    kw = keep.astype(np.float32)[..., None]
    sw = kw.sum(0)
    out = (np.nan_to_num(x) * kw).sum(0) / np.maximum(sw, 1e-6)
    if want_rejected:  # rejected samples brighter than the median (trails, not dark outliers)
        bright = np.nan_to_num(x.mean(axis=3)) > med.mean(axis=2)[None]
        return out, sw[..., 0], valid & ~keep & bright
    return out, sw[..., 0]


# ------------------------------------------------------------------ ground registration
def ground_prep(img: np.ndarray, s: int) -> np.ndarray:
    h, w = img.shape[:2]
    g = cv2.resize(img.mean(axis=2), (w // s, h // s), interpolation=cv2.INTER_AREA)
    g = np.log(np.maximum(g, 1e-5)).astype(np.float32)
    g = cv2.medianBlur(g, 5)  # remove stars
    return cv2.GaussianBlur(g, (0, 0), 1.0)


def horizon_band(sky: np.ndarray, s: int, radius_frac: float = 0.06, ground_frac: float = 0.02) -> np.ndarray:
    """Pixels near the sky/ground boundary (silhouettes carry the alignment signal).
    Sized by the short side, so portrait and landscape frames behave alike. Shallow on the ground
    side: below a thin treeline there is often a lake, whose reflection of the sky stays still
    on a tracker while the ground moves, and would pull the fit away from the silhouette."""
    h, w = sky.shape
    m = cv2.resize(sky.astype(np.uint8), (w // s, h // s), interpolation=cv2.INTER_NEAREST)
    short = min(h, w)
    r = max(3, int(radius_frac * short / s))
    rg = max(3, int(ground_frac * short / s))
    k = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * r + 1, 2 * r + 1))
    kg = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (2 * rg + 1, 2 * rg + 1))
    band = cv2.dilate(m, kg) - cv2.erode(m, k)
    edge = max(2, int(0.01 * w / s))
    band[:edge] = band[-edge:] = 0
    band[:, :edge] = band[:, -edge:] = 0
    return band


def scale_h(H, s_from, s_to):
    """Express a homography estimated at 1/s_from scale at 1/s_to scale."""
    k = s_from / s_to
    S = np.diag([k, k, 1.0])
    return S @ H @ np.linalg.inv(S)


def ecc_align(ref_img, img, sky_ref, H0, scales=(8, 4, 2)):
    """ECC homography ref -> img on the horizon band (full-resolution coordinates)."""
    H = scale_h(H0, 1, scales[0])
    cc = 0.0
    for k, s in enumerate(scales):
        if k:
            H = scale_h(H, scales[k - 1], s)
        t = ground_prep(ref_img, s)
        m = ground_prep(img, s)
        band = horizon_band(sky_ref, s)
        crit = (cv2.TERM_CRITERIA_EPS | cv2.TERM_CRITERIA_COUNT, 100 if s > 2 else 40, 1e-6)
        if s >= 8:
            # coarse levels: affine only (shift, rotation, scale), which can't run off into
            # the wild perspective solutions a homography finds on weak silhouettes
            A = (H / H[2, 2])[:2].astype(np.float32)
            cc, A = cv2.findTransformECC(t, m, A, cv2.MOTION_AFFINE, crit, band, 5)
            H = np.vstack([A.astype(np.float64), [0.0, 0.0, 1.0]])
        else:
            Hf = H.astype(np.float32)
            cc, Hf = cv2.findTransformECC(t, m, Hf, cv2.MOTION_HOMOGRAPHY, crit, band, 5)
            H = Hf.astype(np.float64)
    return scale_h(H, scales[-1], 1), cc


def robust_ecc(ref_img, img, sky_ref, inits, predict=None, tol: float = 0.01):
    """ECC from several starting guesses (and a coarser 1/16 start). The ECC score alone can
    mislead on a weak silhouette (a wrong fit can score nearly as well), so among the fits that
    score within `tol` of the best, the one closest to `predict` (where a steadily drifting
    tracker should put the frame) wins. Returns (H, cc); cc is nan if all failed."""
    h, w = sky_ref.shape
    probe = np.array([[w / 2, h * 0.75], [w * 0.2, h * 0.75], [w * 0.8, h * 0.75]])
    fits = []
    for H0 in inits:
        for scales in ((8, 4, 2), (16, 8, 4, 2)):
            try:
                fits.append(ecc_align(ref_img, img, sky_ref, H0, scales))
            except cv2.error:
                pass
    if not fits:
        return inits[0].copy(), float("nan")
    top = max(cc for _, cc in fits)
    ok = [(H, cc) for H, cc in fits if cc >= top - tol]
    if predict is None or len(ok) == 1:
        return max(ok, key=lambda f: f[1])
    target = apply_h(predict, probe)
    return min(ok, key=lambda f: np.abs(apply_h(f[0], probe) - target).max())


def ground_homographies(frames, ref, sky_ref, log_fn):
    Gs = {ref: np.eye(3)}
    for direction in (1, -1):
        i = ref
        while 0 <= i + direction < len(frames):
            j = i + direction
            inits = [Gs[i]]
            k = i - direction
            predict = Gs[i]
            if k in Gs and k != i:   # a tracker drifts steadily: predict j from the last step
                predict = Gs[i] @ np.linalg.inv(Gs[k]) @ Gs[i]
                inits.append(predict)
            Gs[j], cc = robust_ecc(frames[ref], frames[j], sky_ref, inits, predict)
            if np.isnan(cc):
                Gs[j] = Gs[i].copy()
            h, w = sky_ref.shape
            c = apply_h(Gs[j], np.array([[w / 2, h * 0.75]]))[0] - [w / 2, h * 0.75]
            log_fn(f"  ground {j:2d}: shift {np.hypot(*c):5.1f}px  (ecc {cc:.3f})")
            i = j
    return Gs


# ------------------------------------------------------------------ output
def srgb_encode(x):
    x = np.clip(x, 0, 1)
    return np.where(x <= 0.0031308, 12.92 * x, 1.055 * np.power(x, 1 / 2.4) - 0.055)


class OutSpace:
    """How results are encoded: linear, sRGB, or the input TIFFs' own ICC tone curve (with the
    profile embedded, so editors read the colours exactly as the exports)."""

    def __init__(self, linear: bool, icc: bytes | None):
        self.icc = icc
        self.linear = linear
        trc = None if linear else icc_trc(icc)
        if linear:
            self.name = "linear"
        elif trc is not None:
            codes = np.linspace(0, 1, 65536)
            self._lut = np.maximum.accumulate(trc(codes))  # encoded -> linear, monotonic
            self._codes = codes
            self.name = "input ICC profile"
        else:
            self._lut = None
            self.name = "sRGB"

    def encode(self, x):
        x = np.clip(x, 0, 1)
        if self.linear:
            return x
        if self._lut is None:
            return srgb_encode(x)
        out = np.empty_like(x)
        for y0 in range(0, x.shape[0], 512):
            out[y0:y0 + 512] = np.interp(x[y0:y0 + 512], self._lut, self._codes)
        return out


def save_tiff(path, img, space: OutSpace):
    data = (np.clip(space.encode(img), 0, 1) * 65535 + 0.5).astype(np.uint16)
    kw = {"iccprofile": space.icc} if (space.icc and not space.linear) else {}
    tifffile.imwrite(str(path), data, photometric="rgb", compression="zlib", **kw)


def preview(path, img, width=2400):
    h, w = img.shape[:2]
    small = cv2.resize(img, (width, int(width * h / w)), interpolation=cv2.INTER_AREA)
    bg = np.percentile(small, 5, axis=(0, 1))
    x = np.maximum(small - bg * 0.9, 0)
    x = x / np.percentile(x, 99.8)
    x = np.arcsinh(x * 8) / np.arcsinh(8)
    cv2.imwrite(str(path), cv2.cvtColor((np.clip(x, 0, 1) * 255).astype(np.uint8), cv2.COLOR_RGB2BGR),
                [cv2.IMWRITE_JPEG_QUALITY, 90])


# ------------------------------------------------------------------ main
def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("inputs", nargs="+", type=Path,
                    help="batch folder(s), raw files, or TIFF exports to stack as-is")
    ap.add_argument("--source", choices=("auto", "raw", "export"), default="auto",
                    help="auto: use TIFF/DNG exports when every frame has one, else raws (default)")
    ap.add_argument("--exports", type=Path, action="append", default=[],
                    help="extra folder to look for exports in (exports/ next to the raws is automatic)")
    ap.add_argument("--export-suffix", default=DEFAULT_EXPORT_SUFFIX,
                    help=f"regex after the raw stem that marks an export (default {DEFAULT_EXPORT_SUFFIX!r})")
    ap.add_argument("-o", "--output", type=Path,
                    help="output TIFF (default: <folder>/<first>-mwstack.tif, -mwstack-export.tif from exports)")
    ap.add_argument("--overwrite", action="store_true", help="replace existing output files")
    ap.add_argument("--mask", type=Path, help="sky mask image (white = sky), e.g. SLS -mask.tif")
    ap.add_argument("--ref", help="reference frame (file name or stem); default: middle frame")
    ap.add_argument("--kappa", type=float, default=3.0, help="rejection threshold in robust sigmas (3.0)")
    ap.add_argument("--ground-tol", type=float, default=0.20,
                    help="use frames whose ground is at most this much brighter than the darkest (0.20);"
                         " raise to e.g. 10 to use every frame")
    ap.add_argument("--edge", type=int, default=6,
                    help="px a frame's own ground is grown before its sky is used (6)")
    ap.add_argument("--hard-mask", action="store_true",
                    help="composite with the binary sky mask (+ --feather) instead of the soft matte")
    ap.add_argument("--feather", type=float, default=1.5, help="edge feather with --hard-mask, px (1.5)")
    ap.add_argument("--keep-streaks", action="store_true",
                    help="keep satellite, plane and meteor trails (lighten them back in) instead of"
                         " removing them")
    ap.add_argument("--streak-min-len", type=int, default=150,
                    help="shortest trail kept by --keep-streaks, px (150)")
    ap.add_argument("--level-scale", type=float, default=32,
                    help="match each frame's sky background to the per-pixel median at this scale, px;"
                         " removes contour bands along the skyline (32; 0 = off)")
    ap.add_argument("--ground-frame", type=Path,
                    help="take the ground from this one frame instead of the stack (e.g. an untracked "
                         "exposure with a sharp horizon); it is aligned on the horizon to the reference "
                         "frame. Process it like the stacked frames (same DxO export settings)")
    ap.add_argument("--linear", action="store_true", help="write linear instead of tone-encoded TIFF")
    ap.add_argument("--parts", action="store_true", help="also write sky-only, ground-only and mask files")
    ap.add_argument("-j", "--jobs", type=int, default=min(8, os.cpu_count() or 4))
    a = ap.parse_args()

    found, source = discover(a.inputs, a.exports, a.export_suffix, a.source)
    if len(found) < 2:
        sys.exit("Need at least 2 frames.")
    ids = [fid for fid, _ in found]
    files = [p for _, p in found]
    specs = [(str(p), "tiff" if p.suffix.lower() in TIFF_EXTS else "raw") for p in files]
    base = a.inputs[0] if a.inputs[0].is_dir() else files[0].parent
    out = a.output or base / f"{ids[0]}-mwstack{'-export' if source == 'export' else ''}.tif"
    targets = [out, out.with_name(out.stem + "-preview.jpg")]
    if a.parts:
        targets += [out.with_name(out.stem + s) for s in ("-sky.tif", "-ground.tif", "-mask.png", "-skycount.png")]
    existing = [t for t in targets if t.exists()]
    if existing and not a.overwrite:
        sys.exit(f"Refusing to overwrite {', '.join(t.name for t in existing)} (use -o NEW.tif or --overwrite)")
    out.parent.mkdir(parents=True, exist_ok=True)  # before the long run, not at the end

    gf_spec = None
    if a.ground_frame:
        if not a.ground_frame.is_file():
            sys.exit(f"--ground-frame {a.ground_frame} not found")
        gf_spec = (str(a.ground_frame), "tiff" if a.ground_frame.suffix.lower() in TIFF_EXTS else "raw")
    log(f"Loading {len(files)} frames from {source}s: {files[0].name} .. {files[-1].name}")
    with ProcessPoolExecutor(a.jobs) as ex:
        loaded = list(ex.map(load_frame, specs + ([gf_spec] if gf_spec else [])))
    gframe = None
    if gf_spec:
        gframe, _, gkind = loaded.pop()
        log(f"  ground frame {a.ground_frame.name}: {gkind}")
        if gframe.shape != loaded[0][0].shape:
            sys.exit(f"--ground-frame is {gframe.shape[1]}x{gframe.shape[0]}, the stack frames are "
                     f"{loaded[0][0].shape[1]}x{loaded[0][0].shape[0]}: export it with the same settings")
    frames = [f for f, _, _ in loaded]
    kinds = sorted({k for _, _, k in loaded})
    log(f"  decoded as: {'; '.join(kinds)}")
    if len({f.shape for f in frames}) > 1:
        sys.exit("Frames differ in size: " + ", ".join(f"{fid} {f.shape[1]}x{f.shape[0]}"
                                                         for fid, f in zip(ids, frames)))
    iccs = {icc for _, icc, _ in loaded}
    if len(iccs) > 1:
        log("  warning: exports carry different ICC profiles; using the first one's for output")
    space = OutSpace(a.linear, loaded[0][1])
    del loaded
    shape = frames[0].shape[:2]
    h, w = shape
    log(f"  {w}x{h}; repaired {fix_hot_pixels(frames + ([gframe] if gframe is not None else []))} hot pixels; "
        f"output encoding: {space.name}")

    if a.ref:
        key = Path(a.ref).stem
        matches = [i for i, (fid, p) in enumerate(zip(ids, files)) if key in (fid, p.stem)]
        if not matches:
            sys.exit(f"--ref {a.ref} is not among the frames")
        ref = matches[0]
    else:
        ref = len(frames) // 2
    log(f"Reference frame: {files[ref].name}")

    sky_ref = load_mask(a.mask, shape) if a.mask else auto_sky_mask(frames[ref])
    log(f"Sky mask: {sky_ref.mean() * 100:.1f}% of reference frame"
        + (f" (from {a.mask.name}; it must match the reference frame)" if a.mask else " (auto)"))

    # ground: camera may move between frames (star tracker, half-rate tracking, bumps)
    log("Registering ground (horizon silhouettes)...")
    Gs = ground_homographies(frames, ref, sky_ref, log)
    if gframe is not None:
        # Start from no shift and from the end frame nearest in sequence (a tracker drifts steadily,
        # so a frame shot before or after the batch is offset like the end frames); keep the best fit.
        gname = a.ground_frame.stem
        near = 0 if gname < ids[0] else (len(frames) - 1 if gname > ids[-1] else ref)
        inits = [Gs[near], np.eye(3)]
        predict = Gs[near]
        step = 1 if near == len(frames) - 1 else -1
        if near != ref and near - step in Gs:   # extrapolate the drift one more frame
            predict = Gs[near] @ np.linalg.inv(Gs[near - step]) @ Gs[near]
            inits.insert(1, predict)
        Hg, cc = robust_ecc(frames[ref], gframe, sky_ref, inits, predict)
        if np.isnan(cc):
            sys.exit(f"Could not align the ground of {a.ground_frame.name} to {files[ref].name}")
        c = apply_h(Hg, np.array([[w / 2, h * 0.75]]))[0] - [w / 2, h * 0.75]
        log(f"  ground frame {a.ground_frame.name}: shift {np.hypot(*c):5.1f}px  (ecc {cc:.3f})"
            + ("  <- doubtful alignment, check the horizon" if cc < 0.9 else ""))
        gcov = cv2.warpPerspective(np.ones((h, w), np.float32), Hg, (w, h),
                                   flags=cv2.INTER_LINEAR | cv2.WARP_INVERSE_MAP, borderMode=cv2.BORDER_CONSTANT)
        gframe = cv2.warpPerspective(gframe, Hg, (w, h), flags=cv2.INTER_LANCZOS4 | cv2.WARP_INVERSE_MAP,
                                     borderMode=cv2.BORDER_CONSTANT)
    sky_masks = [sky_ref if i == ref else
                 cv2.warpPerspective(sky_ref.astype(np.uint8), Gs[i], (w, h), flags=cv2.INTER_NEAREST,
                                     borderMode=cv2.BORDER_REPLICATE).astype(bool)
                 for i in range(len(frames))]

    log("Detecting stars...")
    stars = []
    for i, f in enumerate(frames):
        region = cv2.erode(sky_masks[i].astype(np.uint8), np.ones((61, 61), np.uint8)).astype(bool)
        region[:40] = region[-40:] = False
        region[:, :40] = region[:, -40:] = False
        stars.append(detect_stars(f, region))
    log("  stars per frame: " + " ".join(str(len(s)) for s in stars))

    # sky: chain neighbour transforms (ref -> i), then refine directly
    Hs = {ref: np.eye(3)}
    for direction in (1, -1):
        i = ref
        while 0 <= i + direction < len(frames):
            j = i + direction
            H0 = translation_guess(stars[i], stars[j], shape)
            Hij = fit_homography(stars[i], stars[j], H0, tols=(30, 8, 3))
            Hs[j] = Hij @ Hs[i]
            i = j
    warps = {}
    for i in range(len(frames)):
        if i == ref:
            continue
        H = fit_homography(stars[ref], stars[i], Hs[i], tols=(6, 2.5))
        wp = Warp(H, shape)
        a_, b_ = match(stars[ref], stars[i], H, 2.5)
        rms, n = wp.fit_residual(a_, b_)
        warps[i] = wp
        shift = np.hypot(*(apply_h(H, np.array([[w / 2, h / 2]])) - [w / 2, h / 2])[0])
        log(f"  sky {files[i].name}: {n} stars, residual {rms:.2f}px, centre shift {shift:.0f}px")

    log("Warping sky and ground...")
    k = np.ones((2 * a.edge + 1, 2 * a.edge + 1), np.uint8)
    n = len(frames)
    sky_stack = np.empty((n, h, w, 3), np.float16)
    sky_w = np.empty((n, h, w), np.float16)
    ground_stack = np.empty((n, h, w, 3), np.float16)
    ground_w = np.empty((n, h, w), np.float16)
    ones = np.ones((h, w), np.float32)
    for i in range(n):
        f = frames[i]
        own_sky = cv2.erode(sky_masks[i].astype(np.uint8), k).astype(np.float32)
        if i == ref:
            sky_stack[i] = f
            sky_w[i] = own_sky
            ground_stack[i] = f
            ground_w[i] = 1
            continue
        mx, my = warps[i].maps()
        sky_stack[i] = cv2.remap(f, mx, my, cv2.INTER_LANCZOS4, borderMode=cv2.BORDER_CONSTANT, borderValue=0)
        wm = cv2.remap(own_sky, mx, my, cv2.INTER_LINEAR, borderMode=cv2.BORDER_CONSTANT, borderValue=0)
        sky_w[i] = (wm > 0.999).astype(np.float32)
        del mx, my
        flags = cv2.INTER_LANCZOS4 | cv2.WARP_INVERSE_MAP
        ground_stack[i] = cv2.warpPerspective(f, Gs[i], (w, h), flags=flags, borderMode=cv2.BORDER_CONSTANT)
        cov = cv2.warpPerspective(ones, Gs[i], (w, h), flags=cv2.INTER_LINEAR | cv2.WARP_INVERSE_MAP,
                                  borderMode=cv2.BORDER_CONSTANT)
        ground_w[i] = (cov > 0.999).astype(np.float32)
        frames[i] = None
    del frames
    sky = sky_ref

    # ground frames: lights (headlamps, cars) only add light, so keep the frames whose ground is
    # within --ground-tol of the darkest; a lit majority cannot be clipped away per pixel
    gmask = ~cv2.dilate(sky.astype(np.uint8), np.ones((25, 25), np.uint8)).astype(bool)
    sub = (slice(None, None, 4), slice(None, None, 4))
    gm = gmask[sub] & np.all(ground_w[(slice(None),) + sub] > 0, axis=0)
    levels = np.array([[np.mean(ground_stack[i][sub][gm][..., c].astype(np.float32)) for c in range(3)]
                       for i in range(n)])
    # twilight / moonlight change ground and sky together; a headlamp only brightens the ground.
    # So compare each frame's ground to its own sky (measured where every frame sees sky).
    sm = np.all(sky_w[(slice(None),) + sub] > 0, axis=0)
    if sm.sum() > 1000:
        sky_lv = np.array([[np.median(sky_stack[i][sub][sm][..., c].astype(np.float32)) for c in range(3)]
                           for i in range(n)])
        levels = levels / np.maximum(sky_lv, 1e-6)
    excess = (levels / levels.min(axis=0)).max(axis=1) - 1
    use_g = excess <= a.ground_tol
    if use_g.sum() < min(3, n):
        use_g[np.argsort(excess)[:min(3, n)]] = True
    log("Ground light excess: " + "  ".join(f"{_short_id(ids[i])}{'*' if use_g[i] else ''} {excess[i]*100:.0f}%"
                                          for i in range(n)) + "   (* = used for ground)")
    ground_w[~use_g] = 0

    if a.level_scale > 0:
        log(f"Matching sky backgrounds to the per-pixel median (scale {a.level_scale:g}px)...")
        level_match(sky_stack, sky_w, ref, a.level_scale, log)

    log("Combining sky and ground...")
    sky_img = np.empty((h, w, 3), np.float32)
    count = np.empty((h, w), np.float32)
    ground_img = np.empty((h, w, 3), np.float32)
    rejected = np.zeros((n, h, w), bool) if a.keep_streaks else None
    step = 128
    for y0 in range(0, h, step):
        sl = slice(y0, min(h, y0 + step))
        if a.keep_streaks:
            s_img, s_cnt, rejected[:, sl] = clipped_mean(sky_stack[:, sl].astype(np.float32), sky_w[:, sl],
                                                         a.kappa, want_rejected=True)
        else:
            s_img, s_cnt = clipped_mean(sky_stack[:, sl].astype(np.float32), sky_w[:, sl], a.kappa)
        # where no frame (other than none) saw sky, fall back to the reference frame
        s_img = np.where(s_cnt[..., None] > 0, s_img, sky_stack[ref, sl].astype(np.float32))
        sky_img[sl], count[sl] = s_img, s_cnt
        ground_img[sl], _ = clipped_mean(ground_stack[:, sl].astype(np.float32), ground_w[:, sl], a.kappa)
    if a.keep_streaks:
        log("Restoring satellite / plane / meteor trails (--keep-streaks)...")
        total = 0
        for i in range(n):
            tr = find_streaks(rejected[i], a.streak_min_len) & (sky_w[i] > 0)
            if tr.any():
                ys, xs = np.nonzero(tr)
                sky_img[ys, xs] = np.maximum(sky_img[ys, xs], sky_stack[i][ys, xs].astype(np.float32))
                total += 1
                log(f"  {ids[i]}: trail pixels {tr.sum()}")
        log(f"  trails restored from {total} frame(s)")
        del rejected
    del sky_stack, sky_w, ground_stack, ground_w
    if gframe is not None:
        # the single frame's ground replaces the stacked ground; the stack fills only the thin
        # border the frame doesn't cover after alignment
        ok = (gcov > 0.999)[..., None]
        gm_ = ~cv2.dilate(sky.astype(np.uint8), np.ones((25, 25), np.uint8)).astype(bool) & ok[..., 0]
        if gm_.sum() > 1000:
            ratio = np.median(gframe[gm_].mean(axis=1)) / max(np.median(ground_img[gm_].mean(axis=1)), 1e-9)
            log(f"  ground frame brightness vs the stacked ground: x{ratio:.2f} "
                f"({np.log2(max(ratio, 1e-9)):+.2f} EV); not adjusted")
        ground_img = np.where(ok, gframe, ground_img).astype(np.float32)
        del gframe, gcov
        log(f"Ground: taken from {a.ground_frame.name}")

    # background matching can leave tiny negative values at the mask edge; clip so the saved
    # layers (which can't hold negatives) recombine to exactly this result
    np.maximum(sky_img, 0, out=sky_img)
    np.maximum(ground_img, 0, out=ground_img)
    if a.hard_mask:
        alpha = sky.astype(np.float32)
        if a.feather > 0:
            alpha = cv2.GaussianBlur(alpha, (0, 0), a.feather)
    else:
        alpha = soft_matte(ground_img, sky)
        log(f"Soft matte: {np.mean((alpha > 0.02) & (alpha < 0.98)) * 100:.2f}% of pixels partly sky "
            f"(skyline edges, gaps in the canopy)")
        sky_img, ground_img = decompose_layers(sky_img, ground_img, count, alpha)
    result = sky_img * alpha[..., None] + ground_img * (1 - alpha[..., None])

    in_sky = sky & (count > 0)
    log(f"Sky frames per pixel: median {np.median(count[in_sky]):.0f}, "
        f"min near horizon {np.percentile(count[in_sky], 1):.0f} (of {len(files)})")

    save_tiff(out, result, space)
    preview(out.with_name(out.stem + "-preview.jpg"), result)
    if a.parts:
        save_tiff(out.with_name(out.stem + "-sky.tif"), sky_img, space)
        save_tiff(out.with_name(out.stem + "-ground.tif"), ground_img, space)
        # 16-bit grey: the sky fraction per pixel (white = sky), exactly what was used above
        cv2.imwrite(str(out.with_name(out.stem + "-mask.png")), (np.clip(alpha, 0, 1) * 65535 + 0.5).astype(np.uint16))
        cv2.imwrite(str(out.with_name(out.stem + "-skycount.png")),
                    (np.clip(count / len(files), 0, 1) * 255).astype(np.uint8))
    log(f"Wrote {out}")


if __name__ == "__main__":
    main()
