#!/usr/bin/env python3
"""Analyze the vBIOS observation log.

Input: obs_vbios.sh log — one line per second:
    <epoch> <temp_c> <duty_%> <rpm>

Output:
  1. Idle window stats (first 90 s).
  2. Per-1-deg-C bins across the whole sweep: median duty, median rpm,
     sample count — the native vBIOS duty↔temp↔rpm curve.
  3. A proposed anchor list (stable 1°C steps where duty is flat,
     taking the median of each distinct duty plateau).
"""

import statistics
import sys

bins = {}
rows = []

for line in open(sys.argv[1]):
    parts = line.split()
    if len(parts) < 4:
        continue
    epoch, temp, duty, rpm = (float(p) for p in parts[:4])
    rows.append((epoch, temp, duty, rpm))
    b = bins.setdefault(int(temp), [])
    b.append((duty, rpm))

if not rows:
    raise SystemExit("no rows")

t0 = rows[0][0]
print(f"samples: {len(rows)}  span: {rows[-1][0] - t0:.0f} s")
idle = [r for r in rows if r[0] - t0 < 90]
print(
    f"idle window ({len(idle)} s): temp {min(r[1] for r in idle):.0f}-"
    f"{max(r[1] for r in idle):.0f} C, "
    f"duty {min(r[2] for r in idle):.0f}-{max(r[2] for r in idle):.0f} %, "
    f"rpm {min(r[3] for r in idle):.0f}-{max(r[3] for r in idle):.0f}"
)
print(f"peak: temp {max(r[1] for r in rows):.0f} C, "
      f"duty {max(r[2] for r in rows):.0f} %, rpm {max(r[3] for r in rows):.0f}")

print("\n temp  duty_med  rpm_med  n")
curve = []
for temp in sorted(bins):
    ds = [d for d, _ in bins[temp]]
    rs = [r for _, r in bins[temp]]
    med_d = statistics.median(ds)
    med_r = statistics.median(rs)
    curve.append((temp, med_d, med_r, len(ds)))
    print(f" {temp:4.0f}  {med_d:6.0f} %  {med_r:6.0f}  {len(ds):4d}")

# Anchor proposal: walk the curve, start a new plateau when the median
# duty changes by >= 2 points from the last anchor.
print("\nproposed anchors (plateau medians, >= 2 pt apart):")
anchors = []
for temp, d, r, n in curve:
    if n < 3:
        continue
    if not anchors or d - anchors[-1][1] >= 2:
        anchors.append((temp, round(d)))
for t, d in anchors:
    print(f"  [{t}, {d}]")
