//! Actuator state machine (spec 02): slew, throttle, no-op, hard limit,
//! stuck-fan detection. Pure — takes the clock as a parameter so the whole
//! machine is unit-testable without a GPU.

use crate::policy::Policy;
use crate::util;

/// Events that can accompany a control step (also serialized to telemetry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Write,
    HardLimit,
    StuckFan,
}

impl Event {
    pub fn as_str(self) -> &'static str {
        match self {
            Event::Write => "write",
            Event::HardLimit => "hard_limit",
            Event::StuckFan => "stuck_fan",
        }
    }
}

/// Per-GPU actuator state.
#[derive(Debug, Default)]
pub struct ActuatorState {
    /// Last duty actually written to NVML (or the duty it was at on takeover).
    pub last_applied: Option<u8>,
    /// Monotonic ms of the last write.
    pub last_write_ms: Option<u64>,
    /// Monotonic ms of the last poll (policy dt, spec 04).
    pub last_poll_ms: Option<u64>,
    /// Monotonic ms when the low-RPM streak started (stuck-fan watch).
    pub low_rpm_since: Option<u64>,
}

/// Actuator parameters for one GPU (from config).
#[derive(Debug, Clone, Copy)]
pub struct Params {
    pub min_duty: u8,
    pub max_duty: u8,
    pub slew_limit: u8,
    /// Skip writes smaller than this many points (spec 03); forced
    /// (hard-limit / stuck-fan) duties always write.
    pub deadband: u8,
    pub hard_limit_c: f64,
    pub stuck_rpm_floor: u32,
}

/// Result of one control step.
#[derive(Debug)]
pub struct Step {
    /// Duty after policy + limits + slew (what we intend to be at).
    pub target: u8,
    /// Some(d) if a write to NVML is due this step, with the dued value.
    pub applied: Option<u8>,
    /// Notable event (hard limit / stuck fan / write).
    pub event: Option<Event>,
}

const WRITE_PERIOD_MS: u64 = 1000;
const STUCK_WINDOW_MS: u64 = 10_000;
const STUCK_DUTY_MIN: u8 = 30;

