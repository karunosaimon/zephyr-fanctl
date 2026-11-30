# fanctl — state

Guidance and rules: `AGENTS.md`.

## Status

- Phase: **spec 04 active** (2026-11-26) — `pid` policy (stateful,
  P/I/D above the `min_duty` baseline, conditional-integration
  anti-windup) implemented and hardware-verified: steady state 66–68 °C
  at 78 % under moderate load (within +3 °C of the 65 °C setpoint,
  converged), release to baseline in 8.5 s with no windup, hard-limit
  trigger fires over PID at exactly 60 °C. Gate green: 46 unit tests +
  SIGTERM regression; spec-lint 4 specs. Specs 01/02/03/04 all active
  and hardware-verified; `comfort` remains the shipped default, `pid`
  opt-in (setpoint 65, Kp 2.0, Ki 0.05, Kd 0.0 defaults).
- **Spec 02 fully closed (2026-11-26 23:14):** reboot survival verified —
  unit started `fanctl` at boot, `ExecStartPre` check green, comfort
  handover with deadband (target 42 % held over vBIOS 43 % at 30 °C).
- Toolchain note: Rust 1.100's test harness no longer runs a single test on
  the process main thread, so the old whole-process `kill -TERM`
  regression was untestable; `tests/signal_test.rs` now `tgkill`s the
  (masked) test thread itself — the delivery path the daemon relies on.
- New: `fanctl daemon` + `fanctl check`; ladder/linear/comfort/pid
  policies; TOML config with hot reload; JSONL telemetry (+ optional
  /metrics); 80 °C hard limit; stuck-fan detection; vBIOS auto-restore on
  SIGTERM/SIGINT; `deploy/fanctl.service` + `deploy/fanctl.toml`; crate
  split into lib for integration tests.
- Verified on the test box (2026-11-26): daemon start + 1 Hz telemetry;
  no-op writes skipped; hot reload — idle anchor 41→55 % within one poll,
  `linear`→`ladder` switch gave exactly 50 % where linear computes 54 %
  (ladder semantics proven); broken configs → `config_error`, last good
  kept; SIGTERM (and `systemctl stop`) → vBIOS auto; `check` rc 0/1 semantics
  (root/non-root/bad config, live); non-root permission-stop (daemon stays
  up, honest `perm_error` telemetry); systemd installed, `ExecStartPre`
  blocked a broken config before the loop (card stayed on vBIOS auto,
  start-limit trip → `reset-failed` needed), healthy restart on the fixed
  binary. Bugs found + fixed on hardware: per-thread signal masks (block
  must precede NVML/metrics threads — regression test), telemetry claiming
  `write` on failed writes.
- Hard-limit hardware trigger verified in the 2026-11-26 full-load
  window (see box-state notes); stuck-fan trigger unit-verified only.
- Test box: the developer's dedicated 2080 Ti desktop (separate machine),
  Ubuntu 26.04, glibc 2.43, driver 595.91.07. Installed:
  `/usr/bin/fanctl`, `/etc/fanctl/fanctl.toml`,
  `/etc/systemd/system/fanctl.service` (enabled; telemetry
  `/var/log/fanctl/fanctl.jsonl`). Load generation via a local torch venv.
- **Live box state (2026-11-26 ~23:17): box rebooted by the user at
  ~23:15; service auto-started at boot (23:14:57), running the shipped
  spec-03 config** (comfort, anchors B, deadband 2, UUID match) on the
  spec-04 binary; telemetry healthy (30 °C, 43 % held over vBIOS 43 %,
  1592 rpm).
- vBIOS observation results (560 samples, `tools/vbios-obs.log`): native
  duty is flat 41 % from 34 to 52 °C, rises from ~53 °C (fan lags temp on
  way up), steady ~50–54 % at 72–75 °C, drops fast on cooling (41 % at
  59–65 °C — native hysteresis). Peak under sustained full load: 75 °C.
  → shipped anchors = option B (native + margin), decided 2026-11-26.
- Measured duty↔RPM points (fan 0): 41 % → 1502 rpm (idle vBIOS),
  50 % → 1839 rpm (manual), 54 % → 1997 rpm (manual, hot-reload test),
  100 % → 3598 rpm (hard-limit trigger window 2026-11-26).
- `hard_limit` trigger hardware-verified (2026-11-26): threshold 62 °C
  (80 °C physically unreachable — full-load ceiling 75 °C), fired at
  exactly 62.0 °C under full load, forced 100 %, temp pinned at threshold,
  clean release onto the comfort curve; 80 °C restored via hot reload.
  `stuck_fan` stays unit-verified only (needs a physically stuck fan).

## Next

- Nothing pending — all four specs are active and hardware-verified
  (reboot survival confirmed 2026-11-26 23:14).
- User-facing `README.md` added 2026-11-29 (install, commands, config
  reference, policies, telemetry, troubleshooting).
- Built and tested with Rust stable 1.100.0.
