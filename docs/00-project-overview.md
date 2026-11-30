# fanctl — overview

## Goal

Replace the Python NVML-GPU-CONTROL (a CLI ladder of temp→fan-speed pairs)
with a single static Rust binary: a `fanctl` daemon that polls GPU temperature
via NVML and applies fan duty according to a pluggable policy. Linux first.

## Architecture

```
poll loop (1 Hz) ──> Policy::target_duty(temp, now) ──> Actuator ──> NVML
                                   │                     (slew, deadband,
                                   └──> telemetry        throttle, last-applied)
```

- **NVML** is the only hardware interface: the `nvml-wrapper` crate dlopens
  `libnvidia-ml.so` at runtime. Fan-control APIs need driver ≥ 520 and
  root/admin for writes.
- **Policies** are pure `(temp, state, now) -> duty` functions: ladder
  (backward-compatible with the old `-sp` temp:speed pairs), piecewise linear,
  log/comfort, PI/PID. Unit-testable without hardware.
- **Actuator** enforces physical sanity: integer percent, skip no-op writes,
  write throttle, slew limit, hard-temperature interlock, stuck-fan detection
  (high duty + low readback RPM).
- **Config** (daemon phase): TOML, per-GPU profiles keyed by name/UUID,
  hot reload.
- **Fail-safe**: clean shutdown restores fan policy `Auto`.

## Testing strategy

- Unit: policy math and actuator helpers — pure functions, `cargo test`, no
  GPU needed.
- Integration: manual on a dedicated test card, user-gated. Read-only
  queries allowed anytime; fan writes and load only after go-ahead.
- Never run fan writes or load on a machine you do not control.

## Environment

- Build/dev: the developer's workstation, Rust via rustup.
- Test box: a dedicated 2080 Ti desktop (SSH access). The desktop owner
  is the gatekeeper for load tests.
