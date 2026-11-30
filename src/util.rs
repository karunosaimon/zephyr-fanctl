//! Pure actuator helpers — no NVML, unit-testable.

/// Clamp a duty request to a valid integer percent.
pub fn clamp_duty(v: f64) -> u8 {
    v.clamp(0.0, 100.0).round() as u8
}

/// Skip writes when the duty is unchanged (NVML applies duty asynchronously
/// and duty is integer percent, so tiny deltas are meaningless).
#[allow(dead_code)] // used by the daemon actuator (spec 02), not yet by the spike
pub fn should_write(last_applied: Option<u8>, next: u8) -> bool {
    match last_applied {
        Some(l) => l != next,
        None => true,
    }
}

/// Slew-limit a duty step: move at most `max_delta` points per update.
#[allow(dead_code)] // used by the daemon actuator (spec 02), not yet by the spike
pub fn slew(last: u8, target: u8, max_delta: u8) -> u8 {
    if target > last {
        last + max_delta.min(target - last)
    } else {
        last - max_delta.min(last - target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duty_clamps_and_rounds() {
        assert_eq!(clamp_duty(-5.0), 0);
        assert_eq!(clamp_duty(105.0), 100);
        assert_eq!(clamp_duty(50.4), 50);
        assert_eq!(clamp_duty(50.5), 51);
    }

    #[test]
    fn noop_writes_are_skipped() {
        assert!(should_write(None, 50));
        assert!(!should_write(Some(50), 50));
        assert!(should_write(Some(49), 50));
    }

    #[test]
    fn slew_limits_steps() {
        assert_eq!(slew(10, 90, 10), 20);
        assert_eq!(slew(90, 10, 10), 80);
        assert_eq!(slew(45, 48, 10), 48);
        assert_eq!(slew(0, 0, 10), 0);
    }
}
