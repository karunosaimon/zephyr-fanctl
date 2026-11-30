//! Fan duty policies: pure temp -> duty curves (spec 02).

use std::fmt;

/// A duty curve mapping GPU temperature to fan duty percent.
pub trait Policy {
    /// Advance internal state by one poll (`dt_ms` since the last poll).
    /// Stateless policies (ladder/linear/comfort) use the default no-op;
    /// the actuator calls this before `duty()` every poll (spec 04).
    fn advance(&mut self, _dt_ms: u64, _temp_c: f64) {}
    /// Duty percent at `temp_c`, clamped to `[min_duty, max_duty]`.
    fn duty(&self, temp_c: f64, min_duty: f64, max_duty: f64) -> f64;
    /// Human-readable name for logs.
    fn name(&self) -> &'static str;
}

/// A single `[temp, duty]` anchor point.
#[derive(Debug, Clone, PartialEq)]
pub struct Anchor {
    pub temp_c: f64,
    pub duty: f64,
}

/// Sort anchors by temp and reject duplicate temperatures.
pub fn sorted_anchors(points: &[[f64; 2]]) -> Result<Vec<Anchor>, String> {
    if points.is_empty() {
        return Err("policy needs at least one [temp, duty] anchor".into());
    }
    for (i, p) in points.iter().enumerate() {
        if !(0.0..=100.0).contains(&p[1]) {
            return Err(format!("anchor {i} duty {} outside 0..=100", p[1]));
        }
        if p[0].is_nan() || p[1].is_nan() {
            return Err(format!("anchor {i} contains NaN"));
        }
    }
    let mut a: Vec<Anchor> = points
        .iter()
        .map(|p| Anchor { temp_c: p[0], duty: p[1] })
        .collect();
    a.sort_by(|x, y| x.temp_c.partial_cmp(&y.temp_c).unwrap_or(std::cmp::Ordering::Less));
    for w in a.windows(2) {
        if w[0].temp_c == w[1].temp_c {
            return Err(format!("duplicate anchor temp {} °C", w[0].temp_c));
        }
    }
    Ok(a)
}

/// Step function (legacy `-sp` semantics): duty of the highest anchor with
/// temp >= anchor temp; below the lowest anchor -> `min_duty`.
pub struct Ladder {
    anchors: Vec<Anchor>,
}

impl Ladder {
    pub fn new(points: &[[f64; 2]]) -> Result<Self, String> {
        Ok(Self { anchors: sorted_anchors(points)? })
    }
}

impl fmt::Debug for Ladder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ladder").field("anchors", &self.anchors).finish()
    }
}

impl Policy for Ladder {
    fn duty(&self, temp_c: f64, min_duty: f64, max_duty: f64) -> f64 {
        let v = match self.anchors.iter().rev().find(|a| a.temp_c <= temp_c) {
            Some(a) => a.duty,
            None => min_duty,
        };
        v.clamp(min_duty, max_duty)
    }
    fn name(&self) -> &'static str {
        "ladder"
    }
}

/// Piecewise interpolation in **log-temperature** over the anchors
/// (spec 03): between `(t1, d1)` and `(t2, d2)`,
/// `d = d1 + (d2 - d1) * ln(t / t1) / ln(t2 / t1)`.
/// Steepest rise just above each lower anchor (fast ramp at load onset),
/// progressively gentler per degree at high temperature. Below the lowest
/// anchor -> `min_duty`; above the highest -> the highest anchor's duty.
/// All anchor temps must be > 0 (log axis).
pub struct Comfort {
    anchors: Vec<Anchor>,
}

impl Comfort {
    pub fn new(points: &[[f64; 2]]) -> Result<Self, String> {
        let anchors = sorted_anchors(points)?;
        if anchors.iter().any(|a| a.temp_c <= 0.0) {
            return Err("comfort policy needs all anchor temps > 0 (log axis)".into());
        }
        Ok(Self { anchors })
    }
}

