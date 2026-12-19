//! Values for the sensor page: the cooler, the kernel (hwmon, /proc) and the NVIDIA driver.

use std::fs;
use std::path::PathBuf;
use std::str::FromStr;

use anyhow::{Error, Result, bail};
use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::{Device, Nvml};
use serde::Deserialize;

use crate::protocol::Coolant;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum Sensor {
    Cpu,
    CpuLoad,
    Gpu,
    GpuLoad,
    Ram,
    Water,
    Pump,
    Fan,
    /// A file in /sys/class/hwmon, written as `driver/attribute`.
    Hwmon {
        driver: String,
        attribute: String,
    },
}

impl FromStr for Sensor {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        Ok(match text {
            "cpu" => Sensor::Cpu,
            "cpu_load" => Sensor::CpuLoad,
            "gpu" => Sensor::Gpu,
            "gpu_load" => Sensor::GpuLoad,
            "ram" => Sensor::Ram,
            "water" => Sensor::Water,
            "pump" => Sensor::Pump,
            "fan" => Sensor::Fan,
            other => match other.split_once('/') {
                Some((driver, attribute))
                    if !driver.is_empty()
                        && ["temp", "fan"].iter().any(|kind| {
                            attribute.strip_prefix(kind).is_some_and(|n| {
                                !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
                            })
                        }) =>
                {
                    Sensor::Hwmon {
                        driver: driver.into(),
                        attribute: attribute.into(),
                    }
                }
                _ => bail!(
                    "unknown sensor {other:?}: use cpu, cpu_load, gpu, gpu_load, ram, water, pump, fan or driver/temp1, driver/fan1"
                ),
            },
        })
    }
}

impl TryFrom<String> for Sensor {
    type Error = Error;

    fn try_from(text: String) -> Result<Self> {
        text.parse()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Reading {
    Celsius(f64),
    Rpm(f64),
    Percent(f64),
}

impl Reading {
    /// U+2103 and U+218C are the °C and RPM glyphs of the panel's font.
    pub fn for_panel(self) -> String {
        match self {
            Reading::Celsius(v) => format!("{v:.0}\u{2103}"),
            Reading::Rpm(v) => format!("{v:.0}\u{218C}"),
            Reading::Percent(v) => format!("{v:.0}%"),
        }
    }

    pub fn celsius(self) -> Option<f64> {
        match self {
            Reading::Celsius(v) => Some(v),
            Reading::Rpm(_) | Reading::Percent(_) => None,
        }
    }
}

#[derive(Default)]
pub struct Sensors {
    nvml: Option<Nvml>,
    cpu_times: Option<CpuTimes>,
    cpu_load: Option<f64>,
}

/// Clock ticks since boot, from the first line of /proc/stat.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

impl CpuTimes {
    fn parse(stat: &str) -> Option<Self> {
        // user nice system idle iowait irq softirq steal; guest time is already part of user.
        let times: Vec<u64> = stat
            .lines()
            .next()?
            .strip_prefix("cpu ")?
            .split_whitespace()
            .take(8)
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        Some(Self {
            idle: times.get(3)? + times.get(4)?,
            total: times.iter().sum(),
        })
    }

    /// Percentage of the time since `before` spent working.
    fn load_since(self, before: Self) -> Option<f64> {
        let total = self.total.checked_sub(before.total).filter(|t| *t > 0)?;
        let idle = self.idle.saturating_sub(before.idle).min(total);
        Some((total - idle) as f64 * 100.0 / total as f64)
    }
}

/// Memory that programs cannot get, so caches do not count.
fn ram_used(meminfo: &str) -> Option<f64> {
    let kb = |key: &str| -> Option<f64> {
        let line = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
        line.split_whitespace().next()?.parse().ok()
    };
    let (total, available) = (kb("MemTotal:")?, kb("MemAvailable:")?);
    (total > 0.0).then(|| (total - available) * 100.0 / total)
}

impl Sensors {
    pub fn read(&mut self, sensor: &Sensor, coolant: &Coolant) -> Option<Reading> {
        match sensor {
            Sensor::Water => Some(Reading::Celsius(coolant.temperature)),
            Sensor::Pump => Some(Reading::Rpm(coolant.pump_rpm.into())),
            Sensor::Fan => Some(Reading::Rpm(coolant.fan_rpm.into())),
            Sensor::Cpu => cpu(),
            Sensor::CpuLoad => self.cpu_load.map(Reading::Percent),
            Sensor::Gpu => {
                let celsius = self.gpu()?.temperature(TemperatureSensor::Gpu).ok()?;
                Some(Reading::Celsius(celsius.into()))
            }
            Sensor::GpuLoad => {
                let percent = self.gpu()?.utilization_rates().ok()?.gpu;
                Some(Reading::Percent(percent.into()))
            }
            Sensor::Ram => {
                ram_used(&fs::read_to_string("/proc/meminfo").ok()?).map(Reading::Percent)
            }
            Sensor::Hwmon { driver, attribute } => hwmon(driver, attribute),
        }
    }

    /// Takes the CPU load since the previous call; the first one has nothing to compare with.
    pub fn sample(&mut self) {
        let now = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|stat| CpuTimes::parse(&stat));
        self.sample_cpu(now);
    }

    fn sample_cpu(&mut self, now: Option<CpuTimes>) {
        self.cpu_load = match (now, self.cpu_times) {
            (Some(now), Some(before)) => now.load_since(before),
            _ => None,
        };
        self.cpu_times = now;
    }

    /// After a gap, the next load would be the average of the whole gap.
    pub fn forget_samples(&mut self) {
        self.sample_cpu(None);
    }

    fn gpu(&mut self) -> Option<Device<'_>> {
        if self.nvml.is_none() {
            self.nvml = Nvml::init().ok();
        }
        self.nvml.as_ref()?.device_by_index(0).ok()
    }
}

