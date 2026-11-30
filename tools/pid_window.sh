#!/usr/bin/env bash
# Spec 04 hardware window (run on the test box, gated by the user).
# Phase A: moderate load 300 s -> PID should hold ~65 C setpoint.
# Phase B: release -> duty back to the 41 baseline within ~60 s.
# Phase C: hard_limit_c -> 60 (hot reload) + full load 150 s -> trigger
#          over PID; restore 80, verify clean release.
set -u
T0=$(date +%s)
log() { echo "[$(( $(date +%s) - T0 ))s] $*"; }

# 85 C guard: kills any load if the card ever gets close to the ceiling.
(
  while true; do
    T=$(nvidia-smi --query-gpu=temperature.gpu --format=csv,noheader,nounits | head -1 || true)
    if [ -n "${T:-}" ] && [ "$T" -ge 85 ]; then
      pkill -f '[l]oad_gpu.py' 2>/dev/null || true
      echo "[$(( $(date +%s) - T0 ))s] GUARD tripped at ${T}C"
      break
    fi
    sleep 2
  done
) &
GUARD=$!

# ---- Phase A: moderate load, 300 s ------------------------------------
log "phase A: moderate load (n 4096, sleep 0.007), 300 s"
nohup ~/venv/bin/python ~/load_gpu.py --n 4096 --sleep 0.007 > ~/pid_load_a.log 2>&1 &
LOAD=$!
sleep 300
kill "$LOAD" 2>/dev/null || true
log "phase A done; release observation 70 s"
sleep 70

# ---- Phase C: hard limit 60 under full load, 150 s --------------------
log "phase C: hard_limit_c 60 (hot reload), full load 150 s"
sudo sed -i 's/^hard_limit_c = 80/hard_limit_c = 60/' /etc/fanctl/fanctl.toml
sleep 3
nohup ~/venv/bin/python ~/load_gpu.py --n 8192 > ~/pid_load_b.log 2>&1 &
LOAD=$!
sleep 150
kill "$LOAD" 2>/dev/null || true
log "phase C done; restoring hard_limit_c 80, settling 60 s"
sudo sed -i 's/^hard_limit_c = 60/hard_limit_c = 80/' /etc/fanctl/fanctl.toml
sleep 60

kill "$GUARD" 2>/dev/null || true
log "window complete"
