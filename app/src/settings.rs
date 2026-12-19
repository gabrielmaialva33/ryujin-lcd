use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use eframe::egui::{self, Align, Layout, Margin, RichText, Ui, vec2};
use ryujin_lcd::config::{Config, DEFAULT, Mode};
use ryujin_lcd::protocol::{MAX_LINES, SLOTS};
use ryujin_lcd::sensors::Sensor;
use tempfile::NamedTempFile;

use crate::service::Switch;
use crate::theme::{self, AMBER, DIM};

/// The form saves itself once edits pause for this long, so a half-typed label is not written.
const SAVE_AFTER: Duration = Duration::from_millis(700);

const PRESETS: [(&str, &str); 10] = [
    ("CPU temperature and load", "cpu+cpu_load"),
    ("CPU temperature", "cpu"),
    ("CPU load", "cpu_load"),
    ("GPU temperature and load", "gpu+gpu_load"),
    ("GPU temperature", "gpu"),
    ("GPU load", "gpu_load"),
    ("Memory use", "ram"),
    ("Coolant temperature", "water"),
    ("Pump speed", "pump"),
    ("Pump fan speed", "fan"),
];

fn save(path: &Path, text: &str) -> Result<Mode> {
    let mode = Config::parse(text)?.mode;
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
    Ok(mode)
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Auto => "auto",
        Mode::Sensors => "sensors",
    }
}

/// Replace just the top-level value, keeping even an inline comment on the same line.
fn with_mode(text: &str, mode: Mode) -> Result<String> {
    let table = toml::de::DeTable::parse(text)?;
    let value = format!("\"{}\"", mode_name(mode));
    let mut next = text.to_owned();
    if let Some(old) = table.get_ref().get("mode") {
        next.replace_range(old.span(), &value);
    } else {
        next.insert_str(0, &format!("mode = {value}\n"));
    }
    Ok(next)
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

fn field_label(ui: &mut Ui, text: &str, width: f32) -> egui::Response {
    let label = ui.label(text);
    ui.add_space((width - label.rect.width()).max(0.0));
    label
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
        let mode = mode_name(c.mode);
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
        let compact = ui.available_height() < 520.0;
        if compact {
            ui.spacing_mut().item_spacing.y = 4.0;
        }
        let card = theme::card().inner_margin(Margin::symmetric(16, if compact { 8 } else { 12 }));
        card.show(ui, |ui| self.schedule(ui));
        ui.add_space(8.0);
        card.show(ui, |ui| self.sensor_lines(ui));
        ui.add_space(8.0);
        card.show(ui, |ui| self.limits(ui));
    }

    fn schedule(&mut self, ui: &mut Ui) {
        let c = &mut self.config;
        let width = (ui.available_width() * 0.36).clamp(200.0, 248.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 42.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                field_label(ui, "Show", 88.0);
                theme::segmented(
                    ui,
                    width,
                    &mut c.mode,
                    &[(Mode::Auto, "When hot"), (Mode::Sensors, "Always")],
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let interval = ui.add_sized(
                        [72.0, 32.0],
                        egui::DragValue::new(&mut c.interval)
                            .range(1..=60)
                            .suffix(" s"),
                    );
                    interval
                        .labelled_by(ui.label("Interval").id)
                        .on_hover_text("Seconds between sensor readings");
                });
            },
        );
        ui.horizontal(|ui| {
            let label = field_label(ui, "Idle screen", 88.0);
            egui::ComboBox::from_id_salt("idle")
                .width(width)
                .selected_text(
                    c.idle_gif
                        .map_or("ROG animation".into(), |s| format!("GIF {s}")),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.idle_gif, None, "ROG animation");
                    for slot in 0..SLOTS {
                        ui.selectable_value(&mut c.idle_gif, Some(slot), format!("GIF {slot}"));
                    }
                })
                .response
                .labelled_by(label.id)
                .on_hover_text(
                    "If the GIF is missing or incomplete, the cooler shows the ROG animation.",
                );
            let hint = match c.mode {
                Mode::Auto => "Default while cool.",
                Mode::Sensors => "Off in Always mode.",
            };
            ui.add(egui::Label::new(RichText::new(hint).small().color(DIM)).wrap());
        });
    }

    fn sensor_lines(&mut self, ui: &mut Ui) {
        let mut remove = None;
        let count = self.lines.len();
        ui.horizontal(|ui| {
            theme::heading(ui, "Sensor lines", 18.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(count < MAX_LINES, egui::Button::new("Add line"))
                    .on_disabled_hover_text(format!("The panel shows up to {MAX_LINES} lines."))
                    .clicked()
                {
                    self.lines.push(("CPU".into(), "cpu".into()));
                }
            });
        });
        let label_width = (ui.available_width() * 0.25).min(184.0);
        let (label_id, sensor_id) = ui
            .allocate_ui_with_layout(
                vec2(ui.available_width(), 20.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add_space(28.0);
                    let label = field_label(ui, "Label", label_width);
                    (label.id, ui.label("Sensors").id)
                },
            )
            .inner;
        for (i, (label, sensor)) in self.lines.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add_sized(
                    [20.0, 32.0],
                    egui::Label::new(RichText::new((i + 1).to_string()).color(DIM)),
                );
                ui.add_sized(
                    [label_width, 32.0],
                    egui::TextEdit::singleline(label).hint_text("Label"),
                )
                .labelled_by(label_id);
                let field_width =
                    ui.available_width() - 40.0 - 88.0 - 2.0 * ui.spacing().item_spacing.x;
                ui.add_sized(
                    [field_width.max(64.0), 32.0],
                    egui::TextEdit::singleline(sensor).hint_text("cpu+cpu_load"),
                )
                .labelled_by(sensor_id);
                // A preset fills the editable expression, so joined and hwmon readings still work.
                egui::ComboBox::from_id_salt(("sensor", i))
                    .width(40.0)
                    .show_ui(ui, |ui| {
                        for (name, value) in PRESETS {
                            ui.selectable_value(sensor, value.to_owned(), name);
                        }
                    })
                    .response
                    .labelled_by(sensor_id)
                    .on_hover_text(format!("Choose a preset for line {}", i + 1));
                if ui
                    .add_enabled(
                        count > 1,
                        egui::Button::new("Remove").min_size(vec2(88.0, 32.0)),
                    )
                    .clicked()
                {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            self.lines.remove(i);
        }
        ui.label(
            RichText::new("Pick a preset or type up to four: cpu+cpu_load or driver/temp1.")
                .small()
                .color(DIM),
        );
    }

    fn limits(&mut self, ui: &mut Ui) {
        let h = &mut self.config.hot;
        theme::heading(ui, "Temperature limits", 18.0);
        ui.columns_const(|[cpu, water, margin, hold]| {
            for (column, label, value) in [
                (
                    cpu,
                    "CPU",
                    egui::DragValue::new(&mut h.cpu).speed(0.1).suffix(" °C"),
                ),
                (
                    water,
                    "Coolant",
                    egui::DragValue::new(&mut h.water).speed(0.1).suffix(" °C"),
                ),
                (
                    margin,
                    "Margin",
                    egui::DragValue::new(&mut h.margin).speed(0.1).suffix(" °C"),
                ),
                (hold, "Hold", egui::DragValue::new(&mut h.hold).suffix(" s")),
            ] {
                let label = column.weak(label);
                column.add(value.clip_text(true)).labelled_by(label.id);
            }
        });
        ui.label(
            RichText::new("When hot: show at either limit. Hide below both minus the margin.")
                .small()
                .color(DIM),
        )
        .on_hover_text("Hold is how long the readings must stay hot or cool before switching.");
    }
}