/// hwmon numbers change between boots, so the driver is looked up on every read.
fn hwmon_dir(driver: &str) -> Option<PathBuf> {
    fs::read_dir("/sys/class/hwmon")
        .ok()?
        .filter_map(|e| Some(e.ok()?.path()))
        .find(|dir| fs::read_to_string(dir.join("name")).is_ok_and(|n| n.trim() == driver))
}

fn hwmon(driver: &str, attribute: &str) -> Option<Reading> {
    let raw = fs::read_to_string(hwmon_dir(driver)?.join(format!("{attribute}_input"))).ok()?;
    let raw: f64 = raw.trim().parse().ok()?;
    Some(if attribute.starts_with("temp") {
        Reading::Celsius(raw / 1000.0)
    } else {
        Reading::Rpm(raw)
    })
}

/// temp1 is the whole package on Intel (coretemp) and Tctl on AMD (k10temp).
fn cpu() -> Option<Reading> {
    hwmon("coretemp", "temp1").or_else(|| hwmon("k10temp", "temp1"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_and_rejects_paths() {
        assert_eq!("water".parse::<Sensor>().unwrap(), Sensor::Water);
        assert_eq!(
            "nct6798/fan2".parse::<Sensor>().unwrap(),
            Sensor::Hwmon {
                driver: "nct6798".into(),
                attribute: "fan2".into()
            }
        );
        for bad in [
            "",
            "cpus",
            "/temp1",
            "nct6798/",
            "nct6798/temp",
            "nct6798/../../x",
            "a/temp1/../b",
        ] {
            assert!(bad.parse::<Sensor>().is_err(), "{bad}");
        }
    }

    #[test]
    fn computes_cpu_load_and_used_memory() {
        let before = CpuTimes::parse("cpu  100 0 100 700 100 0 0 0 50 0\ncpu0 1 1 1 1").unwrap();
        let after = CpuTimes::parse("cpu  150 0 125 750 125 0 0 0 99 0\n").unwrap();
        assert_eq!((before.idle, before.total), (800, 1000));
        assert_eq!(after.load_since(before), Some(50.0));
        assert_eq!(before.load_since(before), None);
        assert_eq!(CpuTimes::parse("intr 1 2 3"), None);
        let mut sensors = Sensors::default();
        let loads: Vec<_> = [Some(before), Some(after), None, Some(after)]
            .into_iter()
            .map(|times| {
                sensors.sample_cpu(times);
                sensors.cpu_load
            })
            .collect();
        assert_eq!(loads, [None, Some(50.0), None, None]);
        let meminfo = "MemTotal:  1000 kB\nMemFree:  10 kB\nMemAvailable:  750 kB\n";
        assert_eq!(ram_used(meminfo), Some(25.0));
        assert_eq!(ram_used("MemTotal: 1000 kB"), None);
    }

    #[test]
    fn formats_with_the_panel_glyphs() {
        assert_eq!(Reading::Celsius(34.8).for_panel(), "35\u{2103}");
        assert_eq!(Reading::Rpm(1470.0).for_panel(), "1470\u{218C}");
    }
}
