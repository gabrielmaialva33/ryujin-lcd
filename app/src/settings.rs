use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context, Result};
use eframe::egui::{self, Ui};
use ryujin_lcd::config::{Config, DEFAULT, Mode};
use ryujin_lcd::protocol::{MAX_LINES, SLOTS};
use ryujin_lcd::sensors::Sensor;
use tempfile::NamedTempFile;

fn save(path: &Path, text: &str) -> Result<()> {
    Config::parse(text)?;
    let dir = path.parent().context("missing configuration directory")?;
    fs::create_dir_all(dir)?;
    let mut file = NamedTempFile::new_in(dir)?;
    // The temporary file is private; the configuration keeps the mode it had, or the usual one.
    let permissions = match fs::metadata(path) {
        Ok(meta) => meta.permissions(),
        Err(e) if e.kind() == ErrorKind::NotFound => fs::Permissions::from_mode(0o644),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    file.as_file().set_permissions(permissions)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn name(sensor: &Sensor) -> String {
    match sensor {
        Sensor::Cpu => "cpu",
        Sensor::Gpu => "gpu",
        Sensor::CpuLoad => "cpu_load",
        Sensor::GpuLoad => "gpu_load",
        Sensor::Water => "water",
        Sensor::Ram => "ram",
        Sensor::Fan => "fan",
        Sensor::Pump => "pump",
        Sensor::Hwmon { driver, attribute } => return format!("{driver}/{attribute}"),
    }
    .into()
}

struct Form {
    config: Config,
    lines: Vec<(String, String)>,
}

impl Form {
    fn new(config: Config) -> Self {
        let lines = config
            .lines
            .iter()
            .map(|l| {
                (
                    l.label.clone(),
                    l.sensor.iter().map(name).collect::<Vec<_>>().join("+"),
                )
            })
            .collect();
        Self { config, lines }
    }

    fn text(&self) -> String {
        let c = &self.config;
        let mode = if c.mode == Mode::Auto {
            "auto"
        } else {
            "sensors"
        };
        let mut text = format!("mode = \"{mode}\"\ninterval = {}\n", c.interval);
        if let Some(slot) = c.idle_gif {
            text.push_str(&format!("idle_gif = {slot}\n"));
        }
        text.push_str("\nlines = [\n");
        for (label, sensor) in &self.lines {
            let quote = |s: &String| toml::Value::String(s.clone());
            text.push_str(&format!(
                "    {{ label = {}, sensor = {} }},\n",
                quote(label),
                quote(sensor)
            ));
        }
        let h = &c.hot;
        text.push_str(&format!(
            "]\n\n[hot]\ncpu = {:?}\nwater = {:?}\nmargin = {:?}\nhold = {}\n",
            h.cpu, h.water, h.margin, h.hold
        ));
        text
    }

    fn ui(&mut self, ui: &mut Ui) {
        let c = &mut self.config;
        ui.horizontal(|ui| {
            ui.label("Sensor page");
            crate::theme::segmented(
                ui,
                &mut c.mode,
                &[(Mode::Auto, "When hot"), (Mode::Sensors, "Always")],
            );
            ui.separator();
            ui.label("Read every");
            ui.add(
                egui::DragValue::new(&mut c.interval)
                    .range(1..=60)
                    .suffix(" s"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("Idle screen");
            egui::ComboBox::from_id_salt("idle")
                .selected_text(
                    c.idle_gif
                        .map_or("ROG animation".into(), |s| format!("GIF {s}")),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.idle_gif, None, "ROG animation");
                    for slot in 0..SLOTS {
                        ui.selectable_value(&mut c.idle_gif, Some(slot), format!("GIF {slot}"));
                    }
                });
            ui.weak("Missing or pending GIFs fall back to ROG.");
        });
        ui.separator();
        ui.add_space(6.0);
        ui.heading("Lines, top to bottom");
        ui.label("Join up to four with +: cpu, gpu, water, cpu_load, gpu_load, ram, pump, fan or driver/temp1.");
        let mut remove = None;
        let count = self.lines.len();
        for (i, (label, sensor)) in self.lines.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{}", i + 1)).color(crate::theme::DIM));
                ui.add(
                    egui::TextEdit::singleline(label)
                        .hint_text("Label")
                        .desired_width(145.0),
                );
                ui.add(
                    egui::TextEdit::singleline(sensor)
                        .hint_text("cpu+cpu_load")
                        .desired_width(235.0),
                );
                if count > 1 && ui.button("Remove").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.lines.remove(i);
        }
        if count < MAX_LINES && crate::theme::secondary(ui, "Add a line").clicked() {
            self.lines.push(("CPU".into(), "cpu".into()));
        }
        ui.separator();
        ui.add_space(6.0);
        ui.heading("When the machine counts as hot");
        ui.label(
            "Show sensors above either limit. Return to idle below both limits minus the margin.",
        );
        let h = &mut c.hot;
        ui.horizontal_wrapped(|ui| {
            for (label, v) in [
                ("CPU", &mut h.cpu),
                ("Water", &mut h.water),
                ("Margin", &mut h.margin),
            ] {
                ui.label(label);
                ui.add(egui::DragValue::new(v).speed(0.1).suffix(" °C"));
            }
            ui.label("Hold");
            ui.add(egui::DragValue::new(&mut h.hold).suffix(" s"));
        });
    }
}

pub struct Settings {
    text: String,
    form: Option<Form>,
    message: String,
}

impl Settings {
    pub fn load() -> Result<Self> {
        let path = Config::path()?;
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => DEFAULT.to_owned(),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        let form = Config::parse(&text).ok().map(Form::new);
        Ok(Self {
            text,
            form,
            message: String::new(),
        })
    }

    pub fn ui(&mut self, ui: &mut Ui) {
        ui.weak("Restart ryujin run after saving to apply changes.");
        let text = if let Some(form) = &mut self.form {
            form.ui(ui);
            ui.separator();
            ui.weak("Saving the form rewrites the file without comments.");
            if ui.link("Edit the file as TOML instead").clicked() {
                self.form = None;
                return;
            }
            form.text()
        } else {
            ui.add(
                egui::TextEdit::multiline(&mut self.text)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(16),
            );
            self.text.clone()
        };
        let valid = Config::parse(&text);
        if let Err(e) = &valid {
            ui.colored_label(ui.visuals().error_fg_color, format!("{e:#}"));
        }
        let save_clicked = ui
            .add_enabled_ui(valid.is_ok(), |ui| crate::theme::primary(ui, "Save"))
            .inner
            .clicked();
        if save_clicked {
            self.message = match Config::path().and_then(|path| save(&path, &text)) {
                Ok(()) => {
                    self.text = text;
                    "Saved. Restart ryujin run to use it.".into()
                }
                Err(e) => format!("{e:#}"),
            };
        }
        ui.label(&self.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_round_trip() -> Result<()> {
        for text in [
            DEFAULT,
            "idle_gif=15\nmode='sensors'\nlines=[{label='\"',sensor='cpu_load+nct/fan2'}]",
        ] {
            let config = Config::parse(text)?;
            assert_eq!(Config::parse(&Form::new(config.clone()).text())?, config);
        }
        Ok(())
    }

    #[test]
    fn invalid_save_keeps_previous_file() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let path = dir.path().join("nested/config.toml");
        save(&path, DEFAULT)?;
        assert!(save(&path, "lines=[]").is_err());
        assert_eq!(fs::read_to_string(path)?, DEFAULT);
        Ok(())
    }

    #[test]
    fn save_keeps_the_file_mode() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let path = dir.path().join("config.toml");
        save(&path, DEFAULT)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o644);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640))?;
        save(&path, DEFAULT)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o640);
        Ok(())
    }
}