pub struct Settings {
    path: PathBuf,
    /// The file as saved, comments and all.
    saved: String,
    /// The mode on disk, not a pending edit.
    mode: Option<Mode>,
    form: Option<Form>,
    /// The form's last saved rendering, or the draft in the TOML editor.
    buffer: String,
    edited: Option<Instant>,
    /// The last save failed with this.
    error: Option<String>,
}

impl Settings {
    pub fn load() -> Result<Self> {
        Self::load_from(Config::path()?)
    }

    pub fn load_from(path: PathBuf) -> Result<Self> {
        let saved = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == ErrorKind::NotFound => DEFAULT.to_owned(),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        let form = Config::parse(&saved).ok().map(Form::new);
        // Opening the page writes nothing: only an edit differs from the form's own rendering.
        let buffer = form.as_ref().map_or_else(|| saved.clone(), Form::text);
        Ok(Self {
            path,
            saved,
            mode: form.as_ref().map(|f| f.config.mode),
            form,
            buffer,
            edited: None,
            error: None,
        })
    }

    pub fn mode(&self) -> Option<Mode> {
        self.mode
    }

    /// Display applies the mode immediately, not any other edits waiting for Save.
    pub fn set_mode(&mut self, mode: Mode) -> Result<()> {
        if self.mode == Some(mode) {
            return Ok(());
        }
        let saved = with_mode(&self.saved, mode)?;
        let buffer = with_mode(&self.buffer, mode)?;
        save(&self.path, &saved)?;
        if let Some(form) = &mut self.form {
            form.config.mode = mode;
        }
        self.mode = Some(mode);
        self.buffer = buffer;
        self.saved = saved;
        self.error = None;
        Ok(())
    }

