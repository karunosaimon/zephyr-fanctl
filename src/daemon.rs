//! Daemon (spec 02): poll loop, telemetry, optional /metrics, hot reload,
//! fail-safe vBIOS restore on clean shutdown.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::io::RawFd;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use nvml_wrapper::{
    enum_wrappers::device::TemperatureSensor,
    enums::device::FanControlPolicy,
    Nvml,
};

use crate::actuator::{self, ActuatorState, Params};
use crate::config::{Config, GpuCfg};
use crate::policy::Policy;

/// Wall clock, unix ms (telemetry timestamps).
pub fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Monotonic clock, ms (actuator timing).
pub fn mono_ms() -> u64 {
    let mut ts = unsafe { std::mem::zeroed::<libc::timespec>() };
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    (ts.tv_sec * 1000 + ts.tv_nsec / 1_000_000) as u64
}

fn file_mtime(path: &str) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

fn split_match(m: &str) -> Result<(Option<String>, Option<String>), String> {
    let (kind, value) = m
        .split_once(':')
        .ok_or_else(|| format!("match `{m}` must be `uuid:…` or `name:…`"))?;
    if (kind != "uuid" && kind != "name") || value.is_empty() {
        return Err(format!("match `{m}` must be `uuid:…` or `name:…`"));
    }
    if kind == "uuid" {
        Ok((Some(value.to_string()), None))
    } else {
        Ok((None, Some(value.to_string())))
    }
}

