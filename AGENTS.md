# fanctl

Rust NVML GPU fan controller: single binary, pluggable control policies
(ladder / linear / comfort / pid), replacing HackTestes/NVML-GPU-CONTROL.

## Session ritual

1. Read `PROJECT.md` (phase, last gate, Next).
2. Run the gate — must be green before changing anything.
3. Do the first item under *Next*.
4. Update `PROJECT.md` *Status*/*Next*, keep the gate green, commit (one-line message).

## Goal

`fanctl` daemon + CLI that polls GPU temperature via NVML (`libnvidia-ml.so`,
fan-control APIs require driver ≥ 520) and drives fan duty through a pluggable
policy (ladder / linear / comfort / pid). Linux-only for now.
Non-goals: Windows, web UI, multi-host management.

## Gate

    cargo build --release && cargo test --release && python3 docs/spec-lint.py

Exit 0 = green. Deployable artifact:

    cargo build --release

(gnu dynamic binary; dlopens the glibc-linked `libnvidia-ml.so.1` at run
time. Target machines need glibc ≥ 2.34 — verify `ldd --version` on first
deploy of a new machine.)

## Spec workflow

Specs live in `docs/` (rules in `docs/README.md`): spec before code, supersede
before changing what a spec covers.

## Definition of done

A feature is done when its spec's acceptance criteria pass and the gate is green.

## Binding rules

- **Never set fans or generate load on a machine you do not control.**
  Fan writes and load tests only on a dedicated test card, and only
  after explicit go-ahead. Read-only queries (`fanctl list`, `nvidia-smi`)
  are always allowed.
- Fan duty is integer percent and NVML applies it asynchronously — measured
  2026-11-26 on the 2080 Ti: the readback immediately after a write is
  stale, RPM converges after ~1–3 s. Keep last-applied state, skip no-op
  writes, throttle writes (≥ 1 s between writes), slew-limit duty changes
  (≤ 10 points per step in policy code), never judge a write from its
  immediate readback.
- Any session that switches a card to manual fan policy must restore `Auto`
  on clean shutdown (or via `fanctl auto`), or the card keeps a stale duty.
- Ship only gnu dynamic builds built here. NVML itself is glibc-linked, so a
  musl-static binary cannot dlopen it (verified). Before deploying to a new
  machine, check its glibc covers the binary's max GLIBC symbol
  (`objdump -T <bin> | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1`).

## File map

- `src/main.rs` — CLI dispatch, NVML read/write paths (spike commands)
- `src/policy.rs` — temp→duty curves (ladder/linear/comfort stateless, pid
  stateful), pure, unit-tested
- `src/actuator.rs` — actuator state machine (slew/throttle/no-op/deadband/
  hard limit/stuck-fan), pure, unit-tested
- `src/config.rs` — TOML config parse + validation, unit-tested
- `src/daemon.rs` — control loop, JSONL telemetry, /metrics, hot reload,
  fail-safe vBIOS restore, `check`
- `src/util.rs` — pure duty helpers (unit-tested)
- `README.md` — user-facing: install, commands, config reference, operation
- `deploy/` — systemd unit + example config
- `tools/` — box-side helpers: GPU load generator, vBIOS observation sweep,
  sweep-log analyzer (and captured sweep data), PID hardware window script
  + its telemetry
- `docs/` — spec layer; `docs/01-spike-nvml-cli.md`, `docs/02-daemon.md`,
  `docs/03-comfort-policy.md`, `docs/04-pid-policy.md`
