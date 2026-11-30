#!/bin/bash
# vBIOS observation: card on vBIOS auto policy, load sweep
# idle -> moderate -> full -> decay, sampling (temp, duty, rpm) at 1 Hz.
# Log format: <epoch> <temp_c> <duty_%> <rpm>
# Guard: if temp >= 88 C, stop the load early and go straight to decay.
LOG="$HOME/vbios-obs.log"
: > "$LOG"

MOD_PID=""
FULL_PID=""

stop_load() {
    if [ -n "$MOD_PID" ]; then kill "$MOD_PID" 2>/dev/null; fi
    if [ -n "$FULL_PID" ]; then kill "$FULL_PID" 2>/dev/null; fi
    MOD_PID=""; FULL_PID=""
}

tick() {
    local out t d rpm
    out=$(~/fanctl list 2>/dev/null)
    t=$(echo "$out" | awk '/gpu temp/{print $4; exit}')
    d=$(echo "$out" | awk '/fan 0/{print $4; exit}')
    rpm=$(echo "$out" | awk '/fan 0/{print $5; exit}')
    d=${d%\%}
    echo "$(date +%s) $t $d $rpm" >> "$LOG"
    if [ -n "$t" ] && [ "$t" -ge 88 ] 2>/dev/null; then
        echo "guard: temp $t C >= 88 — stopping load"
        stop_load
        return 1
    fi
    return 0
}

# Phase 1: idle baseline (60 s)
for i in $(seq 60); do tick; sleep 1; done

# Phase 2: moderate load (200 s incl. ramp)
PY="$HOME/venv/bin/python"
[ -x "$PY" ] || PY=python3
$PY "$HOME/load_gpu.py" --n 4096 --sleep 0.007 >/dev/null 2>&1 &
MOD_PID=$!
sleep 25
for i in $(seq 175); do tick || break; sleep 1; done

# Phase 3: full load (200 s incl. ramp)
$PY "$HOME/load_gpu.py" --n 8192 >/dev/null 2>&1 &
FULL_PID=$!
sleep 25
for i in $(seq 175); do tick || break; sleep 1; done

stop_load

# Phase 4: decay (150 s)
for i in $(seq 150); do tick; sleep 1; done

echo ===DONE===
wc -l "$LOG"
tail -5 "$LOG"