/// Advance the actuator by one poll.
pub fn step(
    state: &mut ActuatorState,
    now_ms: u64,
    temp_c: f64,
    rpm: u32,
    policy: &mut dyn Policy,
    p: &Params,
) -> Step {
    // Advance stateful policies (spec 04) with the measured dt; the first
    // poll has no dt and never advances (no derivative kick).
    let dt = now_ms.saturating_sub(state.last_poll_ms.unwrap_or(now_ms));
    state.last_poll_ms = Some(now_ms);
    if dt > 0 {
        policy.advance(dt, temp_c);
    }

    let mut target = policy.duty(temp_c, p.min_duty as f64, p.max_duty as f64);
    let mut event = None;

    if temp_c >= p.hard_limit_c {
        target = p.max_duty as f64;
        event = Some(Event::HardLimit);
    }

    // Stuck-fan watch: commanded duty is high but the fan barely spins.
    if state.last_applied.unwrap_or(0) >= STUCK_DUTY_MIN && rpm < p.stuck_rpm_floor {
        match state.low_rpm_since {
            Some(since) if now_ms.saturating_sub(since) >= STUCK_WINDOW_MS => {
                target = p.max_duty as f64;
                event = Some(Event::StuckFan);
            }
            Some(_) => {}
            None => state.low_rpm_since = Some(now_ms),
        }
    } else {
        state.low_rpm_since = None;
    }

    let duty = util::clamp_duty(target);
    let stepped = match state.last_applied {
        Some(last) => util::slew(last, duty, p.slew_limit),
        None => duty,
    };

    // Deadband (spec 03): a step smaller than `deadband` points does not
    // earn a write — kills sub-perceptible duty oscillation. Forced
    // duties (hard limit / stuck fan) always write; a release back down
    // obeys the deadband like any normal write. The first write (no
    // last-applied yet) always applies.
    let forced = matches!(event, Some(Event::HardLimit) | Some(Event::StuckFan));
    let in_band = match state.last_applied {
        Some(last) if !forced => {
            (stepped as u16).abs_diff(last as u16) < p.deadband as u16
        }
        _ => false,
    };

    // Write only on a real change, outside the deadband, and not more
    // often than WRITE_PERIOD_MS.
    let due = match (state.last_applied, state.last_write_ms) {
        (Some(last), _) if last == stepped => false,
        (Some(_), _) if in_band => false,
        (_, Some(t)) if now_ms.saturating_sub(t) < WRITE_PERIOD_MS => false,
        _ => true,
    };

    let applied = if due {
        state.last_applied = Some(stepped);
        state.last_write_ms = Some(now_ms);
        if event.is_none() {
            event = Some(Event::Write);
        }
        Some(stepped)
    } else {
        None
    };

    Step { target: stepped, applied, event }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Linear, Pid};

    fn params() -> Params {
        Params {
            min_duty: 0,
            max_duty: 100,
            slew_limit: 10,
            deadband: 0,
            hard_limit_c: 80.0,
            stuck_rpm_floor: 800,
        }
    }
    fn params_db() -> Params {
        Params { deadband: 2, ..params() }
    }
    fn curve() -> Linear {
        // 40 C -> 0 %, 50 C -> 100 % (10 %/°C)
        Linear::new(&[[40.0, 0.0], [50.0, 100.0]]).unwrap()
    }

    #[test]
    fn first_poll_applies() {
        let mut s = ActuatorState::default();
        let r = step(&mut s, 1000, 50.0, 2000, &mut curve(), &params());
        assert_eq!(r.applied, Some(100));
        assert_eq!(r.event, Some(Event::Write));
        assert_eq!(s.last_applied, Some(100));
    }

    #[test]
    fn no_op_when_unchanged() {
        let mut s = ActuatorState::default();
        step(&mut s, 1000, 50.0, 2000, &mut curve(), &params());
        let r = step(&mut s, 2000, 50.0, 2000, &mut curve(), &params());
        assert_eq!(r.applied, None, "same temp -> no write");
        assert_eq!(r.event, None);
    }

    #[test]
    fn throttled_then_slew_converges() {
        let mut s = ActuatorState::default();
        s.last_applied = Some(0);
        // Jump 0% -> 100%: first write slew-limited to 10.
        let r1 = step(&mut s, 1000, 50.0, 2000, &mut curve(), &params());
        assert_eq!(r1.applied, Some(10));
        // 500 ms later: due to throttle.
        let r2 = step(&mut s, 1500, 50.0, 2000, &mut curve(), &params());
        assert_eq!(r2.applied, None, "throttled");
        assert_eq!(r2.target, 20, "slew pending for next tick");
        // 1.5 s later: next slew step.
        let r3 = step(&mut s, 2500, 50.0, 2000, &mut curve(), &params());
        assert_eq!(r3.applied, Some(20));
    }

    #[test]
    fn hard_limit_overrides_curve() {
        let mut s = ActuatorState::default();
        let r = step(&mut s, 1000, 95.0, 2000, &mut curve(), &params());
        assert_eq!(r.applied, Some(100));
        assert_eq!(r.event, Some(Event::HardLimit));
    }

    #[test]
    fn stuck_fan_triggers_after_window() {
        let mut s = ActuatorState::default();
        // Take over with duty 50 already applied (simulated).
        s.last_applied = Some(50);
        let p = params();
        let mut c = curve();
        let r1 = step(&mut s, 1000, 45.0, 100, &mut c, &p);
        assert_eq!(r1.applied, None, "no trigger within window yet");
        let r2 = step(&mut s, 8000, 45.0, 100, &mut c, &p);
        assert_eq!(r2.applied, None);
        let r3 = step(&mut s, 12_000, 45.0, 100, &mut c, &p);
        assert_eq!(r3.applied, Some(60), "forces max duty, slew-limited");
        assert_eq!(r3.event, Some(Event::StuckFan));
        let r4 = step(&mut s, 13_000, 45.0, 100, &mut c, &p);
        assert_eq!(r4.applied, Some(70), "keeps converging to 100");
        assert_eq!(r4.event, Some(Event::StuckFan));
    }

    #[test]
    fn healthy_rpm_clears_stuck_watch() {
        let mut s = ActuatorState::default();
        s.last_applied = Some(50);
        let p = params();
        let mut c = curve();
        step(&mut s, 1000, 45.0, 100, &mut c, &p);
        let r = step(&mut s, 12_000, 45.0, 1500, &mut c, &p);
        assert_ne!(r.event, Some(Event::StuckFan));
    }

    #[test]
    fn deadband_skips_small_wiggles() {
        let mut s = ActuatorState::default();
        s.last_applied = Some(50);
        let p = params_db();
        let mut c = curve();
        // 44.9 C -> target 49: 1 point from last-applied, inside the band.
        let r = step(&mut s, 1000, 44.9, 2000, &mut c, &p);
        assert_eq!(r.applied, None, "1-point wiggle inside deadband");
        assert_eq!(r.event, None);
        assert_eq!(s.last_applied, Some(50), "state untouched");
    }

    #[test]
    fn deadband_allows_real_steps() {
        let mut s = ActuatorState::default();
        s.last_applied = Some(50);
        let p = params_db();
        let mut c = curve();
        // 46.0 C -> target 60: 10 points, outside the band.
        let r = step(&mut s, 1000, 46.0, 2000, &mut c, &p);
        assert_eq!(r.applied, Some(60));
        assert_eq!(r.event, Some(Event::Write));
    }

    #[test]
    fn deadband_first_write_applies() {
        let mut s = ActuatorState::default();
        let r = step(&mut s, 1000, 50.0, 2000, &mut curve(), &params_db());
        assert_eq!(r.applied, Some(100), "no last-applied -> always write");
    }

    #[test]
    fn hard_limit_bypasses_deadband() {
        let mut s = ActuatorState::default();
        s.last_applied = Some(99);
        let p = params_db();
        let mut c = curve();
        // 95 C: policy top is 100, hard limit forces 100; delta is 1
        // point — inside the band, but forced duties always write.
        let r = step(&mut s, 1000, 95.0, 2000, &mut c, &p);
        assert_eq!(r.applied, Some(100));
        assert_eq!(r.event, Some(Event::HardLimit));
    }

    #[test]
    fn forced_release_follows_deadband() {
        let mut s = ActuatorState::default();
        s.last_applied = Some(100);
        let p = params_db();
        let mut c = curve();
        // 49.9 C -> target 99: release of 1 point, inside the band.
        let r = step(&mut s, 1000, 49.9, 2000, &mut c, &p);
        assert_eq!(r.applied, None, "small release obeys the deadband");
    }

    #[test]
    fn stateful_pid_advances_through_step() {
        let mut s = ActuatorState::default();
        let p = Params { min_duty: 41, ..params() };
        let mut c = Pid::new(41.0, 100.0, 65.0, 2.0, 0.05, 0.0).unwrap();
        // First poll (75 C < 80 C hard limit): no dt yet, no advance ->
        // duty = baseline 41.
        let r1 = step(&mut s, 1000, 75.0, 2000, &mut c, &p);
        assert_eq!(r1.applied, Some(41), "baseline before first advance");
        // Second poll: dt = 1000 ms, e = 10 -> u = 41 + 20 = 61,
        // slew-limited from 41 to 51.
        let r2 = step(&mut s, 2000, 75.0, 2000, &mut c, &p);
        assert_eq!(r2.applied, Some(51), "slew-limited PID step");
        // Third poll: integral grows (I = 20) -> u = 61.5 -> 62, slew to 61.
        let r3 = step(&mut s, 3000, 75.0, 2000, &mut c, &p);
        assert_eq!(r3.applied, Some(61));
    }
}
