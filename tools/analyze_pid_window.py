#!/usr/bin/env python3
"""Analyze fanctl.jsonl for the spec 04 PID hardware window.

Usage: python3 analyze_pid_window.py <fanctl.jsonl> <window_start_epoch_ms>

Window layout (epoch ms, W0 = window start):
  A:   W0        .. W0+300_000   moderate load
  rel: W0+300_000 .. W0+370_000  release observation
  C:   W0+373_000 .. W0+523_000  full load, hard_limit_c = 60
  end: W0+523_000 .. W0+583_000  restored to 80, settling
"""
import json
import sys

W0 = int(sys.argv[2])
A_END = W0 + 300_000
REL_END = W0 + 370_000
C_END = W0 + 523_000

rows = []
with open(sys.argv[1]) as f:
    for line in f:
        r = json.loads(line)
        if "temp_c" in r and r.get("gpu") == 0 and r.get("fan") == 0:
            rows.append(r)
rows.sort(key=lambda r: r["t"])
rows = [r for r in rows if r["t"] >= W0 - 2000]

def seg(a, b):
    return [r for r in rows if a <= r["t"] <= b]

def stats(name, s):
    if not s:
        print(f"{name}: no samples")
        return
    temps = [r["temp_c"] for r in s]
    duties = [r["duty_applied"] for r in s]
    writes = sum(1 for r in s if r["event"] == "write")
    hard = sum(1 for r in s if r["event"] == "hard_limit")
    print(
        f"{name}: n={len(s)} temp {min(temps):.1f}..{max(temps):.1f} C  "
        f"duty {min(duties)}..{max(duties)}  writes={writes} hard_limit={hard}  "
        f"last temp={temps[-1]:.1f} C duty={duties[-1]} rpm={s[-1]['rpm']}"
    )

stats("pre-window  ", seg(W0 - 2000, W0 + 5000))
stats("A early     ", seg(W0, W0 + 60_000))
stats("A steady    ", seg(A_END - 90_000, A_END))          # last 90 s of load
stats("A last 30 s ", seg(A_END - 30_000, A_END))
stats("release     ", seg(A_END, REL_END))
stats("C load      ", seg(REL_END, C_END))
stats("C plateau   ", seg(C_END - 90_000, C_END))          # last 90 s of C
stats("post-window ", seg(C_END, W0 + 583_000))

# Phase C hard-limit details
c = seg(REL_END, C_END)
first_hard = next((r for r in c if r["event"] == "hard_limit"), None)
last_hard = None
for r in c:
    if r["event"] == "hard_limit":
        last_hard = r
if first_hard:
    print(
        f"hard_limit: first at t={first_hard['t'] - W0} ms "
        f"temp={first_hard['temp_c']:.1f} C duty={first_hard['duty_applied']} | "
        f"last at t={last_hard['t'] - W0} ms"
    )
else:
    print("hard_limit: never fired in phase C")
if c:
    sat = [r for r in c if r["duty_applied"] == 100]
    if sat:
        print(f"100 % duty: {len(sat)} samples, max rpm {max(r['rpm'] for r in sat)}")

# Release after phase C: any hard_limit after restore?
post = seg(C_END, W0 + 583_000)
ph = [r for r in post if r["event"] == "hard_limit"]
print(f"post-window hard_limit events: {len(ph)}")

# Time from load end to duty <= 43 (release criterion ~60 s)
rel = seg(A_END, REL_END)
t43 = next((r for r in rel if r["duty_applied"] <= 43), None)
print(
    "release to <=43 %: "
    + (f"at t={t43['t'] - A_END} ms after load end" if t43 else "NOT reached in window")
)

# Oscillation check in A steady: consecutive duty deltas > 2
a_steady = seg(A_END - 90_000, A_END)
deltas = [
    abs(b["duty_applied"] - a["duty_applied"])
    for a, b in zip(a_steady, a_steady[1:])
]
print(f"A steady duty deltas >2: {sum(1 for d in deltas if d > 2)} / {len(deltas)}")
print(f"overall max temp: {max(r['temp_c'] for r in rows):.1f} C")