/// Resolve one config section to a GPU index (and check its fan exists).
fn resolve_gpu(nvml: &Nvml, g: &GpuCfg) -> Result<Option<u32>, String> {
    let (want_uuid, want_name) = split_match(&g.r#match)?;
    let n = nvml
        .device_count()
        .map_err(|e| format!("device_count: {e}"))?;
    for i in 0..n {
        let d = nvml
            .device_by_index(i)
            .map_err(|e| format!("device_by_index({i}): {e}"))?;
        let ok_uuid = match &want_uuid {
            Some(u) => d.uuid().map(|a| a == *u).unwrap_or(false),
            None => true,
        };
        let ok_name = match &want_name {
            Some(nm) => d.name().map(|a| a == *nm).unwrap_or(false),
            None => true,
        };
        if ok_uuid && ok_name {
            if g.fan >= d.num_fans().map_err(|e| format!("num_fans: {e}"))? {
                return Err(format!(
                    "fan {} does not exist (GPU has no fans)",
                    g.fan
                ));
            }
            return Ok(Some(i));
        }
    }
    Ok(None)
}

struct Slot {
    idx: u32,
    /// Kept for log correlation; not yet emitted in telemetry.
    #[allow(dead_code)]
    name: String,
    fan: u32,
    policy: Box<dyn Policy>,
    params: Params,
    state: ActuatorState,
    /// We switched this fan to manual (or found it in manual on takeover).
    owns: bool,
    last_perm_err_wall: Option<u64>,
    // Telemetry / metrics mirrors
    last_temp: Option<f64>,
    last_rpm: Option<u32>,
    write_errors: u64,
}

fn resolve_slots(nvml: &Nvml, cfg: &Config) -> Result<Vec<Slot>> {
    let mut slots = Vec::new();
    for g in &cfg.gpus {
        let idx = resolve_gpu(nvml, g)
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .with_context(|| format!("no GPU matches `{}`", g.r#match))?;
        let d = nvml.device_by_index(idx)?;
        let name = d.name()?.to_string();
        let policy = g
            .build_policy()
            .map_err(|e| anyhow::anyhow!("build policy for {}: {e}", g.r#match))?;
        let in_manual =
            d.fan_control_policy(g.fan)? == FanControlPolicy::Manual;
        let current_duty = d.fan_speed(g.fan)? as u8;
        eprintln!(
            "fanctl: GPU {idx} {name} — fan {}, {} policy ({} anchors), hard limit {} C, \
             current duty {}% ({})",
            g.fan,
            policy.name(),
            g.points.len(),
            g.hard_limit(cfg.hard_limit_c),
            current_duty,
            if in_manual { "manual" } else { "vBIOS" },
        );
        slots.push(Slot {
            idx,
            name,
            fan: g.fan,
            policy,
            params: Params {
                min_duty: g.min_duty,
                max_duty: g.max_duty,
                slew_limit: g.slew_limit,
                deadband: g.deadband,
                hard_limit_c: g.hard_limit(cfg.hard_limit_c),
                stuck_rpm_floor: g.stuck_rpm_floor,
            },
            // Take over with the duty the card is currently commanded at.
            state: ActuatorState {
                last_applied: Some(current_duty),
                ..Default::default()
            },
            owns: in_manual,
            last_perm_err_wall: None,
            last_temp: None,
            last_rpm: None,
            write_errors: 0,
        });
    }
    Ok(slots)
}

/// SIGINT/SIGTERM via signalfd, waited on with millisecond-precision select.
/// Must be constructed before any other thread is spawned (see `run`).
pub struct Signals {
    fd: RawFd,
}

impl Signals {
    pub fn new() -> Self {
        let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
        unsafe {
            libc::sigemptyset(&mut set);
            libc::sigaddset(&mut set, libc::SIGINT);
            libc::sigaddset(&mut set, libc::SIGTERM);
            libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        let fd = unsafe {
            libc::signalfd(-1, &set, libc::SFD_NONBLOCK | libc::SFD_CLOEXEC)
        };
        assert!(fd >= 0, "signalfd failed");
        Self { fd }
    }

    /// Wait up to `timeout_ms`; true if a signal arrived.
    pub fn wait(&self, timeout_ms: u64) -> bool {
        let mut fds = unsafe { std::mem::zeroed::<libc::fd_set>() };
        unsafe {
            libc::FD_ZERO(&mut fds);
            libc::FD_SET(self.fd, &mut fds);
        }
        let mut tv = libc::timeval {
            tv_sec: (timeout_ms / 1000) as i64,
            tv_usec: ((timeout_ms % 1000) * 1000) as i64,
        };
        let ready = unsafe {
            libc::select(self.fd + 1, &mut fds, std::ptr::null_mut(), std::ptr::null_mut(), &mut tv)
        };
        if ready <= 0 {
            return false;
        }
        let mut info = unsafe { std::mem::zeroed::<libc::signalfd_siginfo>() };
        let n = unsafe {
            libc::read(
                self.fd,
                std::ptr::addr_of_mut!(info).cast(),
                std::mem::size_of::<libc::signalfd_siginfo>(),
            )
        };
        n >= 0
    }
}

/// JSONL telemetry writer with single-backup rotation.
struct Log {
    path: PathBuf,
    file: std::fs::File,
    size: u64,
}

const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;

impl Log {
    fn open(path: &str) -> Result<Self> {
        let p = PathBuf::from(path);
        if let Some(dir) = p.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("create log dir {}", dir.display()))?;
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&p)
            .with_context(|| format!("open log {}", p.display()))?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self { path: p, file, size })
    }

    fn line(&mut self, json: &str) {
        if self.size + json.len() as u64 > MAX_LOG_BYTES {
            let old = PathBuf::from(format!("{}.1", self.path.display()));
            let _ = std::fs::remove_file(&old);
            if let Err(e) = std::fs::rename(&self.path, &old) {
                eprintln!("fanctl: log rotation failed: {e}");
            }
            match std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
                Ok(f) => {
                    self.file = f;
                    self.size = 0;
                }
                Err(e) => {
                    eprintln!("fanctl: reopen log failed: {e}");
                    return;
                }
            }
        }
        let _ = writeln!(self.file, "{json}");
        self.size += json.len() as u64 + 1;
    }
}

/// Optional plain-text /metrics endpoint (std TcpListener, no framework).
struct Metrics {
    lines: Arc<Mutex<Vec<String>>>,
}

impl Metrics {
    fn start(addr: &str) -> Option<Self> {
        let addr = addr.to_string();
        let listener = match TcpListener::bind(&addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("fanctl: metrics bind {addr} failed: {e}");
                return None;
            }
        };
        let lines: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let shared = lines.clone();
        std::thread::spawn(move || {
            eprintln!("fanctl: metrics listening on {addr}");
            for stream in listener.incoming() {
                if let Ok(s) = stream {
                    let shared = shared.clone();
                    std::thread::spawn(move || {
                        let _ = serve_metrics(s, &shared);
                    });
                }
            }
        });
        Some(Self { lines })
    }

    fn update(&self, lines: Vec<String>) {
        if let Ok(mut v) = self.lines.lock() {
            *v = lines;
        }
    }
}

fn serve_metrics(mut stream: std::net::TcpStream, shared: &Arc<Mutex<Vec<String>>>) -> std::io::Result<()> {
    let mut buf = [0u8; 1024];
    let mut got = 0usize;
    loop {
        match stream.read(&mut buf[got..]) {
            Ok(0) => break,
            Ok(n) => {
                got += n;
                if got >= 512 || buf[got.saturating_sub(4)..got].ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let body = shared.lock().unwrap().join("\n");
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}\n",
        body.len(),
        body
    );
    stream.write_all(resp.as_bytes())?;
    stream.flush()
}

fn metric_lines(slots: &[Slot]) -> Vec<String> {
    let mut v = Vec::new();
    for s in slots {
        v.push(format!(
            "fanctl_gpu_temp_c{{gpu=\"{}\"}} {}",
            s.idx,
            s.last_temp.unwrap_or(0.0)
        ));
        v.push(format!(
            "fanctl_gpu_fan_duty_percent{{gpu=\"{}\"}} {}",
            s.idx,
            s.state.last_applied.unwrap_or(0)
        ));
        v.push(format!(
            "fanctl_gpu_fan_rpm{{gpu=\"{}\"}} {}",
            s.idx,
            s.last_rpm.unwrap_or(0)
        ));
    }
    v.push(format!(
        "fanctl_write_errors_total {}",
        slots.iter().map(|s| s.write_errors).sum::<u64>()
    ));
    v
}

fn telemetry_line(
    s: &Slot,
    wall: u64,
    temp: Option<f64>,
    target: Option<u8>,
    event: Option<String>,
) -> String {
    serde_json::json!({
        "t": wall,
        "gpu": s.idx,
        "fan": s.fan,
        "temp_c": temp,
        "duty_target": target,
        "duty_applied": s.state.last_applied,
        "rpm": s.last_rpm,
        "event": event,
    })
    .to_string()
}

fn poll_gpu(nvml: &Nvml, s: &mut Slot, now_ms: u64, log: &mut Log) {
    let mut d = match nvml.device_by_index(s.idx) {
        Ok(d) => d,
        Err(e) => {
            log.line(&telemetry_line(s, wall_ms(), None, None, Some("gpu_lost".into())));
            eprintln!("fanctl: GPU {}: {e}", s.idx);
            return;
        }
    };
    let temp = match d.temperature(TemperatureSensor::Gpu) {
        Ok(t) => t as f64,
        Err(_) => {
            log.line(&telemetry_line(s, wall_ms(), None, None, Some("gpu_lost".into())));
            return;
        }
    };
    let rpm = d.fan_speed_rpm(s.fan).unwrap_or(0);
    s.last_temp = Some(temp);
    s.last_rpm = Some(rpm);

    let prev = (s.state.last_applied, s.state.last_write_ms);
    let st = actuator::step(&mut s.state, now_ms, temp, rpm, s.policy.as_mut(), &s.params);
    let mut ev = st.event.map(|e| e.as_str().to_string());

    if let Some(duty) = st.applied {
        match d.set_fan_speed(s.fan, duty as u32) {
            Ok(()) => s.owns = true,
            Err(e) => {
                // Write failed (typically permission): roll state back, keep
                // running read-only, report at most once per 30 s. The
                // telemetry line must reflect reality, not intent.
                s.state.last_applied = prev.0;
                s.state.last_write_ms = prev.1;
                s.write_errors += 1;
                ev = Some("perm_error".into());
                let wall = wall_ms();
                if s
                    .last_perm_err_wall
                    .map(|t| wall - t >= 30_000)
                    .unwrap_or(true)
                {
                    s.last_perm_err_wall = Some(wall);
                    log.line(&format!(
                        "{}",
                        serde_json::json!({
                            "t": wall,
                            "gpu": s.idx,
                            "fan": s.fan,
                            "temp_c": temp,
                            "duty_target": st.target,
                            "duty_applied": s.state.last_applied,
                            "rpm": rpm,
                            "event": "perm_error",
                            "msg": e.to_string(),
                        })
                    ));
                    eprintln!("fanctl: GPU {} fan {}: write failed: {e}", s.idx, s.fan);
                }
            }
        }
    }

    log.line(&telemetry_line(s, wall_ms(), Some(temp), Some(st.target), ev));
}

/// `fanctl daemon` entry point.
pub fn run(cfg: Config, path: &str) -> Result<()> {
    // Must run before NVML init: signal masks are per-thread. NVML and the
    // metrics thread spawn after this point inherit the blocked mask; any
    // thread existing before it keeps SIGTERM at default action and would
    // kill the process without our cleanup (measured 2026-11-26).
    let signals = Signals::new();
    let nvml = Nvml::init()
        .context("NVML init failed — is the NVIDIA driver loaded (try nvidia-smi)?")?;
    let mut cfg = cfg;
    let mut slots = resolve_slots(&nvml, &cfg)?;
    if slots.is_empty() {
        bail!("no GPUs configured");
    }
    let mut log = Log::open(&cfg.log_file)?;
    let metrics = if cfg.metrics_addr.is_empty() {
        None
    } else {
        Metrics::start(&cfg.metrics_addr)
    };
    let mut last_mtime = file_mtime(path);
    let start_wall = wall_ms();
    eprintln!(
        "fanctl: daemon starting — {} GPU(s), poll {} ms, log {}",
        slots.len(),
        cfg.poll_interval_ms,
        cfg.log_file,
    );
    log.line(&serde_json::json!({
        "t": start_wall,
        "gpu": null,
        "event": "start",
        "poll_interval_ms": cfg.poll_interval_ms,
    })
    .to_string());

    loop {
        // Hot reload: re-read on mtime change; keep last good config on error.
        if let Some(mt) = file_mtime(path) {
            if Some(mt) != last_mtime {
                last_mtime = Some(mt);
                match std::fs::read_to_string(path) {
                    Ok(text) => match Config::parse(&text) {
                        Ok(new) => match resolve_slots(&nvml, &new) {
                            Ok(s) => {
                                cfg = new;
                                slots = s;
                                eprintln!("fanctl: config reloaded");
                                log.line(&serde_json::json!({
                                    "t": wall_ms(),
                                    "gpu": null,
                                    "event": "config_reloaded",
                                })
                                .to_string());
                            }
                            Err(e) => {
                                eprintln!("fanctl: reload rejected: {e} — keeping last config");
                                log.line(&serde_json::json!({
                                    "t": wall_ms(),
                                    "gpu": null,
                                    "event": "config_error",
                                    "msg": e.to_string(),
                                })
                                .to_string());
                            }
                        },
                        Err(e) => {
                            eprintln!("fanctl: reload parse failed: {e} — keeping last config");
                            log.line(&serde_json::json!({
                                "t": wall_ms(),
                                "gpu": null,
                                "event": "config_error",
                                "msg": e.to_string(),
                            })
                            .to_string());
                        }
                    },
                    Err(e) => {
                        eprintln!("fanctl: reload read failed: {e} — keeping last config");
                        log.line(&serde_json::json!({
                            "t": wall_ms(),
                            "gpu": null,
                            "event": "config_error",
                            "msg": e.to_string(),
                        })
                        .to_string());
                    }
                }
            }
        }

        let now = mono_ms();
        let got_signal = signals.wait(cfg.poll_interval_ms);

        for s in &mut slots {
            poll_gpu(&nvml, s, now, &mut log);
        }

        if let Some(m) = metrics.as_ref() {
            m.update(metric_lines(&slots));
        }

        if got_signal {
            eprintln!("fanctl: shutdown signal received — restoring vBIOS auto");
            break;
        }
    }

    // Fail-safe: restore vBIOS control on every fan we own.
    for s in &slots {
        if !s.owns {
            continue;
        }
        let mut d = match nvml.device_by_index(s.idx) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("fanctl: restore GPU {idx}: {e}", idx = s.idx);
                continue;
            }
        };
        match d.set_default_fan_speed(s.fan) {
            Ok(()) => eprintln!(
                "fanctl: GPU {} fan {} restored to vBIOS auto",
                s.idx, s.fan
            ),
            Err(e) => eprintln!("fanctl: restore GPU {} fan {} FAILED: {e}", s.idx, s.fan),
        }
    }
    log.line(&serde_json::json!({
        "t": wall_ms(),
        "gpu": null,
        "event": "shutdown",
    })
    .to_string());
    eprintln!("fanctl: stopped");
    Ok(())
}

