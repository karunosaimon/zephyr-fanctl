//! TOML config: parse, validate, hot-reload input (spec 02).

use crate::policy::{Comfort, Linear, Ladder, Pid, Policy};

const fn def_poll() -> u64 {
    1000
}
fn def_log() -> String {
    "/var/log/fanctl/fanctl.jsonl".into()
}
const fn def_hard() -> f64 {
    80.0
}
fn def_policy() -> String {
    "linear".into()
}
const fn def_max() -> u8 {
    100
}
const fn def_slew() -> u8 {
    10
}
const fn def_floor() -> u32 {
    800
}
const fn def_deadband() -> u8 {
    2
}
const fn def_pid_sp() -> f64 {
    65.0
}
const fn def_pid_kp() -> f64 {
    2.0
}
const fn def_pid_ki() -> f64 {
    0.05
}
const fn def_pid_kd() -> f64 {
    0.0
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "def_poll")]
    pub poll_interval_ms: u64,
    #[serde(default = "def_log")]
    pub log_file: String,
    #[serde(default)]
    pub metrics_addr: String,
    #[serde(default = "def_hard")]
    pub hard_limit_c: f64,
    /// TOML section name is `[[gpu]]`.
    #[serde(rename = "gpu")]
    pub gpus: Vec<GpuCfg>,
}

impl Config {
    /// Read, parse and validate. All failures carry a readable reason.
    pub fn load(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read {path}: {e}"))?;
        let c: Config = toml::from_str(&text).map_err(|e| format!("parse {path}: {e}"))?;
        c.validate().map_err(|e| format!("validate {path}: {e}"))?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.gpus.is_empty() {
            return Err("at least one [[gpu]] section is required".into());
        }
        if self.poll_interval_ms < 250 {
            return Err(format!(
                "poll_interval_ms {} is below the 250 ms minimum",
                self.poll_interval_ms
            ));
        }
        if !(1.0..=125.0).contains(&self.hard_limit_c) {
            return Err(format!(
                "hard_limit_c {} outside 1..=125",
                self.hard_limit_c
            ));
        }
        for (i, g) in self.gpus.iter().enumerate() {
            g.validate(i)?;
        }
        Ok(())
    }