impl fmt::Debug for Comfort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Comfort").field("anchors", &self.anchors).finish()
    }
}

impl Policy for Comfort {
    fn duty(&self, temp_c: f64, min_duty: f64, max_duty: f64) -> f64 {
        let a = &self.anchors;
        let v = if temp_c < a[0].temp_c {
            min_duty
        } else if temp_c >= a[a.len() - 1].temp_c {
            a[a.len() - 1].duty
        } else {
            let w = a
                .windows(2)
                .find(|w| temp_c >= w[0].temp_c && temp_c < w[1].temp_c)
                .expect("anchors are sorted and bracket temp_c");
            let f = (temp_c / w[0].temp_c).ln() / (w[1].temp_c / w[0].temp_c).ln();
            w[0].duty + f * (w[1].duty - w[0].duty)
        };
        v.clamp(min_duty, max_duty)
    }
    fn name(&self) -> &'static str {
        "comfort"
    }
}

/// Piecewise-linear interpolation over the anchors; below the lowest anchor ->
/// `min_duty`, above the highest -> the highest anchor's duty (flat).
pub struct Linear {
    anchors: Vec<Anchor>,
}

impl Linear {
    pub fn new(points: &[[f64; 2]]) -> Result<Self, String> {
        Ok(Self { anchors: sorted_anchors(points)? })
    }
}

impl fmt::Debug for Linear {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Linear").field("anchors", &self.anchors).finish()
    }
}

impl Policy for Linear {
    fn duty(&self, temp_c: f64, min_duty: f64, max_duty: f64) -> f64 {
        let a = &self.anchors;
        let v = if temp_c < a[0].temp_c {
            min_duty
        } else if temp_c >= a[a.len() - 1].temp_c {
            a[a.len() - 1].duty
        } else {
            let w = a
                .windows(2)
                .find(|w| temp_c >= w[0].temp_c && temp_c < w[1].temp_c)
                .expect("anchors are sorted and bracket temp_c");
            let f = (temp_c - w[0].temp_c) / (w[1].temp_c - w[0].temp_c);
            w[0].duty + f * (w[1].duty - w[0].duty)
        };
        v.clamp(min_duty, max_duty)
    }
    fn name(&self) -> &'static str {
        "linear"
    }
}

/// Stateful PID controller (spec 04):
/// `duty = min_duty + clamp(Kp·e + Ki·I + Kd·De, 0, max_duty − min_duty)`
/// with `e = temp − setpoint` — the PID acts above the `min_duty`
/// baseline so an unloaded card holds the idle floor. Anti-windup:
/// conditional integration (the integral only updates while the
/// unconstrained output sits inside the band) plus a clamp so
/// `Ki·I ≤ max_duty − min_duty`. No derivative kick on the first
/// advance.
pub struct Pid {
    setpoint_c: f64,
    kp: f64,
    ki: f64,
    kd: f64,
    min_duty: f64,
    max_duty: f64,
    integral: f64,
    last_e: Option<f64>,
    output: f64,
    advanced: bool,
}

impl Pid {
    pub fn new(
        min_duty: f64,
        max_duty: f64,
        setpoint_c: f64,
        kp: f64,
        ki: f64,
        kd: f64,
    ) -> Result<Self, String> {
        if min_duty > max_duty {
            return Err("pid min_duty > max_duty".into());
        }
        if !(1.0..=125.0).contains(&setpoint_c) {
            return Err(format!("pid setpoint {} outside 1..=125", setpoint_c));
        }
        if kp < 0.0 || ki < 0.0 || kd < 0.0 {
            return Err("pid gains must be ≥ 0".into());
        }
        if kp == 0.0 && ki == 0.0 && kd == 0.0 {
            return Err("pid needs at least one non-zero gain".into());
        }
        Ok(Self {
            setpoint_c,
            kp,
            ki,
            kd,
            min_duty,
            max_duty,
            integral: 0.0,
            last_e: None,
            output: min_duty,
            advanced: false,
        })
    }
}

