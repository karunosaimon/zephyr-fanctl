---
description: PID policy — closed-loop error-driven duty control with a baseline offset and anti-windup, for holding a temperature setpoint.
status: active
---

# PID policy: setpoint-regulated duty

## Problem

`ladder`/`linear`/`comfort` are open-loop: duty is a pure function of
temperature, hand-tuned per card. They can't *regulate* — under sustained
load the card sits wherever the curve and the load agree, and there is no
setpoint concept. A closed-loop PID controller with integral action holds
a setpoint and adapts to load automatically.

## Design

### Policy `pid` (stateful)

- The `Policy` trait gains a default no-op method
  `advance(&mut self, dt_ms: u64, temp_c: f64)`. The actuator calls it
  each poll with the measured dt between polls (`ActuatorState` gains
  `last_poll_ms`); `duty()` is then called exactly as today. Stateless
  policies (ladder/linear/comfort) keep the default no-op and are
  unaffected.
- Per-GPU control law, evaluated in `advance`:
  - `e = temp_c − setpoint_c` (positive = hotter than setpoint)
  - **Integral**: `I += e · dt`, with anti-windup — the integral is only
    updated while the unconstrained output sits inside the duty band
    (conditional integration), and is clamped so `Ki·I ≤ max_duty − min_duty`.
  - **Derivative**: `De = (e − e_prev) / dt`; `De = 0` on the first
    advance (no derivative kick).
  - **Output**: `u = min_duty + clamp(Kp·e + Ki·I + Kd·De, 0,
    max_duty − min_duty)` — the PID acts *above the `min_duty` baseline*,
    so an unloaded card holds the idle floor (41 % on this box) instead
    of the fan dropping to 0 % and whipping up at load onset.
- `duty()` returns the last computed `u`; before the first advance it
  returns `min_duty`.
- Hot reload replaces the policy object, resetting integral/derivative
  state (accepted: the controller re-converges from the baseline).
- Actuator rules are unchanged: slew, write throttle, deadband, and the
  `hard_limit` / `stuck_fan` overrides apply exactly as for stateless
  policies.

### Config

`[[gpu]]` gains optional fields (defaults chosen so `policy = "pid"` with
no other fields is a sane out-of-box controller):

- `pid_setpoint_c` — default 65
- `pid_kp` — default 2.0 (% duty per °C of error)
- `pid_ki` — default 0.05 (% duty per °C·s of accumulated error)
- `pid_kd` — default 0.0 (derivative on a 1 Hz temperature signal is
  noise-prone; off by default, available for tuning)

With `policy = "pid"`, `points` is **optional and ignored** (it stays
required and validated for ladder/linear/comfort); `min_duty` becomes
the baseline and the shipped config keeps `min_duty = 0` only under
comfort.

### Shipped config

`comfort` remains the shipped default (measured to match native vBIOS
behavior plus margin, zero tuning required). `pid` ships as an opt-in
policy in the same binary. (Open question 1 below.)

## Acceptance criteria

- Unit tests (pure, clock-parameterized): first advance produces no
  derivative kick and no integral; P-only response is linear in error;
  integral accumulates `e·dt` per poll and decays back when the error
  clears; sustained saturation clamps the integral (anti-windup) and the
  output unwinds to the baseline without overshoot below `min_duty`;
  output never leaves `[min_duty, max_duty]`; below-setpoint idle holds
  exactly `min_duty` with the integral pinned at its floor.
- Config: `pid` accepts configs without `points`; the other three
  policies still reject empty `points`; unknown gain fields reject.
- Gate green.
- Hardware (test box, gated load window): a load at which the card's
  equilibrium sits within ±5 °C of the setpoint holds steady-state temp
  within ±3 °C of the setpoint with duty settled in the mid band (no
  oscillation above the deadband); on load removal, duty returns to the
  baseline within ~60 s without windup overshoot; the `hard_limit`
  override still fires over the PID.

## Decisions (2026-11-26, agreed with the user)

1. `comfort` remains the shipped default in `deploy/fanctl.toml`; `pid`
   is opt-in in the same binary.
2. Defaults: setpoint 65 °C, Kp 2.0, Ki 0.05, Kd 0.0, baseline =
   `min_duty`.
3. `pid_kd` is exposed for tuning, off by default (1 Hz sampling).

## Verification (2026-11-26, test box, gated window)

- Unit: 8 new PID tests (no derivative kick, P linear in error, integral
  accumulate/decay, anti-windup no tail, integral clamp, below-setpoint
  baseline hold, in-band output, config validation), 4 config tests
  (pid without points, zero gains rejected, bad setpoint rejected,
  linear still requires points), 1 actuator integration test (stateful
  advance through `step` with slew). Gate green: 46 unit tests +
  SIGTERM regression.
- Hardware window (~10 min, telemetry in
  `tools/pid-window-telemetry.jsonl`): PID config (setpoint 65,
  min_duty 41, default gains), moderate load 300 s:
  - ramp 36 → 66 °C; steady state (last 90 s) **66–68 °C at 74–78 %
    duty** — within +3 °C of the 65 °C setpoint, duty mid-band,
    converged (0 writes in the final 30 s, 0 duty deltas > 2 in the
    final 89 s). The integral slowly creeps duty up while the temp
    sits just above the setpoint (8 writes in 90 s) — expected PI
    convergence.
  - release: duty 78 → ≤43 % **8.5 s** after load end (slew-limited),
    holding 42 % (baseline 41 ± deadband) — no windup overshoot.
  - hard-limit over PID: `hard_limit_c` hot-reloaded to 60 °C under
    full load: trigger at **exactly 60.0 °C**, 144 `hard_limit`
    events, forced 100 % (max 3554 rpm), temp pinned at 62–63 °C;
    after restore to 80: 0 hard-limit events, duty eased slew-limited
    back to the 41 % baseline (43 °C).
  - overall max temp 70 °C (ramp); the 85 °C guard never tripped.
  - Box restored to the shipped comfort config afterwards.
