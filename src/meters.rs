//! The power the computer draws: the whole of it where something meters
//! that, and its parts where only they are metered.
//!
//! What is read depends on the system, and much of it only where the
//! hardware has a meter and the system lets an app read it:
//!
//! - Linux: the processor's energy meter (Intel's and AMD's RAPL, through
//!   powercap), which most systems let only the administrator read; power
//!   sensors in hwmon, such as AMD graphics cards'; the battery's own
//!   reading of how fast it is running down; and NVIDIA graphics cards,
//!   through the tool their driver comes with.
//! - macOS: the System Management Controller's reading of the whole
//!   computer's power, and the battery's current and voltage.
//! - Windows: the battery's rate of discharge; the processor's energy
//!   meter and a meter of the whole computer, where Windows offers them as
//!   performance counters; what HWiNFO shares while it runs; and NVIDIA
//!   graphics cards.
//!
//! Virtual machines have none of these, as a rule.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

/// What part of the computer a reading is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Part {
    /// All of it.
    System,
    Processor,
    /// The processor's cores alone, which its package figure includes.
    Cores,
    Graphics,
    Memory,
}

impl Part {
    pub fn name(self) -> &'static str {
        match self {
            Part::System => "Whole computer",
            Part::Processor => "Processor",
            Part::Cores => "Processor cores",
            Part::Graphics => "Graphics",
            Part::Memory => "Memory",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Part::System => "system",
            Part::Processor => "processor",
            Part::Cores => "cores",
            Part::Graphics => "graphics",
            Part::Memory => "memory",
        }
    }
}

/// One reading of power.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub part: Part,
    /// What it is of, as it is shown: "Processor package 0", a card's name.
    pub name: String,
    /// Where it came from: "RAPL", "nvidia-smi", "HWiNFO".
    pub origin: String,
    pub watts: f32,
    /// Read from a meter, or worked out from other figures.
    pub measured: bool,
    /// Whether it is in addition to the other parts, and so counts to their
    /// sum: a processor's cores, or its built-in graphics, are already in
    /// its package figure.
    pub counted: bool,
}

/// What the battery is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charge {
    /// Running the computer.
    Discharging,
    Charging,
    Full,
    /// Plugged in, and neither charging nor running down.
    Idle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Battery {
    pub percent: Option<f32>,
    pub charge: Charge,
    /// How fast it is running down or charging, in watts.
    pub watts: Option<f32>,
    /// How long it will last, where the system says.
    pub minutes_left: Option<u32>,
}

/// Everything read of the computer's power at one time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reading {
    pub sources: Vec<Source>,
    pub battery: Option<Battery>,
    /// What could not be read, and why, as the page says it.
    pub missing: Vec<String>,
    /// Seconds since the reading before.
    pub secs: f32,
}

/// The most that can be said of the whole computer's power.
#[derive(Clone, Debug, PartialEq)]
pub struct Total {
    pub watts: f32,
    /// All of the computer, or only the parts that are metered.
    pub whole: bool,
    /// Where the figure comes from, as the page says it.
    pub from: String,
}

impl Reading {
    /// The whole computer's power where something meters it (a system
    /// meter, or the battery while it runs the computer); otherwise the
    /// sum of the parts that are metered, which is less than the whole.
    pub fn total(&self) -> Option<Total> {
        if let Some(s) = self.sources.iter().find(|s| s.part == Part::System) {
            return Some(Total { watts: s.watts, whole: true, from: s.origin.clone() });
        }
        if let Some(Battery { charge: Charge::Discharging, watts: Some(w), .. }) = &self.battery {
            return Some(Total { watts: *w, whole: true, from: "The battery's discharge".into() });
        }
        let parts: Vec<&Source> = self.sources.iter().filter(|s| s.counted).collect();
        if parts.is_empty() {
            return None;
        }
        let mut names: Vec<&str> = vec![];
        for p in &parts {
            let name = p.part.name();
            if !names.contains(&name) {
                names.push(name);
            }
        }
        Some(Total { watts: parts.iter().map(|s| s.watts).sum(), whole: false, from: format!("{} only", and_list(&names)) })
    }

    /// The processor's power: every package, added up.
    pub fn processor(&self) -> Option<f32> {
        self.part(Part::Processor)
    }

    fn part(&self, part: Part) -> Option<f32> {
        let of: Vec<f32> = self.sources.iter().filter(|s| s.part == part).map(|s| s.watts).collect();
        (!of.is_empty()).then(|| of.iter().sum())
    }

    /// Whether anything at all was read.
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.battery.is_none()
    }
}

/// "Processor, graphics and memory".
fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [rest @ .., last] => {
            let rest: Vec<String> = rest.iter().enumerate().map(|(i, n)| if i == 0 { (*n).to_owned() } else { n.to_lowercase() }).collect();
            format!("{} and {}", rest.join(", "), last.to_lowercase())
        }
    }
}

