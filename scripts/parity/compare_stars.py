#!/usr/bin/env python3
"""Compare two `stars` outputs (astro-stack vs scripts/parity/stars.py): for each frame, the
kept-star counts and residuals, and the largest distance between where the two complete sky
warps (homography + cubic residual) send a 17x17 grid over the upper 60% of the frame (the
sky) and over the whole frame.

    scripts/parity/compare_stars.py rust.txt python.txt WIDTH HEIGHT
"""
import sys


def load(p):
    out = {}
    for line in open(p):
        t = line.split()
        if len(t) > 3 and t[3] == "ref":
            out[int(t[0])] = None
        elif len(t) > 10 and t[1] == "stars":
            vals = [float(v) for v in t[10:]]
            out[int(t[0])] = (int(t[4]), float(t[6]), float(t[8]), vals)
    return out


def warp(vals, W, H, x, y):
    h, cx, cy = vals[:9], vals[9:19], vals[19:29]
    w = h[6] * x + h[7] * y + h[8]
    px, py = (h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w
    u, v = x / W * 2 - 1, y / H * 2 - 1
    b = [1, u, v, u * u, u * v, v * v, u ** 3, u * u * v, u * v * v, v ** 3]
    return px + sum(p * q for p, q in zip(b, cx)), py + sum(p * q for p, q in zip(b, cy))


a, b = load(sys.argv[1]), load(sys.argv[2])
W, H = float(sys.argv[3]), float(sys.argv[4])
worst = 0.0
print(" frame  kept a  kept b   rms a   rms b   max diff sky   max diff whole")
for j in sorted(a):
    if a[j] is None:
        continue
    def maxdiff(y1):
        m = 0.0
        for i in range(17):
            for k in range(17):
                x, y = W * i / 16, y1 * k / 16
                (xa, ya), (xb, yb) = warp(a[j][3], W, H, x, y), warp(b[j][3], W, H, x, y)
                m = max(m, ((xa - xb) ** 2 + (ya - yb) ** 2) ** 0.5)
        return m
    s, whole = maxdiff(0.6 * H), maxdiff(H)
    worst = max(worst, s)
    print(f"{j:6d} {a[j][0]:7d} {b[j][0]:7d}  {a[j][1]:6.4f}  {b[j][1]:6.4f}   {s:9.4f} px   {whole:9.4f} px")
print(f"worst sky difference: {worst:.4f} px")