impl fmt::Debug for Pid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pid")
            .field("setpoint_c", &self.setpoint_c)
            .field("kp", &self.kp)
            .field("ki", &self.ki)
            .field("kd", &self.kd)
            .finish()
    }
}

impl Policy for Pid {
    fn advance(&mut self, dt_ms: u64, temp_c: f64) {
        if dt_ms == 0 {
            return;
        }
        let dt = dt_ms as f64 / 1000.0;
        let e = temp_c - self.setpoint_c;
        // No derivative kick on the first advance.
        let de = match self.last_e {
            Some(prev) => (e - prev) / dt,
            None => 0.0,
        };
        self.last_e = Some(e);
        let range = self.max_duty - self.min_duty;
        let raw = self.kp * e + self.ki * self.integral + self.kd * de;
        // Conditional integration (anti-windup): only integrate while the
        // unconstrained output is inside the band.
        if raw > 0.0 && raw < range {
            self.integral += e * dt;
        }
        // Hard clamp so the integral contribution can never saturate.
        if self.ki > 0.0 {
            self.integral = (self.ki * self.integral).clamp(-range, range) / self.ki;
        }
        self.output = self.min_duty + raw.clamp(0.0, range);
        self.advanced = true;
    }

    fn duty(&self, _temp_c: f64, min_duty: f64, max_duty: f64) -> f64 {
        let u = if self.advanced { self.output } else { min_duty };
        u.clamp(min_duty, max_duty)
    }

    fn name(&self) -> &'static str {
        "pid"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ladder() -> Ladder {
        Ladder::new(&[[30.0, 20.0], [50.0, 60.0], [70.0, 100.0]]).unwrap()
    }
    fn linear() -> Linear {
        Linear::new(&[[30.0, 20.0], [50.0, 60.0], [70.0, 100.0]]).unwrap()
    }

    #[test]
    fn ladder_steps() {
        let p = ladder();
        assert_eq!(p.duty(20.0, 0.0, 100.0), 0.0, "below lowest -> min");
        assert_eq!(p.duty(30.0, 0.0, 100.0), 20.0, "at first anchor");
        assert_eq!(p.duty(49.0, 0.0, 100.0), 20.0, "between anchors holds step");
        assert_eq!(p.duty(50.0, 0.0, 100.0), 60.0, "at second anchor");
        assert_eq!(p.duty(99.0, 0.0, 100.0), 100.0, "above top -> top step");
    }

    #[test]
    fn linear_interp() {
        let p = linear();
        assert_eq!(p.duty(20.0, 0.0, 100.0), 0.0, "below lowest -> min");
        assert_eq!(p.duty(30.0, 0.0, 100.0), 20.0, "at first anchor");
        assert!((p.duty(40.0, 0.0, 100.0) - 40.0).abs() < 1e-9, "midpoint lerp");
        assert_eq!(p.duty(50.0, 0.0, 100.0), 60.0, "at second anchor");
        assert_eq!(p.duty(99.0, 0.0, 100.0), 100.0, "above top -> top duty");
    }

    #[test]
    fn linear_clamps_to_band() {
        // Curve above max_duty is clamped; below-min region stays at min.
        let p = Linear::new(&[[30.0, 95.0], [50.0, 95.0]]).unwrap();
        assert_eq!(p.duty(40.0, 10.0, 90.0), 90.0);
        assert_eq!(p.duty(20.0, 10.0, 90.0), 10.0);
        let l = Ladder::new(&[[30.0, 95.0]]).unwrap();
        assert_eq!(l.duty(40.0, 10.0, 90.0), 90.0);
    }