/// Power from two readings of an energy count in microjoules, `secs`
/// apart. A count that has gone past `range` starts again from nothing.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn between(before: u64, after: u64, range: u64, secs: f64) -> Option<f32> {
    if secs <= 0.0 {
        return None;
    }
    let used = if after >= before {
        after - before
    } else if range > before {
        range - before + after
    } else {
        return None;
    };
    Some((used as f64 / 1e6 / secs) as f32)
}

/// Energy counts from one reading to the next, to give power.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Default)]
pub struct Counters {
    last: HashMap<String, (u64, Instant)>,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl Counters {
    /// The power `key` drew since it was last counted; `None` the first time.
    pub fn watts(&mut self, key: &str, micro_joules: u64, range: u64, now: Instant) -> Option<f32> {
        let before = self.last.insert(key.to_owned(), (micro_joules, now));
        let (count, at) = before?;
        between(count, micro_joules, range, now.duration_since(at).as_secs_f64())
    }
}

/// A powercap zone: the processor's energy meter, or a part of it.
#[derive(Clone, Debug, PartialEq)]
pub struct Zone {
    /// Its directory's name: `intel-rapl:0`, `intel-rapl:0:1`.
    pub key: String,
    /// What the kernel calls it: `package-0`, `core`, `psys`.
    pub name: String,
    /// Its count in microjoules, if it could be read.
    pub energy: Option<u64>,
    pub range: u64,
}

/// The powercap zones under `root` (`/sys/class/powercap`). The same
/// package is often there twice, through the processor's registers and
/// through memory-mapped ones: the first of them is kept.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn zones(root: &Path) -> Vec<Zone> {
    let Ok(dir) = std::fs::read_dir(root) else { return vec![] };
    let mut keys: Vec<String> = dir.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|k| k.contains("rapl")).collect();
    // Registers before memory-mapped ones, a package before its parts.
    keys.sort_by_key(|k| (k.contains("mmio"), k.clone()));
    let mut out: Vec<Zone> = vec![];
    for key in keys {
        let at = root.join(&key);
        let Ok(name) = std::fs::read_to_string(at.join("name")) else { continue };
        let name = name.trim().to_owned();
        // A part is known by its package and its name.
        let package = key.split(':').nth(1).unwrap_or("").to_owned();
        if out.iter().any(|z| z.name == name && z.key.split(':').nth(1).unwrap_or("") == package) {
            continue;
        }
        let number = |file: &str| std::fs::read_to_string(at.join(file)).ok().and_then(|t| t.trim().parse::<u64>().ok());
        out.push(Zone { key, name, energy: number("energy_uj"), range: number("max_energy_range_uj").unwrap_or(0) });
    }
    out
}

/// What a RAPL zone is of, by the kernel's name for it, and whether it is
/// in addition to the package.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn zone_part(name: &str) -> Option<(Part, String, bool)> {
    Some(match name {
        "psys" => (Part::System, "Whole platform".into(), false),
        "dram" => (Part::Memory, "Memory".into(), true),
        "core" => (Part::Cores, "Processor cores".into(), false),
        "uncore" => (Part::Graphics, "Built-in graphics".into(), false),
        n if n.starts_with("package-") => (Part::Processor, format!("Processor package {}", &n["package-".len()..]), true),
        _ => return None,
    })
}

/// Power sensors in hwmon, under `root` (`/sys/class/hwmon`), in watts:
/// AMD graphics cards, and the processor on some AMD boards.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn hwmon(root: &Path) -> Vec<Source> {
    let Ok(dir) = std::fs::read_dir(root) else { return vec![] };
    let mut chips: Vec<_> = dir.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    chips.sort();
    let mut out = vec![];
    for chip in chips {
        let Ok(name) = std::fs::read_to_string(chip.join("name")) else { continue };
        let name = name.trim().to_owned();
        let part = match name.as_str() {
            "amdgpu" | "radeon" | "nouveau" | "i915" | "xe" => Part::Graphics,
            "zenpower" | "amd_energy" | "fam15h_power" => Part::Processor,
            // A battery's or a charger's, which the battery's own reading has.
            _ => continue,
        };
        for n in 1..=8 {
            // The average over a moment where there is one; otherwise the moment's.
            let micro = ["average", "input"].iter().find_map(|kind| std::fs::read_to_string(chip.join(format!("power{n}_{kind}"))).ok()?.trim().parse::<u64>().ok());
            let Some(micro) = micro else { continue };
            let label = std::fs::read_to_string(chip.join(format!("power{n}_label"))).map(|l| l.trim().to_owned()).unwrap_or_default();
            let shown = match (part, label.is_empty()) {
                (Part::Graphics, _) => format!("Graphics card ({name})"),
                (_, false) => format!("Processor, {label}"),
                _ => "Processor".into(),
            };
            out.push(Source { part, name: shown, origin: format!("hwmon {name}"), watts: micro as f32 / 1e6, measured: true, counted: true });
            // One figure a card: its first is the whole of it.
            break;
        }
    }
    out
}

