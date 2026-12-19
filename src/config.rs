//! `~/.config/ryujin/config.toml`. Every key is optional.

use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Deserializer};

use crate::protocol::{MAX_LINES, SLOTS};
use crate::sensors::Sensor;

/// Four of the longest readings ("65535" and a 3-byte unit) and their spaces fit in the 42 bytes of
/// a line.
const MAX_JOINED: usize = 4;

pub const DEFAULT: &str = include_str!("../contrib/config.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Always the sensor page.
    Sensors,
    /// The idle screen, and the sensor page while the machine is hot.
    Auto,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub mode: Mode,
    /// Seconds between readings.
    pub interval: u64,
    /// Stored GIF to show when idle; the ROG animation when absent.
    pub idle_gif: Option<u8>,
    pub lines: Vec<LineConfig>,
    pub hot: Hot,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineConfig {
    pub label: String,
    /// Values shown side by side, written as "cpu+cpu_load".
    #[serde(deserialize_with = "sensors")]
    pub sensor: Vec<Sensor>,
}

fn sensors<'de, D: Deserializer<'de>>(input: D) -> Result<Vec<Sensor>, D::Error> {
    String::deserialize(input)?
        .split('+')
        .map(|name| name.trim().parse().map_err(serde::de::Error::custom))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Hot {
    pub cpu: f64,
    pub water: f64,
    /// Degrees below the limit before the machine counts as cool again.
    pub margin: f64,
    /// Seconds a change has to last before the screen follows it.
    pub hold: u64,
}

impl Default for Hot {
    fn default() -> Self {
        Self {
            cpu: 75.0,
            water: 45.0,
            margin: 5.0,
            hold: 10,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let line = |label: &str, sensor| LineConfig {
            label: label.into(),
            sensor: vec![sensor],
        };
        Self {
            mode: Mode::Auto,
            interval: 2,
            idle_gif: None,
            lines: vec![
                line("CPU", Sensor::Cpu),
                line("Water", Sensor::Water),
                line("Pump", Sensor::Pump),
            ],
            hot: Hot::default(),
        }
    }
}

impl Config {
    pub fn path() -> Result<PathBuf> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let base = match base {
            Some(dir) => dir,
            None => std::env::home_dir()
                .context("no home directory")?
                .join(".config"),
        };
        Ok(base.join("ryujin/config.toml"))
    }

    pub fn load() -> Result<Self> {
        Self::load_from(&Self::path()?)
    }

    /// The defaults when the file does not exist.
    pub fn load_from(path: &std::path::Path) -> Result<Self> {
        let what = || format!("in {}", path.display());
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).with_context(what),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(what),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        ensure!(
            (1..=60).contains(&config.interval),
            "interval goes from 1 to 60 seconds"
        );
        ensure!(
            (1..=MAX_LINES).contains(&config.lines.len()),
            "lines: use 1 to {MAX_LINES}"
        );
        ensure!(
            config
                .lines
                .iter()
                .all(|l| l.label.len() <= 18 && l.label.bytes().all(|b| matches!(b, b' '..=b'~'))),
            "labels are plain ASCII, up to 18 characters (the panel's font has no accents there)"
        );
        ensure!(
            config.idle_gif.is_none_or(|s| s < SLOTS),
            "idle_gif goes from 0 to {}",
            SLOTS - 1
        );
        ensure!(
            config.lines.iter().all(|l| l.sensor.len() <= MAX_JOINED),
            "a line joins up to {MAX_JOINED} sensors"
        );
        let Hot {
            cpu, water, margin, ..
        } = config.hot;
        ensure!(
            [cpu, water, margin].iter().all(|v| v.is_finite()) && margin >= 0.0,
            "hot: cpu, water and margin are plain numbers, and margin is not negative"
        );
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_can_join_sensors() {
        let text = "lines = [{ label = \"CPU\", sensor = \"cpu + cpu_load\" }]";
        let config = Config::parse(text).unwrap();
        assert_eq!(config.lines[0].sensor, [Sensor::Cpu, Sensor::CpuLoad]);
    }

    #[test]
    fn the_shipped_file_matches_the_defaults() {
        assert_eq!(Config::parse(DEFAULT).unwrap(), Config::default());
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn rejects_what_the_panel_cannot_show() {
        for bad in [
            "interval = 0",
            "interval = 61",
            "idle_gif = 16",
            "lines = []",
            "typo = 1",
            "lines = [{ label = \"Água\", sensor = \"water\" }]",
            "lines = [{ label = \"x\", sensor = \"nope\" }]",
            "lines = [{ label = \"x\", sensor = \"cpu+\" }]",
            "lines = [{ label = \"x\\u0000\", sensor = \"cpu\" }]",
            "lines = [{ label = \"x\", sensor = \"cpu+gpu+ram+pump+fan\" }]",
            "hot = { cpu = nan }",
            "hot = { margin = inf }",
            "hot = { margin = -1.0 }",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }
}
