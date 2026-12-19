//! Turns `ryujin run` on and off as the systemd user unit `ryujin.service`, so the sensor page needs
//! no terminal. A missing unit is installed from `contrib/ryujin.service`, pointing at the `ryujin`
//! next to this program or on `PATH`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use eframe::egui::{self, Ui};

use crate::theme;

const UNIT: &str = "ryujin.service";
const TEMPLATE: &str = include_str!("../../contrib/ryujin.service");

/// `systemctl --user` with the unit's name, failing with what systemctl printed.
fn systemctl(args: &[&str]) -> Result<()> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .context("cannot run systemctl; start `ryujin run` from a terminal instead")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("systemctl {}: {}", args.join(" "), error.trim());
    }
    Ok(())
}

fn installed() -> bool {
    Command::new("systemctl")
        .args(["--user", "cat", UNIT])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The `ryujin` command the unit runs: next to this program, or the first one on `PATH`.
fn command() -> Result<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("ryujin")));
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .map(|dir| dir.join("ryujin"));
    beside
        .into_iter()
        .chain(on_path)
        .find(|path| path.is_file())
        .context("the ryujin command is not installed next to ryujin-app or on PATH")
}

/// The unit from `contrib/`, running `ryujin` from where it is installed.
fn unit(command: &Path) -> Result<String> {
    let command = command.to_str().context("the ryujin path is not UTF-8")?;
    ensure!(
        !command.contains(['"', '\\', '\n']),
        "the ryujin path has characters systemd cannot take"
    );
    // systemd expands % specifiers in ExecStart, so a literal % is written twice.
    let exec = format!("ExecStart=\"{}\" run", command.replace('%', "%%"));
    let mut found = false;
    let text = TEMPLATE
        .lines()
        .map(|line| {
            if line.starts_with("ExecStart=") {
                found = true;
                exec.as_str()
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    ensure!(found, "contrib/ryujin.service has no ExecStart");
    Ok(text + "\n")
}

fn unit_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let base = match base {
        Some(dir) => dir,
        None => std::env::home_dir()
            .context("no home directory")?
            .join(".config"),
    };
    Ok(base.join("systemd/user").join(UNIT))
}

fn set(on: bool) -> Result<String> {
    if !on {
        systemctl(&["disable", "--now", UNIT])?;
        return Ok("Sensor updates are off and will not start with the session".into());
    }
    if !installed() {
        let path = unit_path()?;
        std::fs::create_dir_all(path.parent().context("no unit directory")?)?;
        std::fs::write(&path, unit(&command()?)?)
            .with_context(|| format!("cannot write {}", path.display()))?;
        systemctl(&["daemon-reload"])?;
    }
    systemctl(&["enable", "--now", UNIT])?;
    Ok("Sensor updates are on and start with the session".into())
}

/// Turns the unit on or off on a thread of its own, so the window keeps drawing meanwhile.
#[derive(Default)]
pub struct Switch {
    pending: Option<(bool, Receiver<Result<String>>)>,
}

impl Switch {
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn start(&mut self, on: bool) {
        if self.pending.is_none() {
            let (tx, rx) = channel();
            thread::spawn(move || {
                let _ = tx.send(set(on));
            });
            self.pending = Some((on, rx));
        }
    }

    /// Once it is done: whether it was turned on, and the message to show.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<(bool, Result<String>)> {
        let (on, rx) = self.pending.as_ref()?;
        let on = *on;
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
                return None;
            }
            Err(TryRecvError::Disconnected) => Err(anyhow!("systemctl did not answer")),
        };
        self.pending = None;
        Some((on, result))
    }

    /// "Turn on" as the view's primary action when `primary`, "Turn off" as a secondary one.
    pub fn button(&mut self, ui: &mut Ui, active: bool, primary: bool) {
        if self.busy() {
            ui.spinner();
            return;
        }
        let response = match (active, primary) {
            (false, true) => theme::primary(ui, "Turn on"),
            (false, false) => theme::secondary(ui, "Turn on"),
            (true, _) => theme::secondary(ui, "Turn off"),
        };
        let hover = if active {
            "Stops ryujin run and keeps it from starting with the session."
        } else {
            "Starts ryujin run now and with every session (systemd user service)."
        };
        if response.on_hover_text(hover).clicked() {
            self.start(!active);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_installed_command() {
        let text = unit(Path::new("/opt/my tools/ryujin")).unwrap();
        assert!(text.contains("ExecStart=\"/opt/my tools/ryujin\" run\n"));
        assert!(text.contains("[Install]"));
        assert_eq!(text.matches("ExecStart=").count(), 1);
        let percent = unit(Path::new("/home/a%b/ryujin")).unwrap();
        assert!(percent.contains("ExecStart=\"/home/a%%b/ryujin\" run"));
        assert!(unit(Path::new("/tmp/a\"b")).is_err());
    }
}