    #[test]
    fn comfort_interp() {
        let p = Comfort::new(&[[40.0, 45.0], [80.0, 100.0]]).unwrap();
        assert_eq!(p.duty(40.0, 0.0, 100.0), 45.0, "at first anchor");
        assert_eq!(p.duty(80.0, 0.0, 100.0), 100.0, "at second anchor");
        // Worked values from the spec: 50 -> 62.71, 60 -> 77.17, 70 -> 89.40.
        assert!((p.duty(50.0, 0.0, 100.0) - 62.706).abs() < 0.01);
        assert!((p.duty(60.0, 0.0, 100.0) - 77.173).abs() < 0.01);
        assert!((p.duty(70.0, 0.0, 100.0) - 89.405).abs() < 0.01);
    }

    #[test]
    fn comfort_boundaries() {
        let p = Comfort::new(&[[40.0, 45.0], [80.0, 100.0]]).unwrap();
        assert_eq!(p.duty(20.0, 0.0, 100.0), 0.0, "below lowest -> min");
        assert_eq!(p.duty(95.0, 0.0, 100.0), 100.0, "above top -> top duty");
        // Clamp into the band.
        let q = Comfort::new(&[[40.0, 95.0], [80.0, 95.0]]).unwrap();
        assert_eq!(q.duty(50.0, 10.0, 90.0), 90.0);
        assert_eq!(q.duty(20.0, 10.0, 90.0), 10.0);
    }

    #[test]
    fn comfort_monotone_for_monotone_anchors() {
        let p = Comfort::new(&[[25.0, 41.0], [55.0, 45.0], [65.0, 55.0], [72.0, 65.0], [78.0, 80.0]])
            .unwrap();
        let mut prev = -1.0;
        for t in (25..=78).map(|t| t as f64) {
            let d = p.duty(t, 0.0, 100.0);
            assert!(d >= prev, "duty must not decrease: {d} at {t} C (prev {prev})");
            prev = d;
        }
    }

    #[test]
    fn comfort_log_sits_above_linear_midpoint() {
        // Same anchors, both policies: on the segment midpoint (d2 > d1) the
        // log-temp curve must be strictly above the linear one.
        let pts: [[f64; 2]; 2] = [[30.0, 20.0], [50.0, 60.0]];
        let c = Comfort::new(&pts).unwrap();
        let l = Linear::new(&pts).unwrap();
        assert!(c.duty(40.0, 0.0, 100.0) > l.duty(40.0, 0.0, 100.0));
    }

    #[test]
    fn comfort_zero_temp_anchor_rejected() {
        assert!(Comfort::new(&[[0.0, 10.0], [40.0, 20.0]]).is_err());
    }

    #[test]
    fn duplicate_temp_rejected() {
        assert!(Ladder::new(&[[30.0, 10.0], [30.0, 20.0]]).is_err());
        assert!(Linear::new(&[[30.0, 10.0], [30.0, 20.0]]).is_err());
        assert!(Comfort::new(&[[30.0, 10.0], [30.0, 20.0]]).is_err());
    }

    #[test]
    fn empty_anchors_rejected() {
        assert!(Ladder::new(&[]).is_err());
    }

    #[test]
    fn duty_out_of_range_rejected() {
        assert!(Linear::new(&[[30.0, 101.0]]).is_err());
    }

    fn pid() -> Pid {
        // baseline 41, setpoint 65, Kp 2, Ki 0.05, Kd 0
        Pid::new(41.0, 100.0, 65.0, 2.0, 0.05, 0.0).unwrap()
    }

    #[test]
    fn pid_first_advance_no_kick() {
        let mut p = pid();
        // e = 15, I = 0, De = 0 (first advance) -> 41 + 2*15 = 71.
        p.advance(1000, 80.0);
        assert!((p.duty(80.0, 41.0, 100.0) - 71.0).abs() < 1e-9);
        // Second advance: I = 15 -> 41 + 30 + 0.75 = 71.75.
        p.advance(1000, 80.0);
        assert!((p.duty(80.0, 41.0, 100.0) - 71.75).abs() < 1e-9);
    }