/// The battery, from `root` (`/sys/class/power_supply`): how full, what it
/// is doing, and how fast.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn linux_battery(root: &Path) -> Option<Battery> {
    let mut supplies: Vec<_> = std::fs::read_dir(root).ok()?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    supplies.sort();
    let read = |at: &Path, file: &str| std::fs::read_to_string(at.join(file)).ok().map(|t| t.trim().to_owned());
    // A laptop's own battery, not a mouse's.
    let at = supplies.into_iter().find(|s| read(s, "type").as_deref() == Some("Battery") && read(s, "scope").as_deref() != Some("Device"))?;
    let number = |file: &str| read(&at, file).and_then(|t| t.parse::<i64>().ok());
    let charge = match read(&at, "status").as_deref() {
        Some("Discharging") => Charge::Discharging,
        Some("Charging") => Charge::Charging,
        Some("Full") => Charge::Full,
        _ => Charge::Idle,
    };
    // Microwatts, or microamps by microvolts; some report the rate as negative.
    let watts = number("power_now").map(|uw| uw.unsigned_abs() as f64 / 1e6).or_else(|| Some(number("current_now")?.unsigned_abs() as f64 * number("voltage_now")?.unsigned_abs() as f64 / 1e12)).map(|w| w as f32).filter(|w| *w > 0.0);
    let percent = number("capacity").map(|p| p as f32);
    // Hours left, from what is left and how fast it is going.
    let left = number("energy_now").zip(number("power_now")).or_else(|| number("charge_now").zip(number("current_now")));
    let minutes_left = match (charge, left) {
        (Charge::Discharging, Some((now, rate))) if rate != 0 => Some((now.unsigned_abs() as f64 / rate.unsigned_abs() as f64 * 60.0) as u32),
        _ => None,
    };
    Some(Battery { percent, charge, watts, minutes_left })
}

/// What `nvidia-smi --query-gpu=name,power.draw --format=csv,noheader,nounits`
/// answers, a card to a line.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn nvidia(answer: &str) -> Vec<Source> {
    answer
        .lines()
        .filter_map(|line| {
            let (name, watts) = line.rsplit_once(',')?;
            let watts = watts.trim().parse::<f32>().ok().filter(|w| (0.0..2000.0).contains(w))?;
            Some(Source { part: Part::Graphics, name: name.trim().to_owned(), origin: "nvidia-smi".into(), watts, measured: true, counted: true })
        })
        .collect()
}

/// The battery as `ioreg -rn AppleSmartBattery` describes it on a Mac.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn ioreg_battery(text: &str) -> Option<Battery> {
    let value = |key: &str| -> Option<&str> {
        let wanted = format!("\"{key}\" = ");
        text.lines().find_map(|l| l.trim().strip_prefix(&wanted)).map(str::trim)
    };
    let number = |key: &str| -> Option<i64> {
        // Negative numbers are written as the unsigned 64-bit number they are.
        let v = value(key)?;
        v.parse::<i64>().ok().or_else(|| v.parse::<u64>().ok().map(|u| u as i64))
    };
    let yes = |key: &str| value(key) == Some("Yes");
    value("Voltage")?;
    let (external, charging, full) = (yes("ExternalConnected"), yes("IsCharging"), yes("FullyCharged"));
    let charge = if charging {
        Charge::Charging
    } else if !external {
        Charge::Discharging
    } else if full {
        Charge::Full
    } else {
        Charge::Idle
    };
    let watts = number("InstantAmperage").or_else(|| number("Amperage")).zip(number("Voltage")).map(|(ma, mv)| (ma.unsigned_abs() as f64 * mv.unsigned_abs() as f64 / 1e6) as f32).filter(|w| *w > 0.0);
    // Apple silicon gives the charge in percent; Intel Macs in mAh, of the most.
    let percent = match (number("CurrentCapacity"), number("MaxCapacity")) {
        (Some(now), Some(max)) if max > 0 => Some((now as f32 / max as f32 * 100.0).clamp(0.0, 100.0)),
        _ => None,
    };
    // 65535 means it is still working it out.
    let minutes_left = number("TimeRemaining").filter(|m| charge == Charge::Discharging && *m > 0 && *m < 65535).map(|m| m as u32);
    Some(Battery { percent, charge, watts, minutes_left })
}

/// The battery as Windows' `SYSTEM_BATTERY_STATE` has it. The rate is in
/// milliwatts, below nothing while it runs down; capacities in milliwatt
/// hours; the time left in seconds, or all ones while not known.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(windows), allow(dead_code))]
pub fn windows_battery(present: bool, ac: bool, charging: bool, discharging: bool, remaining: u32, max: u32, rate: i32, secs_left: u32) -> Option<Battery> {
    if !present {
        return None;
    }
    let charge = if discharging {
        Charge::Discharging
    } else if charging {
        Charge::Charging
    } else if ac && max > 0 && remaining >= max {
        Charge::Full
    } else {
        Charge::Idle
    };
    let watts = (rate != 0 && rate != i32::MIN).then(|| rate.unsigned_abs() as f32 / 1000.0).filter(|w| *w < 1000.0);
    let percent = (max > 0).then(|| (remaining as f32 / max as f32 * 100.0).clamp(0.0, 100.0));
    let minutes_left = (discharging && secs_left != u32::MAX && secs_left > 0).then_some(secs_left / 60);
    Some(Battery { percent, charge, watts, minutes_left })
}

