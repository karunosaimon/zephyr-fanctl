---
description: fanctl CLI spike: NVML FFI from Rust with list/status/set/auto, verified on the 2080 Ti test box.
status: active
---

# Spike: NVML CLI

## Design (shipped)

`fanctl` is a single gnu dynamic binary (`src/main.rs`, pure helpers in
`src/util.rs`) that dlopens `libnvidia-ml.so` at run time via
`nvml-wrapper` 0.13.

- `fanctl list` — per GPU: index, name, UUID, GPU temp, per-fan duty % and
  RPM, fan policy.
- `fanctl status --gpu <idx>` — same details for one GPU.
- `fanctl set --gpu <idx> --duty <0..=100> [--fan <n>|--all] [--dry-run]` —
  applies the duty to the selected fans (their policy switches to manual
  implicitly) and prints readback RPMs.
- `fanctl auto --gpu <idx> [--fan <n>|--all] [--dry-run]` — restores vBIOS
  (default) fan control for the selected fans.
- Fan selection defaults to fan 0, mirroring vBIOS behavior on cards that
  idle extra fans (measured on the 2080 Ti: fan 1 stays at 0 %/0 rpm at
  26 °C idle); `--fan <n>` picks another index, `--all` targets every fan.
- Unprivileged `set`/`auto` fail with a readable permission message.
- The deployable is an `x86_64-unknown-linux-gnu` dynamic binary requiring
  glibc ≥ 2.34 (test box has 2.43).

## Alternatives considered

- **Hand-rolled FFI (dlopen + bindgen of nvml.h)**: more code for the same
  surface; `nvml-wrapper` 0.13 is maintained and covers the calls we need.
- **Static musl build**: preferred initially for portability, rejected after
  measurement — the musl static dynamic loader fails to load the glibc-linked
  `libnvidia-ml.so.1` (dlopen error: "Dynamic loading not supported"), while
  the gnu dynamic build loads it cleanly.
- **Go instead of Rust**: user chose Rust; no technical objection either way.

## Acceptance criteria (verified 2026-11-26 on the developer's 2080 Ti test desktop)

- The binary runs on the test box; `list` output matches `nvidia-smi`.
- `set --duty 50` (root via a scoped sudoers drop-in) switched fan 0 to
  manual and its RPM rose from 1502 to 1839 within 3 s. The readback taken
  immediately after the write is stale: the driver applies duty
  asynchronously.
- `auto` restored the vBIOS policy; fan 0 returned to its 41 %/1515 rpm
  curve.
- `--dry-run` changes nothing (readback identical before/after).
- Per-fan selection works: `--fan 9` fails cleanly ("fan 9 does not exist
  (this GPU has 2 fan(s))").

## Testing

- `cargo test`: duty clamping/rounding, no-op-write and slew helpers in
  `src/util.rs` (pure functions).
- Hardware criteria above were verified on the test desktop with owner
  go-ahead; fan writes never run on a machine the developer does not control.

## Open questions

Resolved: single GPU assumed for the spike. Multi-fan cards: `set`/`auto`
default to fan 0 (extra fans are often idled by the vBIOS, as observed on
the 2080 Ti); `--all` targets every fan. Per-GPU configuration arrives with
the daemon phase.
