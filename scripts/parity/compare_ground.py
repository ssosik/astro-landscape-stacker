#!/usr/bin/env python3
"""Compare two `ground` outputs (astro-stack vs scripts/parity/ground.py): for each frame, the
largest distance between where the two homographies send a 9x9 grid over the lower 3/5 of the
frame (the ground) and over the whole frame.

    scripts/parity/compare_ground.py rust.txt python.txt WIDTH HEIGHT
"""
import sys


def load(p):
    out = {}
    for line in open(p):
        parts = line.split()
        if len(parts) < 15 or parts[1] != "shift":
            continue
        out[int(parts[0])] = (float(parts[2]), parts[4], [float(v) for v in parts[6:15]])
    return out


def apply(h, x, y):
    w = h[6] * x + h[7] * y + h[8]
    return (h[0] * x + h[1] * y + h[2]) / w, (h[3] * x + h[4] * y + h[5]) / w


a, b = load(sys.argv[1]), load(sys.argv[2])
W, H = float(sys.argv[3]), float(sys.argv[4])
worst = 0.0
print(" frame  shift a  shift b   ecc a  ecc b   max diff ground   max diff whole")
for j in sorted(a):
    ha, hb = a[j][2], b[j][2]
    def maxdiff(y0):
        m = 0.0
        for i in range(9):
            for k in range(9):
                x, y = W * i / 8, y0 + (H - y0) * k / 8
                (xa, ya), (xb, yb) = apply(ha, x, y), apply(hb, x, y)
                m = max(m, ((xa - xb) ** 2 + (ya - yb) ** 2) ** 0.5)
        return m
    g, whole = maxdiff(0.4 * H), maxdiff(0.0)
    worst = max(worst, g)
    print(f"{j:6d} {a[j][0]:8.3f} {b[j][0]:8.3f}  {a[j][1]:>6} {b[j][1]:>6}   {g:10.4f} px   {whole:10.4f} px")
print(f"worst ground-region difference: {worst:.4f} px")
