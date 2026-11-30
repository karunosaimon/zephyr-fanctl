---
description: fanctl daemon — 1 Hz poll loop, ladder/linear policies, TOML config with hot reload, JSONL telemetry, fail-safe auto-restore, systemd deployment.
status: active
---

# Daemon: control loop, policies, config, telemetry

## Problem

The spike (spec 01) proves the NVML read/write path, but a human has to
re-run the CLI for every temperature change. The current tool (ladder via
CLI flags) has no persistent config, no telemetry, no fail-safe restore, and
no way to run smoother curves. The daemon is the substrate the policies
(02: ladder/linear, later 03: comfort, 04: PID) and all tuning work build on.

## Design

### Loop

`fanctl daemon --config <path>` (run by systemd):

1. Every poll (default 1000 ms, per config): for each configured GPU —
   read GPU temp and (own fan's) RPM, compute target duty via the GPU's
   policy, apply actuator rules, write duty to NVML if a write is due.
2. **Actuator rules** (pure, unit-tested, in `src/actuator.rs`):
   - each poll first advances the policy with the measured dt (stateful
     policies — spec 04; no-op for the stateless ones);
   - duty is integer percent, clamped to the GPU's `[min_duty, max_duty]`;
   - slew-limit: at most `slew_limit` points (default 10) per update, from
     last-applied;
   - write only if the resulting duty differs from last-applied by ≥ 1 and
     the last write was ≥ 1 s ago (NVML applies writes asynchronously —
     spec 01 measured stale readbacks);
     - **deadband**: |target − last-applied| < `deadband` points (default 2,
       spec 03) skips the write; forced hard-limit/stuck-fan duties always
       write, and a forced release obeys the deadband;
   - **hard limit**: temp ≥ `hard_limit_c` (default 80, user-configurable)
     forces `max_duty`, bypassing the policy; logged as event `hard_limit`;
   - **stuck fan**: duty ≥ 30 % but readback RPM < `stuck_rpm_floor`
     (default 800) for ≥ 10 s → force `max_duty`, event `stuck_fan`.
3. **Policy** (trait in `src/policy.rs`; ladder/linear/comfort are stateless
   `(temp) -> duty`, `pid` is stateful and is advanced each poll via the
   trait's default no-op `advance(dt, temp)` — spec 04):
   - `ladder` — step function over `[[temp, duty], …]` anchors: duty of the
     highest anchor with temp ≥ anchor temp; below the lowest anchor →
     `min_duty`. Direct port of the legacy `-sp` semantics.
   - `linear` — piecewise-linear interpolation over the same anchors; below
     the lowest anchor → `min_duty`, above the highest → `max_duty`.
   - `comfort` — log-temperature interpolation over the same anchors
     (spec 03); shipped default since spec 03.
   - `pid` — stateful closed-loop controller to a temperature setpoint
     (spec 04); no anchors (its `points` are optional/ignored).
   - Anchors are auto-sorted by temp; duplicate temps reject the config;
     `comfort` additionally requires all anchor temps > 0.
4. **GPU matching**: each `[[gpu]]` section matches by `uuid` (preferred) or
   `name`; unmatched GPUs are never touched. If a matched GPU becomes
   `GpuLost`, the daemon skips it (event logged) and keeps serving the
   others.
5. **Write-permission failure** (non-root): the daemon keeps running,
   continues read-only telemetry, backs off writes with a 30 s retry and
   one error event (not a crash loop).

### Config (TOML)

```toml
poll_interval_ms = 1000
log_file = "/var/log/fanctl/fanctl.jsonl"
metrics_addr = ""            # e.g. "127.0.0.1:9187"; empty = off
hard_limit_c = 80

[[gpu]]
match = "uuid:GPU-…"         # or "name:NVIDIA GeForce RTX 2080 Ti"
fan = 0
policy = "comfort"            # "ladder" | "linear" | "comfort"
points = [[25, 0], [40, 41], [55, 65], [70, 90], [80, 100]]
min_duty = 0
max_duty = 100
slew_limit = 10
stuck_rpm_floor = 800
```

- Hot reload: on file change (mtime poll each cycle) the config is
  re-parsed; a parse/validation error keeps the last good config and logs
  event `config_error`.
- Shipped box config (`deploy/fanctl.toml`, installed to
  `/etc/fanctl/fanctl.toml`): `comfort` policy (spec 03) with
  observation-derived anchors `[[25, 41], [55, 45], [65, 55], [72, 65],
  [78, 80]]` — the measured native vBIOS curve plus ~10 points of margin
  (option B, 2026-11-26), and `deadband = 2`.
- `fanctl check --config <path>` validates the config and hardware access
  (GPU match found, write permission) without starting the loop — the
  systemd `ExecStartPre` step.

### Telemetry

- JSONL, one line per poll per GPU:
  `{"t": <unix-ms>, "gpu": 0, "temp_c": 26.0, "duty_target": 41, "duty_applied": 41, "rpm": 1502, "event": null}`
  (`event` ∈ {null, `write`, `hard_limit`, `stuck_fan`, `config_error`,
  `perm_error`, `gpu_lost`}).
- Rotation: > 10 MiB → `fanctl.jsonl.1` (single backup, overwrite).
- Optional `/metrics` (std TcpListener thread, no framework) when
  `metrics_addr` is set: `fanctl_gpu_temp_c`, `fanctl_gpu_fan_duty_percent`,
  `fanctl_gpu_fan_rpm`, `fanctl_write_errors_total`.

### Fail-safe

- On SIGTERM/SIGINT: for every fan this instance switched to manual, call
  `set_default_fan_speed` (vBIOS auto), then exit 0.
- Crash/kill -9 leaves manual duty in place (same as the tool it replaces;
  reboot clears it) — documented, accepted limitation of NVML.
- systemd unit (`deploy/fanctl.service`): root, `Restart=always`,
  `ExecStartPre=fanctl check --config /etc/fanctl/fanctl.toml`,
  `ExecStart=/usr/bin/fanctl daemon --config /etc/fanctl/fanctl.toml`.
  Note (measured): a persistently failing `ExecStartPre` trips systemd's
  default start limit after a few rapid retries — the unit parks in
  `failed` and needs `systemctl reset-failed fanctl` before the next
  `start`. The card stays on vBIOS auto in that state (safe).

## Alternatives considered

- **Keep the CLI loop (spawn per run, like the old tool)**: no persistent
  state, no hot reload, restart jolts the fans; rejected in favor of one
  long-lived service.
- **tokio/async runtime**: the loop is a 1 Hz poll with blocking FFI; a std
  thread (or plain loop) is simpler and has no event-loop lifecycle to
  reason about. Revisit only if the metrics/web needs grow.
- **JSON config**: TOML is more readable for hand-edited ops config and
  hot-reload debugging; both would work, TOML wins on reviewability.
- **cgroups/nvml-persistenced-style wrapper process**: overkill; a single
  daemon with per-GPU profiles covers the machine.

## Acceptance criteria (verified 2026-11-26 on the developer's 2080 Ti test desktop)

- `fanctl daemon` with the `linear` config at idle: duty tracks the curve
  (41 % at 26 °C, 42 % at 27 °C), JSONL log at one line per second with
  correct fields; no-op writes skipped (first poll writes nothing).
- Hot reload, no restart: changing the idle anchor 41→55 applied within one
  poll (fan to 1997 rpm); switching the same config `linear`→`ladder`
  (anchor 25→50) gave exactly 50 % duty — ladder semantics, where linear
  would have computed 54 % — and reverted cleanly. A broken config
  (stray bracket, twice) produced `config_error` events with readable
  messages, kept the last good config, and never restarted the service.
- `kill -TERM` on the daemon: log shows "shutdown signal received —
  restoring vBIOS auto", `fanctl list` afterwards reports `auto (vBIOS)` on
  the controlled fan. Same result via `systemctl stop`. (Two early kills
  exposed a real bug — the signal block must precede NVML/metrics thread
  creation because signal masks are per-thread; fixed, regression-tested in
  `tests/signal_test.rs`.)
- `fanctl check` exits non-zero with a readable message on a bad config
  (live, both `/etc/fanctl` and `/tmp`) and on missing write permission
  (live, non-root: "FAIL write access: euid 1000"); unmatched GPU and bad
  anchor lists covered by unit tests of the same code paths.
- Stopped write permission (non-root instance while the root service ran):
  daemon stayed up, telemetry continued at 1 Hz, every poll line honestly
  reported `event: "perm_error"` ("the current user does not have
  permission to perform this operation"), detailed message line throttled
  to one per 30 s, no restarts. (First run exposed the telemetry bug where
  the main line claimed `"write"` on failed writes — fixed.)
- `hard_limit` hardware-verified (2026-11-26, gated full-load window):
  `hard_limit_c` was temporarily hot-reloaded to 62 °C (this card's
  measured full-load ceiling is 75 °C, so 80 °C is physically unreachable —
  the trigger logic was verified at a reachable threshold, then 80
  restored), and full load ramped the card from 27 °C. The trigger fired
  at exactly 62.0 °C: 140 `hard_limit` events, fan forced to 100 %
  (3598 rpm), temperature pinned at the threshold for the remainder of
  the load. On load removal: zero hard-limit events, duty eased back
  slew-limited (100 → 90 → 44) onto the comfort curve, settling at
  42 % at 33 °C.
- `stuck_fan` remains covered by unit tests on the pure actuator logic —
  hardware triggering would require a physically stuck fan (not
  reproducible on this box).
- systemd: installed to `/usr/bin/fanctl` + `/etc/fanctl/` +
  `/etc/systemd/system/`, `enable --now`, `ExecStartPre` green at boot.
  Broken config: `ExecStartPre` failed with the parse error before the loop
  started, the unit cycled in `activating (auto-restart)` (tripping the
  default start limit, parked in `failed`), the card stayed on vBIOS auto
  the whole time; after repair, `reset-failed` + `start` came up healthy
  on the first attempt. Reboot survival verified 2026-11-26 23:14
  (after a user reboot the unit started `fanctl` at boot with
  `ExecStartPre` green).

## Testing

- Unit (no GPU needed): ladder/linear math incl. edges (below/above anchors,
  duplicate temps, clamping); actuator slew/throttle/no-op/hard-limit/
  stuck-fan state machine; TOML parse + validation + hot-reload error
  handling; config round-trip with a fixture file.
- Integration: manual on the test desktop with owner go-ahead — linear/ladder
  behavior at idle, hot reload, SIGTERM restore, systemd boot. Load-gated
  window: `hard_limit` trigger verified (see above); `stuck_fan` is not
  hardware-verifiable on this box.

## Open questions

Resolved 2026-11-26 by the user:

- Default anchors: derived from vBIOS behavior, not ported from the old
  tool — see the shipped-config note above (idle-anchored, 100 % by
  75 °C, refined in a gated observation window).
- Hard limit: 80 °C default, user-configurable via `hard_limit_c`.
- Layout: `/etc/fanctl/fanctl.toml` + `/var/log/fanctl/` (root-service
  convention) — adopted.
- Metrics: kept in 02, off by default (`metrics_addr = ""`).
