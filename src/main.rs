use fanctl::{config, daemon, util};

use anyhow::{anyhow, bail, Context, Result};
use nvml_wrapper::{
    enum_wrappers::device::TemperatureSensor,
    enums::device::FanControlPolicy,
    Device, Nvml,
};

const USAGE: &str = "\
fanctl — NVML GPU fan controller

Usage:
  fanctl list
  fanctl status --gpu <idx>
  fanctl set --gpu <idx> --duty <0..=100> [--fan <n>|--all] [--dry-run]
  fanctl auto --gpu <idx> [--fan <n>|--all] [--dry-run]
  fanctl check --config <path>
  fanctl daemon --config <path>

Fan selection: default fan 0; --fan <n> picks another index, --all targets
every fan (some cards idle their extra fans by vBIOS).

`check` validates the config against the live GPUs and write permission
without changing anything. `daemon` runs the control loop (systemd); on
SIGTERM/SIGINT it restores vBIOS auto control.

Note: `set` and `auto` require root (or a user with NVML write permission);
they switch the card to manual fan control / back to vBIOS control.";

#[derive(Default)]
struct Opts {
    gpu: Option<usize>,
    duty: Option<u8>,
    fan: Option<u32>,
    all: bool,
    dry: bool,
    config: Option<String>,
}

fn parse_opts(args: &[String]) -> Result<Opts> {
    let mut o = Opts::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--gpu" => {
                i += 1;
                let v = args.get(i).context("--gpu requires a value")?;
                o.gpu = Some(v.parse().context("invalid GPU index")?);
            }
            "--duty" => {
                i += 1;
                let v = args.get(i).context("--duty requires a value")?;
                let p: u32 = v.parse().context("invalid duty")?;
                if p > 100 {
                    bail!("duty out of range: 0..=100");
                }
                o.duty = Some(p as u8);
            }
            "--fan" => {
                i += 1;
                let v = args.get(i).context("--fan requires a value")?;
                o.fan = Some(v.parse().context("invalid fan index")?);
            }
            "--all" => o.all = true,
            "--dry-run" => o.dry = true,
            "--config" => {
                i += 1;
                let v = args.get(i).context("--config requires a path")?;
                o.config = Some(v.to_string());
            }
            other => bail!("unknown option {other}"),
        }
        i += 1;
    }
    Ok(o)
}

fn policy_str(p: FanControlPolicy) -> &'static str {
    match p {
        FanControlPolicy::Manual => "manual",
        FanControlPolicy::TemperatureContinousSw => "auto (vBIOS)",
    }
}

fn device<'a>(nvml: &'a Nvml, idx: usize) -> Result<Device<'a>> {
    nvml.device_by_index(idx as u32)
        .with_context(|| format!("no GPU at index {idx}"))
}

/// Fans to act on: default fan 0, `--fan <n>` a single index, `--all` every fan.
fn fan_list(d: &Device, o: &Opts) -> Result<Vec<u32>> {
    let n = d.num_fans()?;
    if n == 0 {
        bail!("no controllable fans on this GPU");
    }
    if o.all {
        Ok((0..n).collect())
    } else {
        let f = o.fan.unwrap_or(0);
        if f >= n {
            bail!("fan {f} does not exist (this GPU has {n} fan(s))");
        }
        Ok(vec![f])
    }
}

fn describe(d: &Device, idx: usize) -> Result<()> {
    println!("{idx}: {} [{}]", d.name()?, d.uuid()?);
    let temp = d.temperature(TemperatureSensor::Gpu)?;
    println!("    gpu temp : {temp} C");
    let n = d.num_fans()?;
    if n == 0 {
        println!("    no fans (manual fan control not supported on this card)");
        return Ok(());
    }
    for f in 0..n {
        let duty = d.fan_speed(f)?;
        let rpm = d.fan_speed_rpm(f)?;
        let pol = policy_str(d.fan_control_policy(f)?);
        println!("    fan {f}    : {duty:>3}%  {rpm:>5} rpm  policy: {pol}");
    }
    Ok(())
}

fn cmd_list(nvml: &Nvml) -> Result<()> {
    let n = nvml.device_count()?;
    if n == 0 {
        println!("no GPUs found");
        return Ok(());
    }
    for idx in 0..n as usize {
        describe(&device(nvml, idx)?, idx)?;
        println!();
    }
    Ok(())
}

fn cmd_status(nvml: &Nvml, o: &Opts) -> Result<()> {
    let idx = o.gpu.context("--gpu <idx> is required")?;
    describe(&device(nvml, idx)?, idx)
}

fn cmd_set(nvml: &Nvml, o: &Opts) -> Result<()> {
    let idx = o.gpu.context("--gpu <idx> is required")?;
    let duty = util::clamp_duty(o.duty.context("--duty <0..=100> is required")? as f64);
    let mut d = device(nvml, idx)?;
    let fans = fan_list(&d, o)?;
    let sel = fans
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if o.dry {
        println!(
            "dry-run: would apply duty {duty}% to fan(s) {sel} on {} (policy switches to manual)",
            d.name()?
        );
        return Ok(());
    }
    // set_fan_speed implicitly switches the fan's policy to manual.
    for &f in &fans {
        d.set_fan_speed(f, duty as u32)
            .with_context(|| format!("fan {f}: permission denied? run as root"))?;
    }
    for &f in &fans {
        let rpm = d.fan_speed_rpm(f)?;
        let pol = policy_str(d.fan_control_policy(f)?);
        println!("fan {f}: duty {duty}% applied, readback {rpm} rpm (policy: {pol})");
    }
    println!("NOTE: selected fan(s) are now in manual mode; use `fanctl auto --gpu {idx}` to restore vBIOS control.");
    Ok(())
}

fn cmd_auto(nvml: &Nvml, o: &Opts) -> Result<()> {
    let idx = o.gpu.context("--gpu <idx> is required")?;
    let mut d = device(nvml, idx)?;
    let fans = fan_list(&d, o)?;
    let sel = fans
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    if o.dry {
        println!("dry-run: would restore default (vBIOS) fan control on fan(s) {sel} of {}", d.name()?);
        return Ok(());
    }
    for &f in &fans {
        d.set_default_fan_speed(f)
            .with_context(|| format!("fan {f}: permission denied? run as root"))?;
    }
    println!("restored default (vBIOS) fan control on fan(s) {sel} of {}", d.name()?);
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("{USAGE}");
        return Err(anyhow!("missing subcommand"));
    }
    match args[1].as_str() {
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        "daemon" => {
            let o = parse_opts(&args[2..])?;
            let path = o.config.context("--config <path> is required")?;
            let cfg =
                config::Config::load(&path).map_err(|e| anyhow!("config: {e}"))?;
            daemon::run(cfg, &path)
        }
        "check" => {
            let o = parse_opts(&args[2..])?;
            let path = o.config.context("--config <path> is required")?;
            let cfg =
                config::Config::load(&path).map_err(|e| anyhow!("config: {e}"))?;
            daemon::check(&cfg)
        }
        _ => {
            let nvml = Nvml::init().context(
                "NVML init failed — is the NVIDIA driver loaded (try nvidia-smi)?",
            )?;
            match args[1].as_str() {
                "list" => cmd_list(&nvml),
                "status" => cmd_status(&nvml, &parse_opts(&args[2..])?),
                "set" => cmd_set(&nvml, &parse_opts(&args[2..])?),
                "auto" => cmd_auto(&nvml, &parse_opts(&args[2..])?),
                other => {
                    eprintln!("unknown subcommand {other}\n\n{USAGE}");
                    std::process::exit(2);
                }
            }
        }
    }
}