/// What an instance of Windows' Energy Meter counters is of.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn meter_part(instance: &str) -> Option<(Part, String, bool)> {
    let i = instance.to_ascii_uppercase();
    Some(if i.ends_with("_PKG") {
        (Part::Processor, "Processor package".into(), true)
    } else if i.ends_with("_PP0") {
        (Part::Cores, "Processor cores".into(), false)
    } else if i.ends_with("_PP1") {
        (Part::Graphics, "Built-in graphics".into(), false)
    } else if i.ends_with("_DRAM") {
        (Part::Memory, "Memory".into(), true)
    } else if i.ends_with("_PSYS") || i.contains("PLATFORM") {
        (Part::System, "Whole platform".into(), false)
    } else {
        return None;
    })
}

/// The power readings among what HWiNFO shares: the processor package's,
/// each graphics card's, and the whole system's where a sensor gives it.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn hwinfo(shared: &[crate::hwinfo::Shared]) -> Vec<Source> {
    let mut out: Vec<Source> = vec![];
    for r in shared.iter().filter(|r| r.what == crate::hwinfo::What::Power) {
        let (s, l) = (r.sensor.to_lowercase(), r.label.to_lowercase());
        let watts = r.value as f32;
        if !(0.0..5000.0).contains(&watts) {
            continue;
        }
        let (part, counted) = if l.contains("limit") || l.contains("tdp") || l.contains("pl1") || l.contains("pl2") {
            continue;
        } else if l.contains("total system") || l == "system power" {
            (Part::System, false)
        } else if s.contains("gpu") && (l.contains("gpu power") || l == "total board power" || l == "gpu ppt") {
            (Part::Graphics, true)
        } else if l == "cpu package power" || l == "cpu ppt" {
            (Part::Processor, true)
        } else {
            continue;
        };
        // One figure a part of each sensor: the first is the whole of it.
        if out.iter().any(|o| o.part == part && o.name == r.sensor) {
            continue;
        }
        out.push(Source { part, name: r.sensor.clone(), origin: "HWiNFO".into(), watts, measured: true, counted });
    }
    out
}

/// Reads the meters, keeping what it needs from one reading to the next.
pub struct Reader {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    counters: Counters,
    at: Option<Instant>,
    /// What the graphics cards last said, and when: asking takes a while.
    gpus: (Option<Instant>, Vec<Source>),
    /// `nvidia-smi` could not be started: there is none to ask.
    no_nvidia: bool,
    #[cfg(target_os = "macos")]
    mac: mac::Mac,
    #[cfg(windows)]
    win: win::Win,
}

impl Reader {
    pub fn new() -> Self {
        Self {
            counters: Counters::default(),
            at: None,
            gpus: (None, vec![]),
            no_nvidia: false,
            #[cfg(target_os = "macos")]
            mac: mac::Mac::new(),
            #[cfg(windows)]
            win: win::Win::new(),
        }
    }

    /// Reads every meter there is. Graphics cards are asked only when
    /// `looking`, since that starts a program, and at most every few seconds.
    pub fn read(&mut self, looking: bool) -> Reading {
        let now = Instant::now();
        let secs = self.at.replace(now).map_or(0.0, |t| now.duration_since(t).as_secs_f32());
        let mut reading = Reading { secs, ..Default::default() };
        self.platform(&mut reading, now, looking);
        if looking && !self.no_nvidia && !cfg!(target_os = "macos") {
            if self.gpus.0.is_none_or(|t| now.duration_since(t).as_secs() >= 4) {
                self.gpus = (Some(now), self.ask_nvidia());
            }
            // A card HWiNFO has already given is not given twice.
            let known: Vec<String> = reading.sources.iter().filter(|s| s.part == Part::Graphics).map(|s| s.name.to_lowercase()).collect();
            reading.sources.extend(self.gpus.1.iter().filter(|g| !known.iter().any(|k| k.contains(&g.name.to_lowercase()))).cloned());
        }
        reading
    }