/// `fanctl check` entry point: validate config against the live hardware.
pub fn check(cfg: &Config) -> Result<()> {
    let nvml = Nvml::init()
        .context("NVML init failed — is the NVIDIA driver loaded (try nvidia-smi)?")?;
    let mut ok = true;
    for (i, g) in cfg.gpus.iter().enumerate() {
        match resolve_gpu(&nvml, g) {
            Ok(Some(idx)) => {
                let d = nvml.device_by_index(idx)?;
                println!(
                    "OK   [[gpu]] #{}: {} (index {}), fan {}, {} policy, {} anchors",
                    i,
                    d.name()?,
                    idx,
                    g.fan,
                    g.policy,
                    g.points.len(),
                );
            }
            Ok(None) => {
                eprintln!("FAIL [[gpu]] #{}: no GPU matches `{}`", i, g.r#match);
                ok = false;
            }
            Err(e) => {
                eprintln!("FAIL [[gpu]] #{}: {e}", i);
                ok = false;
            }
        }
    }
    let euid = unsafe { libc::geteuid() };
    if euid == 0 {
        println!("OK   write access: running as root");
    } else {
        eprintln!("FAIL write access: euid {euid} — fan writes will fail");
        ok = false;
    }
    if ok {
        Ok(())
    } else {
        bail!("fanctl check: failed")
    }
}
