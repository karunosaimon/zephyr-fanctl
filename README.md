# fanctl

A GPU fan controller for Linux. A single Rust binary reads GPU temperature
through NVML (`libnvidia-ml.so`) and drives fan duty through a pluggable
control policy — a maintained replacement for
[NVML-GPU-CONTROL](https://github.com/HackTestes/NVML-GPU-CONTROL).

The long-running form is a **systemd service**: a 1 Hz daemon that follows a
temperature→duty policy, hands over to (and back from) vBIOS auto control
smoothly, logs everything to a JSONL telemetry file, and restores vBIOS auto
control of every fan it touched when it is stopped.

## Requirements

- Linux, x86_64, with the NVIDIA driver loaded (check with `nvidia-smi`)
- Driver **≥ 520** — the fan-control NVML APIs this uses
- **root** (or a user with NVML write permission) for any fan write
- To deploy as a service: systemd
- If installing a prebuilt binary on a machine you haven't built on: the
  binary is a gnu dynamic build and `dlopen`s `libnvidia-ml.so.1` at runtime,
  so the target needs **glibc ≥ 2.34** and the NVIDIA driver. Verify:
  `objdump -T fanctl | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1` must be
  ≤ your `ldd --version`.

## Installation

1. Build (or obtain a prebuilt release binary built from this source):
   ```sh
   cargo build --release        # → target/release/fanctl
   ```
2. Install the binary and the unit file:
   ```sh
   sudo install target/release/fanctl /usr/bin/fanctl
   sudo install deploy/fanctl.service /etc/systemd/system/fanctl.service
   ```
3. Install and edit the config:
   ```sh
   sudo mkdir -p /etc/fanctl
   sudo cp deploy/fanctl.toml /etc/fanctl/fanctl.toml
   ```
   In `/etc/fanctl/fanctl.toml` at minimum set the GPU match. Find your
   UUID with `nvidia-smi --query-gpu=uuid` and use
   `match = "uuid:GPU-…"` (exact; a `name:NVIDIA …` match also works).
   The shipped `deploy/fanctl.toml` is a complete, working config for a
   single-fan 2080 Ti (comfort policy, deadband 2).
4. Validate against the live hardware before starting:
   ```sh
   sudo fanctl check --config /etc/fanctl/fanctl.toml
   ```
   Checks config validity, that the GPU matches, and that fan writes are
   permitted — without changing anything.
5. Enable and start:
   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now fanctl
   ```
   The unit's `ExecStartPre` runs `fanctl check`, so a broken config fails
   the service **before** the control loop starts — the card stays on vBIOS
   auto in that state (safe).

## Commands

```
fanctl list                        # GPUs and their fans (read-only)
fanctl status --gpu <idx>          # temp, duty, rpm, clock state (read-only)
fanctl set --gpu <idx> --duty <0..=100> [--fan <n>|--all] [--dry-run]
fanctl auto --gpu <idx> [--fan <n>|--all] [--dry-run]
fanctl check --config <path>       # validate config + hardware, no changes
fanctl daemon --config <path>      # run the control loop (systemd)
```

- `set`/`auto` switch the card to **manual** fan control / back to vBIOS
  auto and require root. Use `--dry-run` to see what would happen.
- Fan selection: `--fan 0` by default; `--all` targets every fan. Some cards
  idle their extra fans by vBIOS, so `--all` may do less than it sounds.
- `set` is how you recover after an unclean shutdown (see Troubleshooting).

## Config reference (`/etc/fanctl/fanctl.toml`)

The shipped config:

```toml
poll_interval_ms = 1000
log_file = "/var/log/fanctl/fanctl.jsonl"
metrics_addr = ""            # e.g. "127.0.0.1:9187"; empty = off
hard_limit_c = 80

[[gpu]]
match = "uuid:GPU-<your-uuid>"  # nvidia-smi --query-gpu=uuid --format=csv
fan = 0
policy = "comfort"
points = [[25, 41], [55, 45], [65, 55], [72, 65], [78, 80]]
min_duty = 0
max_duty = 100
slew_limit = 10
deadband = 2
stuck_rpm_floor = 800
```

Unknown keys are rejected (typo protection).

**Global**

| key | default | meaning |
|---|---|---|
| `poll_interval_ms` | `1000` | poll period (minimum 250) |
| `log_file` | `/var/log/fanctl/fanctl.jsonl` | telemetry JSONL path |
| `metrics_addr` | `""` (off) | bind `host:port` for the `/metrics` endpoint |
| `hard_limit_c` | `80` | temperature that forces `max_duty`, overriding every policy |

**Per `[[gpu]]`**

| key | default | meaning |
|---|---|---|
| `match` | — (required) | `uuid:GPU-…` (preferred) or `name:NVIDIA …` |
| `fan` | `0` | fan index on the card |
| `policy` | `linear` | `ladder` \| `linear` \| `comfort` \| `pid` |
| `points` | — (required unless `pid`) | `[temp_c, duty]` anchors, ascending temp; duty 0–100. Ignored for `pid`. `comfort` needs all anchor temps > 0 (log axis) |
| `min_duty` | `0` | duty floor; for `pid` it is also the baseline the loop acts above |
| `max_duty` | `100` | duty ceiling; forced duty on hard limit / stuck fan |
| `slew_limit` | `10` | max duty points changed per 1 s step |
| `deadband` | `2` | ignore target changes smaller than this many points (kills duty oscillation; see "Handover") |
| `stuck_rpm_floor` | `800` | RPM below which, sustained, implies a stuck fan |
| `hard_limit_c` | (global) | optional per-GPU override of the global hard limit |
| `pid_setpoint_c` | `65.0` | `pid` only: target temperature (1–125) |
| `pid_kp` | `2.0` | `pid` only: proportional gain (≥ 0) |
| `pid_ki` | `0.05` | `pid` only: integral gain (≥ 0) |
| `pid_kd` | `0.0` | `pid` only: derivative gain (≥ 0, off by default); at least one gain must be non-zero |

## Control policies

- **`ladder`** — piecewise-constant: each temperature band pins a fixed duty.
- **`linear`** — straight-line interpolation between anchors.
- **`comfort`** — logarithmic interpolation between anchors:
  `d = d1 + (d2 − d1) · ln(t/t1) / ln(t2/t1)`. Rises steeply near the lower
  anchors and flattens as it climbs, so the fan stays quiet at mild
  temperatures and only ramps meaningfully near the hot end. The shipped
  config's anchors reproduce the measured native vBIOS curve of the 2080 Ti
  plus ~10 points of mid-range margin.
- **`pid`** — a control loop that drives the card *to a setpoint temperature*
  instead of following a curve: `duty = min_duty + clamp(Kp·e + Ki·I + Kd·De)`,
  with `e = temp − setpoint`, integration active only while the output is
  not pinned against a clamp (no windup), and no derivative kick on the
  first sample. It always acts *above* the `min_duty` baseline, so an idle
  card keeps its floor duty rather than dropping to 0.

Every policy runs through the same actuator layer:

- **Slew limit** — duty changes at most `slew_limit` points per step.
- **Throttle** — at least 1 s between writes to the fan; identical targets
  are never rewritten.
- **Deadband / handover** — a write is skipped unless the target differs
  from the last applied duty by more than `deadband` points. This is what
  makes takeover and release smooth: while the policy and vBIOS agree
  (within the deadband) the card effectively stays on vBIOS control, and the
  fan returns to vBIOS behavior as soon as the policy's duty converges back
  to it (release from a 78 % load to the 41 % idle floor measured at ~9 s).
- **Hard limit** — at `hard_limit_c` the duty is forced to `max_duty`
  regardless of policy (hardware-verified to fire at exactly the threshold).
- **Stuck fan** — if RPM stays below `stuck_rpm_floor` for 10 s while the
  applied duty is ≥ 30 %, the fan is considered stuck and `max_duty` is
  forced (event `stuck_fan`).

NVML applies fan writes **asynchronously**: the readback immediately after a
write is stale and RPM converges after ~1–3 s. Never judge a write from its
immediate readback.

## Telemetry and metrics

JSONL, one line per poll per GPU (plus global event lines with `"gpu": null`):

```json
{"t": 1795708749000, "gpu": 0, "temp_c": 26.0, "duty_target": 41, "duty_applied": 41, "rpm": 1502, "event": null}
```

- `t` — unix milliseconds; `duty_target` — post-slew target; `duty_applied`
  — last duty actually written.
- Per-GPU `event` values: `write`, `hard_limit`, `stuck_fan`, `perm_error`,
  `gpu_lost`.
- Global events: `start`, `config_reloaded`, `config_error`, `shutdown`.
- Rotation: over 10 MiB → `fanctl.jsonl.1` (single backup, overwritten).

With `metrics_addr` set, the daemon serves a Prometheus-style endpoint:
`fanctl_gpu_temp_c`, `fanctl_gpu_fan_duty_percent`, `fanctl_gpu_fan_rpm`,
`fanctl_write_errors_total`.

## Operation

- **Hot reload** — edit `/etc/fanctl/fanctl.toml` and save; the daemon
  re-reads it within the next poll (~1 s) and applies the whole config, no
  restart needed. A valid change logs `config_reloaded`. A parse or
  validation error is **rejected**: the last good config keeps running and a
  `config_error` with the reason is logged. Validate any edit first with
  `fanctl check --config /etc/fanctl/fanctl.toml`.
- **Journal** — `journalctl -u fanctl -f` shows `config reloaded`,
  `reload rejected: …` and similar daemon messages.
- **Lost GPUs** — a GPU that disappears mid-run is skipped (event `gpu_lost`)
  and the daemon keeps serving the others; one bad read never crashes the
  loop.

## Troubleshooting

| symptom | what to do |
|---|---|
| Fan still at a manual duty after a crash or `kill -9` | `sudo fanctl auto --gpu 0` restores vBIOS auto (reboot clears it too). On a clean `systemctl stop` the daemon already restored it. |
| Unit parked in `failed` after repeated start failures | `sudo systemctl reset-failed fanctl` then `systemctl start fanctl`. The card was on vBIOS auto the whole time. |
| `perm_error` events in telemetry | the daemon runs without fan-write permission — run it as root (the shipped unit does). |
| `config_error` events | the edited config was rejected; the daemon kept the last good one. Fix the file, re-validate with `fanctl check`. |
| `stuck_fan` events | the fan is not reaching the commanded RPM — a hardware problem, not a config one. |
| Service not starting on boot | check `systemctl status fanctl` and the journal; confirm the unit is `enabled` and `fanctl check` passes as root. |
| GPU reports P0 / elevated temp while "idle" with an active desktop session | usually normal: an active display session keeps the card at P0. With the screen off it drops to P8. |

## Safety model

- On **SIGTERM/SIGINT** the daemon restores vBIOS auto control on every fan
  it switched to manual, then exits 0.
- A crash or `kill -9` leaves the last manual duty in place — a documented,
  accepted limitation of NVML (same as the tool it replaces); a reboot or
  `fanctl auto` clears it.
- The hard limit always overrides the policy; stuck-fan and hard-limit
  duties bypass the deadband.
- Config errors never change fan behavior; they reject the new config.

## Further reading

- `docs/00-project-overview.md` — architecture and testing strategy
- `docs/01…04` — the four active specs (spike/CLI, daemon, comfort, PID),
  including the hardware verification records from the 2080 Ti test box
- `deploy/` — the shipped systemd unit and config
- `AGENTS.md`, `PROJECT.md` — contribution workflow and project state