    fn ask_nvidia(&mut self) -> Vec<Source> {
        let program = if cfg!(windows) { std::env::var_os("SystemRoot").map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Windows".into()).join(r"System32\nvidia-smi.exe") } else { "nvidia-smi".into() };
        match neo_desktop::command(program).args(["--query-gpu=name,power.draw", "--format=csv,noheader,nounits"]).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output() {
            Ok(out) => nvidia(&String::from_utf8_lossy(&out.stdout)),
            Err(_) => {
                self.no_nvidia = true;
                vec![]
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn platform(&mut self, reading: &mut Reading, now: Instant, _looking: bool) {
        let zones = zones(Path::new("/sys/class/powercap"));
        let mut denied = false;
        for z in &zones {
            let Some((part, name, counted)) = zone_part(&z.name) else { continue };
            let Some(count) = z.energy else {
                denied = true;
                continue;
            };
            if let Some(watts) = self.counters.watts(&z.key, count, z.range, now) {
                reading.sources.push(Source { part, name, origin: "RAPL".into(), watts, measured: true, counted });
            }
        }
        if denied && reading.sources.is_empty() {
            reading.missing.push("The processor has an energy meter (RAPL), but Linux lets only the administrator read it, so each app's share can't be worked out in watts.".into());
        } else if zones.is_empty() {
            reading.missing.push("No processor energy meter (RAPL) was found. Virtual machines and most ARM computers have none.".into());
        }
        reading.sources.extend(hwmon(Path::new("/sys/class/hwmon")));
        reading.battery = linux_battery(Path::new("/sys/class/power_supply"));
    }

    /// Each process has its own count on a Mac, so nothing needs reading
    /// while the page is closed.
    #[cfg(target_os = "macos")]
    fn platform(&mut self, reading: &mut Reading, now: Instant, looking: bool) {
        if looking {
            self.mac.read(reading, now);
        }
    }

    #[cfg(windows)]
    fn platform(&mut self, reading: &mut Reading, _now: Instant, looking: bool) {
        self.win.read(reading, looking);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn platform(&mut self, reading: &mut Reading, _now: Instant, _looking: bool) {
        reading.missing.push("This system reports no power readings to System Monitor.".into());
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;

    pub struct Mac {
        smc: Option<crate::smc::Smc>,
        /// The battery, asked of `ioreg` every few seconds.
        battery: (Option<Instant>, Option<Battery>),
    }

    impl Mac {
        pub fn new() -> Self {
            Self { smc: crate::smc::Smc::open(), battery: (None, None) }
        }

        pub fn read(&mut self, reading: &mut Reading, now: Instant) {
            // The controller's own total for the whole computer: what the
            // adapter or the battery is giving it, less the battery's charging.
            let total = self.smc.as_ref().and_then(|smc| smc.number("PSTR")).filter(|w| w.is_finite() && (0.0..2000.0).contains(w));
            match total {
                Some(watts) => reading.sources.push(Source { part: Part::System, name: "Whole computer".into(), origin: "System Management Controller".into(), watts, measured: true, counted: false }),
                None => reading.missing.push("This Mac's System Management Controller gave no reading of the whole computer's power. Virtual machines and some Intel Macs have none.".into()),
            }
            reading.missing.push("macOS lets only the administrator read the processor's and the graphics' power apart, so each is not shown here.".into());
            if self.battery.0.is_none_or(|t| now.duration_since(t).as_secs() >= 5) {
                let out = neo_desktop::command("ioreg").args(["-rn", "AppleSmartBattery", "-w0"]).stdin(std::process::Stdio::null()).output().ok();
                self.battery = (Some(now), out.and_then(|o| ioreg_battery(&String::from_utf8_lossy(&o.stdout))));
            }
            reading.battery = self.battery.1.clone();
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows_sys::Win32::System::Performance::{PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW};
    use windows_sys::Win32::System::Power::{CallNtPowerInformation, SYSTEM_BATTERY_STATE, SystemBatteryState};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A query of one of Windows' power counters, in milliwatts: the
    /// Energy Meter's (the processor's RAPL meter, and others the firmware
    /// offers) or the Power Meter's (a meter of the whole computer, on the
    /// machines that have one).
    struct Pdh {
        query: isize,
        counter: isize,
    }

    impl Pdh {
        fn open(path: &str) -> Option<Pdh> {
            let (mut query, mut counter) = (0isize, 0isize);
            // SAFETY: plain PDH calls; the query is closed on drop.
            unsafe {
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return None;
                }
                if PdhAddEnglishCounterW(query, wide(path).as_ptr(), 0, &mut counter) != 0 {
                    PdhCloseQuery(query);
                    return None;
                }
                PdhCollectQueryData(query);
            }
            Some(Pdh { query, counter })
        }

        /// Each instance's power, in watts.
        fn read(&self) -> Vec<(String, f32)> {
            // SAFETY: the buffer is as big as PDH says it must be, and the
            // names it holds are read only while it is alive.
            unsafe {
                if PdhCollectQueryData(self.query) != 0 {
                    return vec![];
                }
                let (mut size, mut count) = (0u32, 0u32);
                if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut()) != PDH_MORE_DATA {
                    return vec![];
                }
                let items = size as usize / size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>() + 1;
                let mut buffer: Vec<PDH_FMT_COUNTERVALUE_ITEM_W> = Vec::with_capacity(items);
                if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, buffer.as_mut_ptr()) != 0 {
                    return vec![];
                }
                buffer.set_len(count as usize);
                buffer
                    .iter()
                    .filter(|i| i.FmtValue.CStatus == 0 && !i.szName.is_null())
                    .map(|i| {
                        let mut len = 0;
                        while *i.szName.add(len) != 0 {
                            len += 1;
                        }
                        (String::from_utf16_lossy(std::slice::from_raw_parts(i.szName, len)), (i.FmtValue.Anonymous.doubleValue / 1000.0) as f32)
                    })
                    .collect()
            }
        }
    }

    impl Drop for Pdh {
        fn drop(&mut self) {
            // SAFETY: opened by `open`, closed once.
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    pub struct Win {
        pdh: Option<Pdh>,
        whole: Option<Pdh>,
    }

    impl Win {
        pub fn new() -> Self {
            Self { pdh: Pdh::open(r"\Energy Meter(*)\Power"), whole: Pdh::open(r"\Power Meter(*)\Power") }
        }

        /// The battery and the processor's meter all the time; HWiNFO's
        /// copy of everything it reads only while the page is open.
        pub fn read(&mut self, reading: &mut Reading, looking: bool) {
            // SAFETY: the structure is the size the call is told it is.
            let mut state: SYSTEM_BATTERY_STATE = unsafe { std::mem::zeroed() };
            let ok = unsafe { CallNtPowerInformation(SystemBatteryState, std::ptr::null(), 0, (&raw mut state).cast(), size_of::<SYSTEM_BATTERY_STATE>() as u32) } == 0;
            if ok {
                reading.battery = windows_battery(state.BatteryPresent != 0, state.AcOnLine != 0, state.Charging != 0, state.Discharging != 0, state.RemainingCapacity, state.MaxCapacity, state.Rate as i32, state.EstimatedTime);
            }
            let hwinfo = if looking { crate::hwinfo::shared().map(|s| hwinfo(&s)).unwrap_or_default() } else { vec![] };
            let mut metered = false;
            if let Some(pdh) = &self.pdh {
                for (instance, watts) in pdh.read() {
                    let Some((part, name, counted)) = meter_part(&instance) else { continue };
                    // Not to be believed, whatever the counter means by it.
                    if !(0.0..2000.0).contains(&watts) || hwinfo.iter().any(|h| h.part == part) {
                        continue;
                    }
                    metered |= part == Part::Processor;
                    reading.sources.push(Source { part, name, origin: "Windows Energy Meter".into(), watts, measured: true, counted });
                }
            }
            // A meter of the whole computer, where there is one; the first of them.
            let whole = self.whole.as_ref().map(|w| w.read()).unwrap_or_default();
            if let Some((_, watts)) = whole.into_iter().find(|(instance, watts)| instance != "_Total" && *watts > 0.0 && *watts < 5000.0) {
                if !hwinfo.iter().any(|h| h.part == Part::System) {
                    reading.sources.push(Source { part: Part::System, name: "Whole computer".into(), origin: "Windows Power Meter".into(), watts, measured: true, counted: false });
                }
            }
            metered |= hwinfo.iter().any(|h| h.part == Part::Processor);
            reading.sources.extend(hwinfo);
            if !metered {
                reading.missing.push("Windows offers no reading of the processor's power here. HWiNFO, running with Shared Memory Support turned on, can add it.".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn source(part: Part, watts: f32, counted: bool) -> Source {
        Source { part, name: part.name().into(), origin: "test".into(), watts, measured: true, counted }
    }

    #[test]
    fn power_is_the_energy_used_over_the_time_between() {
        assert_eq!(between(1_000_000, 11_000_000, 0, 2.0), Some(5.0), "10 J in 2 s is 5 W");
        // A count that reached its range and started again.
        assert_eq!(between(99_000_000, 1_000_000, 100_000_000, 1.0), Some(2.0));
        assert_eq!(between(5, 4, 0, 1.0), None, "gone back, with no range to have gone past");
        assert_eq!(between(1, 2, 0, 0.0), None);
        let mut c = Counters::default();
        let t = Instant::now();
        assert_eq!(c.watts("pkg", 0, 0, t), None, "nothing to compare with the first time");
        assert_eq!(c.watts("pkg", 3_000_000, 0, t + Duration::from_secs(1)), Some(3.0));
    }

    #[test]
    fn the_whole_computer_is_the_system_meter_then_the_battery_then_only_the_parts() {
        let parts = vec![source(Part::Processor, 12.0, true), source(Part::Cores, 8.0, false), source(Part::Graphics, 30.0, true)];
        let r = Reading { sources: parts.clone(), ..Default::default() };
        assert_eq!(r.total(), Some(Total { watts: 42.0, whole: false, from: "Processor and graphics only".into() }), "the cores are in the package already");
        let on_battery = Reading { battery: Some(Battery { percent: Some(80.0), charge: Charge::Discharging, watts: Some(9.5), minutes_left: None }), ..r.clone() };
        assert_eq!(on_battery.total().map(|t| (t.watts, t.whole)), Some((9.5, true)));
        let charging = Reading { battery: Some(Battery { percent: Some(80.0), charge: Charge::Charging, watts: Some(30.0), minutes_left: None }), ..r.clone() };
        assert_eq!(charging.total().map(|t| t.whole), Some(false), "charging is not what the computer draws");
        let mut metered = r.clone();
        metered.sources.push(source(Part::System, 61.0, false));
        assert_eq!(metered.total().map(|t| (t.watts, t.whole)), Some((61.0, true)));
        assert_eq!(r.processor(), Some(12.0));
        assert_eq!(Reading::default().total(), None);
        assert!(Reading::default().is_empty());
        assert_eq!(and_list(&["Processor", "Graphics", "Memory"]), "Processor, graphics and memory");
    }

    fn write(at: &Path, files: &[(&str, &str)]) {
        std::fs::create_dir_all(at).unwrap();
        for (name, body) in files {
            std::fs::write(at.join(name), body).unwrap();
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let at = std::env::temp_dir().join(format!("neo-monitor-meters-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&at);
        at
    }

    // Windows allows no colon in a file's name, and has no powercap.
    #[cfg(unix)]
    #[test]
    fn rapl_zones_are_read_once_each_and_a_locked_one_says_so() {
        let root = scratch("powercap");
        write(&root.join("intel-rapl:0"), &[("name", "package-0\n"), ("energy_uj", "123456\n"), ("max_energy_range_uj", "262143328850\n")]);
        write(&root.join("intel-rapl:0:0"), &[("name", "core\n"), ("energy_uj", "100\n")]);
        write(&root.join("intel-rapl:1"), &[("name", "psys\n")]);
        write(&root.join("intel-rapl-mmio:0"), &[("name", "package-0\n"), ("energy_uj", "999\n")]);
        let got = zones(&root);
        assert_eq!(got.iter().map(|z| (z.key.as_str(), z.name.as_str(), z.energy)).collect::<Vec<_>>(), vec![("intel-rapl:0", "package-0", Some(123456)), ("intel-rapl:0:0", "core", Some(100)), ("intel-rapl:1", "psys", None)]);
        assert_eq!(got[0].range, 262143328850);
        assert_eq!(zone_part("package-0"), Some((Part::Processor, "Processor package 0".into(), true)));
        assert_eq!(zone_part("uncore").map(|z| (z.0, z.2)), Some((Part::Graphics, false)));
        assert_eq!(zone_part("psys").map(|z| z.0), Some(Part::System));
        assert_eq!(zone_part("something-new"), None);
        assert!(zones(&root.join("none")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hwmon_power_sensors_of_graphics_cards_are_read_in_watts() {
        let root = scratch("hwmon");
        write(&root.join("hwmon0"), &[("name", "amdgpu\n"), ("power1_average", "45120000\n"), ("power1_cap", "220000000\n")]);
        write(&root.join("hwmon1"), &[("name", "BAT0\n"), ("power1_input", "9000000\n")]);
        write(&root.join("hwmon2"), &[("name", "coretemp\n")]);
        let got = hwmon(&root);
        assert_eq!(got.iter().map(|s| (s.part, s.name.as_str(), s.watts)).collect::<Vec<_>>(), vec![(Part::Graphics, "Graphics card (amdgpu)", 45.12)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_laptop_battery_says_how_fast_it_runs_down() {
        let root = scratch("power_supply");
        write(&root.join("AC"), &[("type", "Mains\n"), ("online", "0\n")]);
        write(&root.join("BAT0"), &[("type", "Battery\n"), ("status", "Discharging\n"), ("capacity", "76\n"), ("power_now", "8450000\n"), ("energy_now", "42250000\n")]);
        write(&root.join("hidpp_battery_0"), &[("type", "Battery\n"), ("scope", "Device\n"), ("status", "Discharging\n")]);
        assert_eq!(linux_battery(&root), Some(Battery { percent: Some(76.0), charge: Charge::Discharging, watts: Some(8.45), minutes_left: Some(300) }));
        // One that gives current and voltage instead, charging.
        write(&root.join("BAT0"), &[("status", "Charging\n"), ("current_now", "1500000\n"), ("voltage_now", "12000000\n"), ("power_now", "")]);
        std::fs::remove_file(root.join("BAT0/power_now")).unwrap();
        std::fs::remove_file(root.join("BAT0/energy_now")).unwrap();
        assert_eq!(linux_battery(&root).map(|b| (b.charge, b.watts, b.minutes_left)), Some((Charge::Charging, Some(18.0), None)));
        // A desktop, with a mouse's battery only.
        std::fs::remove_dir_all(root.join("BAT0")).unwrap();
        assert_eq!(linux_battery(&root), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nvidia_cards_say_what_they_draw() {
        let got = nvidia("NVIDIA GeForce RTX 5070, 23.45\nNVIDIA GeForce GTX 1050, [N/A]\n");
        assert_eq!(got.iter().map(|s| (s.name.as_str(), s.watts, s.part)).collect::<Vec<_>>(), vec![("NVIDIA GeForce RTX 5070", 23.45, Part::Graphics)]);
        assert!(nvidia("").is_empty());
    }

    #[test]
    fn a_macs_battery_is_read_from_ioreg() {
        let text = r#"+-o AppleSmartBattery  <class AppleSmartBattery, id 0x100000223, registered, matched, active, busy 0 (0 ms), retain 7>
    {
      "TimeRemaining" = 312
      "AppleRawCurrentCapacity" = 4180
      "InstantAmperage" = 18446744073709550616
      "Voltage" = 12541
      "ExternalConnected" = No
      "IsCharging" = No
      "FullyCharged" = No
      "CurrentCapacity" = 87
      "MaxCapacity" = 100
    }"#;
        let b = ioreg_battery(text).unwrap();
        assert_eq!((b.charge, b.percent, b.minutes_left), (Charge::Discharging, Some(87.0), Some(312)));
        assert!((b.watts.unwrap() - 12.541).abs() < 0.001, "1 A at 12.5 V: {:?}", b.watts);
        let plugged = text.replace("\"ExternalConnected\" = No", "\"ExternalConnected\" = Yes").replace("\"FullyCharged\" = No", "\"FullyCharged\" = Yes").replace("18446744073709550616", "0");
        assert_eq!(ioreg_battery(&plugged).map(|b| (b.charge, b.watts, b.minutes_left)), Some((Charge::Full, None, None)));
        assert_eq!(ioreg_battery(""), None, "a Mac with no battery");
    }

    #[test]
    fn windows_battery_state_is_read() {
        let b = windows_battery(true, false, false, true, 25_000, 50_000, -7_250, 9_000).unwrap();
        assert_eq!(b, Battery { percent: Some(50.0), charge: Charge::Discharging, watts: Some(7.25), minutes_left: Some(150) });
        assert_eq!(windows_battery(true, true, false, false, 50_000, 50_000, 0, u32::MAX).map(|b| (b.charge, b.watts, b.minutes_left)), Some((Charge::Full, None, None)));
        assert_eq!(windows_battery(false, true, false, false, 0, 0, 0, u32::MAX), None, "a desktop");
        assert_eq!(meter_part("RAPL_Package0_PKG").map(|m| (m.0, m.2)), Some((Part::Processor, true)));
        assert_eq!(meter_part("RAPL_Package0_PP0").map(|m| m.0), Some(Part::Cores));
        assert_eq!(meter_part("RAPL_Package0_DRAM").map(|m| m.0), Some(Part::Memory));
        assert_eq!(meter_part("Something"), None);
    }

    #[test]
    fn hwinfo_power_readings_are_the_package_the_cards_and_the_system() {
        use crate::hwinfo::{Shared, What};
        let r = |sensor: &str, label: &str, what: What, value: f64| Shared { sensor: sensor.into(), label: label.into(), what, value };
        let shared = vec![
            r("CPU [#0]: Intel Core i7-14700KF: Enhanced", "CPU Package Power", What::Power, 48.2),
            r("CPU [#0]: Intel Core i7-14700KF: Enhanced", "IA Cores Power", What::Power, 39.0),
            r("CPU [#0]: Intel Core i7-14700KF: Enhanced", "PL1 Power Limit", What::Power, 253.0),
            r("GPU [#0]: NVIDIA GeForce RTX 5070", "GPU Power", What::Power, 21.0),
            r("CPU [#0]: Intel Core i7-14700KF: DTS", "CPU Package", What::Temperature, 47.0),
        ];
        let got = hwinfo(&shared);
        assert_eq!(got.iter().map(|s| (s.part, s.watts)).collect::<Vec<_>>(), vec![(Part::Processor, 48.2), (Part::Graphics, 21.0)]);
    }

    #[test]
    fn this_computer_is_read_without_trouble() {
        // Whatever this computer has, reading twice gives figures that make sense.
        let mut reader = Reader::new();
        let _ = reader.read(true);
        std::thread::sleep(Duration::from_millis(300));
        let r = reader.read(true);
        assert!(r.secs > 0.2, "{r:?}");
        for s in &r.sources {
            assert!(s.watts.is_finite() && s.watts >= 0.0 && s.watts < 5000.0, "{s:?}");
        }
        assert!(!r.is_empty() || !r.missing.is_empty() || cfg!(windows), "says why there is nothing: {r:?}");
    }

    /// What this computer's meters read, to look at by hand:
    /// `cargo test meters_here -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn meters_here() {
        let mut reader = Reader::new();
        let _ = reader.read(true);
        std::thread::sleep(Duration::from_secs(2));
        let r = reader.read(true);
        println!("{r:#?}\ntotal: {:?}", r.total());
    }
}