    #[test]
    fn pid_p_linear_in_error() {
        let mut a = pid();
        a.advance(1000, 70.0); // e = 5 -> 41 + 10 = 51
        let mut b = pid();
        b.advance(1000, 75.0); // e = 10 -> 41 + 20 = 61
        assert!((a.duty(70.0, 41.0, 100.0) - 51.0).abs() < 1e-9);
        assert!((b.duty(75.0, 41.0, 100.0) - 61.0).abs() < 1e-9);
    }

    #[test]
    fn pid_integral_accumulates_and_decays() {
        let mut p = pid();
        for _ in 0..11 {
            p.advance(1000, 80.0); // e = 15, 1 s each -> I = 165 after
        }
        // Stored output uses the integral *before* this tick's integration:
        // 11th advance -> raw = 30 + 0.05*150.
        assert!((p.duty(80.0, 41.0, 100.0) - (41.0 + 30.0 + 0.05 * 150.0)).abs() < 1e-9);
        // Cool to e = -1: raw = -2 + 0.05*I stays in band -> I decays by 1/s.
        for _ in 0..50 {
            p.advance(1000, 64.0);
        }
        // 50th advance -> raw = -2 + 0.05*116, then I -> 115.
        assert!((p.duty(64.0, 41.0, 100.0) - (41.0 - 2.0 + 0.05 * 116.0)).abs() < 1e-9);
    }

    #[test]
    fn pid_anti_windup_no_tail() {
        let mut p = pid();
        // e = +38: raw = 76 > 59 range -> saturated at 100, no integration.
        for _ in 0..50 {
            p.advance(1000, 103.0);
        }
        assert_eq!(p.duty(103.0, 41.0, 100.0), 100.0);
        // Back at the setpoint: integral is 0 -> exactly the baseline,
        // no windup tail.
        p.advance(1000, 65.0);
        assert_eq!(p.duty(65.0, 41.0, 100.0), 41.0);
    }

    #[test]
    fn pid_integral_clamped() {
        let mut p = pid();
        // e = +1 forever: I grows 1/s until Ki*I hits the 59-point range.
        for _ in 0..1200 {
            p.advance(1000, 66.0);
        }
        // Ki*I clamped at 59: raw = 2 + 59 = 61 >= 59 -> saturated at 100.
        assert_eq!(p.duty(66.0, 41.0, 100.0), 100.0);
    }

    #[test]
    fn pid_below_setpoint_holds_baseline() {
        let mut p = pid();
        for _ in 0..5 {
            p.advance(1000, 30.0); // e = -35 -> raw negative -> baseline
        }
        assert_eq!(p.duty(30.0, 41.0, 100.0), 41.0);
    }

    #[test]
    fn pid_output_stays_in_band() {
        let mut p = pid();
        for t in [20.0, 120.0, 65.0, 80.0, 60.0, 99.0, 40.0] {
            p.advance(1000, t);
            let d = p.duty(t, 41.0, 100.0);
            assert!((41.0..=100.0).contains(&d), "duty {d} out of band at {t} C");
        }
    }

    #[test]
    fn pid_config_validation() {
        assert!(Pid::new(0.0, 100.0, 65.0, 2.0, 0.05, 0.0).is_ok());
        assert!(Pid::new(50.0, 40.0, 65.0, 2.0, 0.05, 0.0).is_err(), "min > max");
        assert!(Pid::new(0.0, 100.0, 200.0, 2.0, 0.05, 0.0).is_err(), "setpoint range");
        assert!(Pid::new(0.0, 100.0, 65.0, -1.0, 0.0, 0.0).is_err(), "negative gain");
        assert!(Pid::new(0.0, 100.0, 65.0, 0.0, 0.0, 0.0).is_err(), "all-zero gains");
    }
}
