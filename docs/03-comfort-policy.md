---
description: Comfort policy — anchor interpolation in log-temperature plus a write deadband, for quiet idle and a fast predictable ramp under load.
status: active
---

# Comfort policy: log-temperature curve + write deadband

## Problem

Measured on the test box (2026-11-26, linear policy, 1 Hz polling):

- **Idle oscillation**: at 26 °C the GPU jitters 26↔27 °C and the linear
  curve maps that to a 41↔42 % duty, writing a fan step every few seconds.
  Every duty write is an audible fan step (~37 rpm per point on this card,
  from the 41→50 % duty↔RPM measurement).
- **Shape**: `linear` spends its duty budget uniformly across the range.
  Just above idle — where silence matters most and temperature changes
  fastest — it is as coarse as at 70 °C, where a few extra percent is
  inaudible against the already-spinning fan.

## Design

### Policy `comfort`

Piecewise interpolation over the same `[[temp, duty], …]` anchors as
`ladder`/`linear`, but with a **logarithmic temperature axis**. Between
consecutive anchors `(t1, d1)`, `(t2, d2)` with `t1 < t < t2` (anchor temps
are > 0 after validation):

    d = d1 + (d2 - d1) * ln(t / t1) / ln(t2 / t1)

- Below the lowest anchor → `min_duty`; above the highest → `max_duty`
  (same boundary semantics as `linear`).
- Same anchor validation as the other policies (auto-sort by temp, reject
  empty lists, NaN, duty outside 0..=100, duplicate temps), plus: every
  anchor temp must be > 0 — `ln(t / t1)` is undefined for a 0 °C lower
  anchor, so such configs are rejected with a readable message.
- Worked example (anchors (40, 45), (80, 100)): 50 °C → 63 %, 60 °C →
  77 %, 70 °C → 89 % (linear would give 59 / 73 / 87 % — steepest rise
  just above the lower anchor, as intended).
- Shape consequence: the rise is steepest just above each lower anchor —
  a fast, predictable duty bump at load onset — and progressively gentler
  per degree at high temperature, where marginal noise is negligible and
  the `hard_limit` (spec 02) owns the top of the range.

### Deadband

Per-GPU config field `deadband` (integer points, default 2, ≥ 0):

- Actuator rule: skip the write when `|target − last_applied| < deadband`.
- Exception: forced duties from `hard_limit` / `stuck_fan` always write
  (safety overrides comfort). A release back below the forced duty
  follows the deadband like a normal write.
- Kills the measured 1-point idle oscillation (deadband 2 > 1-point
  jitter) while keeping responsiveness: any genuine policy step ≥ 2 points
  still applies within one poll.

### Config

`[[gpu]]` fields: `policy = "comfort"` (policy name) and `deadband`
(default 2). Everything else unchanged; hot reload picks both up.
`deploy/fanctl.toml` (and the box's `/etc/fanctl/fanctl.toml`, deployed
2026-11-26) ships `comfort` with the observation-derived anchors
`[[25, 41], [55, 45], [65, 55], [72, 65], [78, 80]]` (option B: native
vBIOS feel + margin, from the 2026-11-26 sweep), UUID match, `deadband = 2`.

## Verification (2026-11-26, test box, gated window)

- Unit tests: 5 for `comfort` (exact worked values, boundaries/clamping,
  monotonicity over the shipped anchors, log-above-linear midpoint,
  zero-temp anchor rejection) and 5 for the deadband (skip inside the
  band, apply outside, first write always applies, hard-limit bypass,
  forced release obeys the band). Gate green: 33 tests, 0 failures
  (commit 7f393df).
- **Idle criterion**: 734 telemetry samples over 12.3 min under the
  comfort config, temp jittering 27↔28 °C — **zero duty writes**, zero
  forced events; duty held 42 % while the comfort target wiggled
  41↔42 °C inside the 2-point deadband. (Criterion: ≥ 10 min idle,
  zero writes during the 1-point jitter.)
- **Load-step criterion**: moderate torch-matmul load (185 s), temp
  27 → 69 °C — duty ramped 41 → 61 % in lockstep with the curve
  (every sample within curve + 1.5 rounding tolerance, 0 violations;
  applied ≤ `max_duty` throughout). Decay 60 → 39 °C: duty followed the
  curve down, staying inside the deadband (e.g. applied 44 % vs target
  43 % at 42 °C — 1 point, no write).

## Decisions (2026-11-26, agreed with the user)

1. Default `deadband` = 2 points — large enough to eat the 1-point idle
   jitter, small enough that no real step is delayed by more than one poll.
2. `comfort` becomes the shipped default policy in `deploy/fanctl.toml`
   (replacing `linear`, which stays available).
3. Log axis base: `ln(t / t1)` — no extra config parameter, no singularity
   at the lower anchor.
4. Shipped anchors: option B, `[[25, 41], [55, 45], [65, 55], [72, 65],
   [78, 80]]` — the measured native vBIOS curve (flat 41 % to 52 °C,
   ~50–54 % steady at 72–75 °C) plus ~10 points of margin in the mid range.