    /// Parse for hot reload: never panics, returns Err with the reason.
    pub fn parse(text: &str) -> Result<Self, String> {
        let c: Config = toml::from_str(text).map_err(|e| format!("parse: {e}"))?;
        c.validate().map_err(|e| format!("validate: {e}"))?;
        Ok(c)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuCfg {
    /// "uuid:GPU-…" (preferred) or "name:NVIDIA …".
    pub r#match: String,
    #[serde(default)]
    pub fan: u32,
    #[serde(default = "def_policy")]
    pub policy: String,
    /// `[temp_c, duty]` pairs (required for ladder/linear/comfort,
    /// optional and ignored for `pid`).
    #[serde(default)]
    pub points: Vec<[f64; 2]>,
    #[serde(default)]
    pub min_duty: u8,
    #[serde(default = "def_max")]
    pub max_duty: u8,
    #[serde(default = "def_slew")]
    pub slew_limit: u8,
    /// Skip writes smaller than this many duty points (spec 03).
    #[serde(default = "def_deadband")]
    pub deadband: u8,
    #[serde(default = "def_floor")]
    pub stuck_rpm_floor: u32,
    /// Per-GPU override of the global hard limit.
    #[serde(default)]
    pub hard_limit_c: Option<f64>,
    /// PID parameters (`policy = "pid"`, spec 04).
    #[serde(default = "def_pid_sp")]
    pub pid_setpoint_c: f64,
    #[serde(default = "def_pid_kp")]
    pub pid_kp: f64,
    #[serde(default = "def_pid_ki")]
    pub pid_ki: f64,
    #[serde(default = "def_pid_kd")]
    pub pid_kd: f64,
}

impl GpuCfg {
    pub fn validate(&self, idx: usize) -> Result<(), String> {
        let where_ = |m: &str| format!("[[gpu]] #{idx}: {m}");
        if let Some((kind, _)) = self.r#match.split_once(':') {
            if kind != "uuid" && kind != "name" {
                return Err(where_("match must start with `uuid:` or `name:`"));
            }
        } else {
            return Err(where_("match must start with `uuid:` or `name:`"));
        }
        if self.policy != "ladder"
            && self.policy != "linear"
            && self.policy != "comfort"
            && self.policy != "pid"
        {
            return Err(where_(&format!(
                "policy `{}` must be ladder, linear, comfort or pid",
                self.policy
            )));
        }
        if self.policy != "pid" {
            crate::policy::sorted_anchors(&self.points)
                .map_err(|e| where_(&e))?;
            if self.policy == "comfort" && self.points.iter().any(|p| p[0] <= 0.0) {
                return Err(where_("comfort policy needs all anchor temps > 0 (log axis)"));
            }
        }
        if self.policy == "pid" {
            if !(1.0..=125.0).contains(&self.pid_setpoint_c) {
                return Err(where_(&format!(
                    "pid_setpoint_c {} outside 1..=125",
                    self.pid_setpoint_c
                )));
            }
            if self.pid_kp < 0.0 || self.pid_ki < 0.0 || self.pid_kd < 0.0 {
                return Err(where_("pid gains must be ≥ 0"));
            }
            if self.pid_kp == 0.0 && self.pid_ki == 0.0 && self.pid_kd == 0.0 {
                return Err(where_("pid needs at least one non-zero gain"));
            }
        }
        if self.min_duty > self.max_duty {
            return Err(where_(&format!(
                "min_duty {} > max_duty {}",
                self.min_duty, self.max_duty
            )));
        }
        if self.slew_limit == 0 {
            return Err(where_("slew_limit must be ≥ 1"));
        }
        Ok(())
    }

    pub fn hard_limit(&self, global: f64) -> f64 {
        self.hard_limit_c.unwrap_or(global)
    }

    /// Build the policy object; errors are config errors.
    pub fn build_policy(&self) -> Result<Box<dyn Policy>, String> {
        match self.policy.as_str() {
            "ladder" => Ok(Box::new(Ladder::new(&self.points)?)),
            "linear" => Ok(Box::new(Linear::new(&self.points)?)),
            "comfort" => Ok(Box::new(Comfort::new(&self.points)?)),
            "pid" => Ok(Box::new(Pid::new(
                self.min_duty as f64,
                self.max_duty as f64,
                self.pid_setpoint_c,
                self.pid_kp,
                self.pid_ki,
                self.pid_kd,
            )?)),
            other => Err(format!("unknown policy {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID: &str = r#"
poll_interval_ms = 1000
log_file = "/tmp/fanctl.jsonl"
metrics_addr = ""
hard_limit_c = 80

[[gpu]]
match = "name:NVIDIA GeForce RTX 2080 Ti"
fan = 0
policy = "linear"
points = [[25, 41], [40, 45], [55, 60], [65, 80], [75, 100]]
min_duty = 0
max_duty = 100
slew_limit = 10
stuck_rpm_floor = 800
"#;

    #[test]
    fn valid_config_parses() {
        let c = Config::parse(VALID).expect("valid");
        assert_eq!(c.gpus.len(), 1);
        assert_eq!(c.hard_limit_c, 80.0);
        assert!(c.gpus[0].build_policy().is_ok());
    }

    #[test]
    fn defaults_apply() {
        let c = Config::parse(r#"
[[gpu]]
match = "name:X"
points = [[40, 0], [70, 100]]
"#)
        .expect("minimal");
        assert_eq!(c.poll_interval_ms, 1000);
        assert_eq!(c.log_file, "/var/log/fanctl/fanctl.jsonl");
        assert_eq!(c.hard_limit_c, 80.0);
        assert_eq!(c.gpus[0].max_duty, 100);
        assert_eq!(c.gpus[0].slew_limit, 10);
    }

    #[test]
    fn duplicate_anchor_rejected() {
        let e = Config::parse(r#"
[[gpu]]
match = "name:X"
points = [[40, 0], [40, 50]]
"#)
        .unwrap_err();
        assert!(e.contains("duplicate"), "{e}");
    }

    #[test]
    fn unknown_field_rejected() {
        let e = Config::parse(r#"
bogus = 1
[[gpu]]
match = "name:X"
points = [[40, 0]]
"#)
        .unwrap_err();
        assert!(e.contains("bogus"), "{e}");
    }

    #[test]
    fn bad_match_prefix_rejected() {
        let e = Config::parse(r#"
[[gpu]]
match = "serial:X"
points = [[40, 0]]
"#)
        .unwrap_err();
        assert!(e.contains("match"), "{e}");
    }

    #[test]
    fn no_gpus_rejected() {
        assert!(Config::parse("").is_err());
    }

    #[test]
    fn bad_policy_rejected() {
        let e = Config::parse(r#"
[[gpu]]
match = "name:X"
policy = "pids"
points = [[40, 0]]
"#)
        .unwrap_err();
        assert!(e.contains("pids"), "{e}");
    }

    #[test]
    fn pid_without_points_ok() {
        let c = Config::parse(r#"
[[gpu]]
match = "name:X"
policy = "pid"
"#)
        .expect("pid without points is valid");
        assert_eq!(c.gpus[0].pid_setpoint_c, 65.0);
        assert_eq!(c.gpus[0].pid_kp, 2.0);
        assert_eq!(c.gpus[0].pid_ki, 0.05);
        assert_eq!(c.gpus[0].pid_kd, 0.0);
        assert!(c.gpus[0].build_policy().is_ok());
    }

    #[test]
    fn pid_zero_gains_rejected() {
        let e = Config::parse(r#"
[[gpu]]
match = "name:X"
policy = "pid"
pid_kp = 0
pid_ki = 0
pid_kd = 0
"#)
        .unwrap_err();
        assert!(e.contains("non-zero"), "{e}");
    }

    #[test]
    fn pid_bad_setpoint_rejected() {
        let e = Config::parse(r#"
[[gpu]]
match = "name:X"
policy = "pid"
pid_setpoint_c = 200
"#)
        .unwrap_err();
        assert!(e.contains("pid_setpoint_c"), "{e}");
    }

    #[test]
    fn linear_still_requires_points() {
        let e = Config::parse(r#"
[[gpu]]
match = "name:X"
policy = "linear"
"#)
        .unwrap_err();
        assert!(e.contains("anchor"), "{e}");
    }

    #[test]
    fn load_missing_file_readable() {
        let e = Config::load("/nonexistent/fanctl.toml").unwrap_err();
        assert!(e.starts_with("read"), "{e}");
    }
}