    /// `daemon` says whether `ryujin run` is active; `switch` turns it on or off.
    pub fn ui(&mut self, ui: &mut Ui, daemon: bool, switch: &mut Switch) {
        let (text, valid) = theme::page_body(ui, "settings", |ui| {
            let text = if let Some(form) = &mut self.form {
                form.ui(ui);
                form.text()
            } else {
                ui.add(
                    egui::TextEdit::multiline(&mut self.buffer)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .desired_rows(16),
                );
                self.buffer.clone()
            };
            let valid = Config::parse(&text);
            if let Err(e) = &valid {
                ui.colored_label(ui.visuals().error_fg_color, format!("{e:#}"));
            }
            if let Some(error) = &self.error {
                ui.colored_label(AMBER, error);
            }
            (text, valid.is_ok())
        });

        // The form saves by itself; the TOML editor waits for Save, since text passes through
        // invalid states while it is typed.
        let mut save_now = false;
        let waiting = self.form.is_some() && valid && text != self.buffer;
        if waiting {
            let since = *self.edited.get_or_insert_with(Instant::now);
            match SAVE_AFTER.checked_sub(since.elapsed()) {
                Some(left) => ui.ctx().request_repaint_after(left),
                None => save_now = true,
            }
        } else {
            self.edited = None;
        }

        let title = if !valid {
            RichText::new("Fix the errors to save.").color(ui.visuals().error_fg_color)
        } else if self.form.is_none() {
            RichText::new("TOML editor")
        } else if waiting {
            RichText::new("Saving…")
        } else if self.saved.lines().any(|l| l.trim_start().starts_with('#')) {
            // The file still has the comments the form would drop at the first edit.
            RichText::new("Changes save automatically, without the file's comments")
        } else {
            RichText::new("Changes save automatically")
        };
        let detail = if daemon {
            "ryujin run uses them within a few seconds."
        } else {
            "ryujin run is off: turn it on to show this page on the panel."
        };
        let mut save_clicked = false;
        let mut edit_toml = false;
        theme::footer(ui, theme::card(), title, detail, false, |ui| {
            if self.form.is_none() {
                save_clicked = ui
                    .add_enabled_ui(valid, |ui| theme::primary(ui, "Save"))
                    .inner
                    .clicked();
            }
            switch.button(ui, daemon, self.form.is_some());
            if self.form.is_some() {
                edit_toml = theme::secondary(ui, "Edit TOML")
                    .on_hover_text(
                        "Edit the file itself. The form rewrites it without comments; this keeps them.",
                    )
                    .clicked();
            }
        });
        // An edit still waiting to be saved goes to the file before the editor opens it.
        if save_clicked || save_now || edit_toml && waiting {
            self.edited = None;
            match save(&self.path, &text) {
                Ok(mode) => {
                    self.error = None;
                    self.mode = Some(mode);
                    self.buffer = text.clone();
                    self.saved = text;
                }
                Err(e) => self.error = Some(format!("Not saved: {e:#}")),
            }
        }
        if edit_toml {
            self.buffer = self.saved.clone();
            self.form = None;
        }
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
    fn display_changes_only_the_mode_and_keeps_the_form_in_sync() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let path = dir.path().join("config.toml");
        let original = "# mode = 'auto'\ninterval = 7\n[hot]\nhold = 3\n";
        fs::write(&path, original)?;
        let mut settings = Settings::load_from(path.clone())?;
        settings.set_mode(Mode::Sensors)?;
        assert_eq!(
            fs::read_to_string(path)?,
            format!("mode = \"sensors\"\n{original}")
        );
        let form = settings.form.as_ref().unwrap();
        assert_eq!(form.config.mode, Mode::Sensors);
        assert_eq!(form.text(), settings.buffer, "no form autosave is due");
        Ok(())
    }

    #[test]
    fn display_preserves_toml_comments_and_leaves_other_edits_unsaved() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let path = dir.path().join("config.toml");
        let original = "# mode = 'auto'\n'mode'  = 'sensors'  # keep this\n[hot]\nhold = 3\n";
        fs::write(&path, original)?;
        let mut settings = Settings::load_from(path.clone())?;
        settings.form = None;
        settings.buffer = original.replace("hold = 3", "hold = 7");
        settings.set_mode(Mode::Auto)?;
        let expected = original.replace("'sensors'", "\"auto\"");
        assert_eq!(fs::read_to_string(path)?, expected);
        assert_eq!(settings.buffer, expected.replace("hold = 3", "hold = 7"));
        assert_eq!(settings.mode(), Some(Mode::Auto));
        Ok(())
    }

    #[test]
    fn display_does_not_save_invalid_settings() -> Result<()> {
        let dir = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let path = dir.path().join("config.toml");
        fs::write(&path, "lines = []")?;
        let mut settings = Settings::load_from(path.clone())?;
        assert!(settings.set_mode(Mode::Sensors).is_err());
        assert_eq!(settings.mode(), None);
        assert_eq!(settings.buffer, "lines = []");
        assert_eq!(fs::read_to_string(path)?, "lines = []");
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
