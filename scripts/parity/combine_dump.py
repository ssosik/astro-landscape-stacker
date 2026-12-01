#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["rawpy", "numpy", "opencv-python-headless", "tifffile", "scipy"]
# ///
"""Stages 8-10 parity on identical inputs. Runs the real reference `main()` on a batch and
hooks it (without changing it) to dump into OUT_DIR:

  at the start of stage 8 (the 25x25 dilation of the sky mask in main):
    sky_stack.f16, ground_stack.f16 (n x h x w x 3), sky_w.u8, ground_w.u8 (n x h x w),
    sky_ref.u8 (h x w), dims.txt (n h w)
  at stage 12 (soft_matte is called with the stacked ground):
    sky_img.f32, ground_img.f32 (h x w x 3), count.f32 (h x w)
  and the log (ground light excess, level matching) in log.txt.

`cargo run --release -p engine --example combine_debug -- OUT_DIR` reruns stages 8-10 from the
dumped stacks and compares.

    scripts/parity/combine_dump.py OUT_DIR frames-or-folder...
"""
import io
import sys
import tempfile
from contextlib import redirect_stderr
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "reference" / "python"))
import milky_way_stack as mws  # noqa: E402


class _Stop(Exception):
    pass


def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    orig_dilate, orig_matte = mws.cv2.dilate, mws.soft_matte
    state = {"dumped": False}

    def dilate(src, kernel, *a, **k):
        caller = sys._getframe(1)
        if not state["dumped"] and caller.f_code.co_name == "main" and np.shape(kernel) == (25, 25):
            L = caller.f_locals
            n, h, w = L["sky_w"].shape
            L["sky_stack"].tofile(out / "sky_stack.f16")
            L["ground_stack"].tofile(out / "ground_stack.f16")
            (L["sky_w"] > 0).astype(np.uint8).tofile(out / "sky_w.u8")
            (L["ground_w"] > 0).astype(np.uint8).tofile(out / "ground_w.u8")
            L["sky"].astype(np.uint8).tofile(out / "sky_ref.u8")
            (out / "dims.txt").write_text(f"{n} {h} {w} {L['ref']}\n")
            state["dumped"] = True
        return orig_dilate(src, kernel, *a, **k)

    def matte(ground_img, sky, *a, **k):
        L = sys._getframe(1).f_locals
        L["sky_img"].astype(np.float32).tofile(out / "sky_img.f32")
        ground_img.astype(np.float32).tofile(out / "ground_img.f32")
        L["count"].astype(np.float32).tofile(out / "count.f32")
        raise _Stop

    mws.cv2.dilate, mws.soft_matte = dilate, matte
    log = io.StringIO()
    with tempfile.TemporaryDirectory() as td:
        sys.argv = ["milky_way_stack", *sys.argv[2:], "-o", str(Path(td) / "out.tif"), "--overwrite"]
        try:
            with redirect_stderr(log):
                mws.main()
        except _Stop:
            pass
    (out / "log.txt").write_text(log.getvalue())
    print(log.getvalue())


if __name__ == "__main__":
    main()
