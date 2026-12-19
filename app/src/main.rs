mod gallery;
mod mirror;
mod settings;
mod theme;
mod tray;
mod worker;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Frame, Layout, Margin, Pos2, Rect, RichText, Sense,
    Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, ViewportCommand, pos2, vec2,
};
use ryujin_lcd::config::{Config, Hot};
use ryujin_lcd::lock;
use ryujin_lcd::protocol::{HEIGHT, Media, SLOTS, Screen, Storage, WIDTH};
use ryujin_lcd::sensors::{Reading, Sensors};

use gallery::Gallery;
use settings::Settings;
use theme::{ACCENT, AMBER, COOLANT, DIM, FAINT, HEAT, INK, LIGHT, LINE, PANEL, RISE, TEXT};
use worker::{Action, Job, Kind, Outcome, Prepared, Status};

const REFRESH: Duration = Duration::from_secs(10);
const TOAST: Duration = Duration::from_secs(4);

const SECTIONS: [(Section, &str); 2] = [
    (Section::Display, "Display"),
    (Section::Settings, "Sensor page"),
];

fn main() -> eframe::Result {
    if std::env::args().nth(1).as_deref() == Some("--tray") {
        if let Err(e) = tray::run() {
            eprintln!("ryujin-app: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id("ryujin-app")
            .with_icon(window_icon())
            .with_inner_size([1200.0, 820.0])
            .with_min_inner_size([1060.0, 720.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Ryujin LCD",
        options,
        Box::new(|cc| {
            let ctx = cc.egui_ctx.clone();
            theme::install(&ctx);
            let quit = Arc::new(AtomicBool::new(false));
            let signal = quit.clone();
            ctrlc::set_handler(move || {
                signal.store(true, Ordering::Relaxed);
                ctx.request_repaint();
            })?;
            Ok(Box::new(App::new(quit)))
        }),
    )
}

/// Wayland compositors take the icon from the desktop entry named after the app id; X11 uses this.
fn window_icon() -> egui::IconData {
    image::load_from_memory(include_bytes!("../assets/icon-256.png"))
        .map(|picture| {
            let picture = picture.into_rgba8();
            let (width, height) = picture.dimensions();
            egui::IconData {
                rgba: picture.into_raw(),
                width,
                height,
            }
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Display,
    Settings,
}

/// What the panel can show, as the Display page groups it.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Rog,
    Files,
    Clock,
    Sensors,
}

impl Mode {
    fn of(screen: Screen) -> Self {
        match screen {
            Screen::Gif(_) | Screen::Picture => Self::Files,
            Screen::Clock => Self::Clock,
            Screen::Sensors => Self::Sensors,
            Screen::Rog | Screen::Other(_) => Self::Rog,
        }
    }
}

/// Something picked on the Display page and previewed, not yet on the panel.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Pick {
    Rog,
    Clock(bool),
    Stored(Media, u8),
}

enum Notice {
    Failed(String),
}

struct App {
    quit: Arc<AtomicBool>,
    /// A short confirmation that fades out (GNOME HIG toasts).
    toast: Option<(String, Instant)>,
    job: Option<Job>,
    /// What the running job is doing, and what to say when it is done.
    doing: (String, String),
    /// The slot the running job stores to or deletes, if any.
    effect: Option<(Media, u8, bool)>,
    /// The running job came from Apply, so the preview is done with once it succeeds.
    applying: bool,
    next_read: Instant,
    read_at: Option<Instant>,
    daemon: bool,
    status: Option<Status>,
    offline: Option<String>,
    notice: Option<Notice>,
    section: Section,
    brightness: u8,
    dragging: bool,
    /// The mode picked on the Display page; without one it follows the panel.
    mode: Option<Mode>,
    pick: Option<Pick>,
    /// The clock format this window last put on the panel; the cooler does not report it.
    clock_shown: Option<bool>,
    library: Media,
    selected: Option<u8>,
    /// A converted file waiting for Apply, its first frame and the slot it goes to.
    file: Option<Prepared>,
    preview: Option<TextureHandle>,
    target: Option<u8>,
    confirm: Option<(String, String, Action)>,
    settings: anyhow::Result<Settings>,
    /// What the slots hold, from the copies kept of stored files.
    gallery: Gallery,
    /// A slot whose original file is being read to give it a picture.
    adopting: Option<(Media, u8)>,
    sensors: Sensors,
    page: Vec<(String, String)>,
    hot: Hot,
}

impl App {
    fn new(quit: Arc<AtomicBool>) -> Self {
        Self {
            quit,
            toast: None,
            job: None,
            doing: Default::default(),
            effect: None,
            applying: false,
            next_read: Instant::now(),
            read_at: None,
            daemon: false,
            status: None,
            offline: None,
            notice: None,
            section: Section::Display,
            brightness: 0,
            dragging: false,
            mode: None,
            pick: None,
            clock_shown: None,
            library: Media::Gif,
            selected: None,
            file: None,
            preview: None,
            target: None,
            confirm: None,
            settings: Settings::load(),
            gallery: Gallery::new(),
            adopting: None,
            sensors: Sensors::default(),
            page: Vec::new(),
            hot: Hot::default(),
        }
    }

    fn start(&mut self, action: Action) {
        if self.job.is_some() || self.quit.load(Ordering::Relaxed) {
            return;
        }
        if matches!(action, Action::Refresh) {
            self.daemon = lock::daemon_is_active();
            self.next_read = Instant::now() + REFRESH;
        } else {
            self.notice = None;
        }
        self.doing = describe(&action);
        self.effect = match &action {
            Action::Store { file, slot, .. } => Some((file.media, *slot, true)),
            Action::Delete(media, slot) => Some((*media, *slot, false)),
            _ => None,
        };
        if let Action::Clock(h24) = action {
            self.clock_shown = Some(h24);
        }
        match Job::start(action, self.quit.clone()) {
            Ok(job) => self.job = Some(job),
            Err(e) => self.notice = Some(Notice::Failed(format!("{e:#}"))),
        }
    }

    /// Starts what Apply stands for; the preview is dropped once it is on the panel.
    fn apply(&mut self, action: Action) {
        self.applying = true;
        match confirmation(&action) {
            Some((title, button)) => self.confirm = Some((title, button, action)),
            None => self.start(action),
        }
    }

    fn revert(&mut self) {
        self.mode = None;
        self.pick = None;
        self.file = None;
        self.preview = None;
        self.target = None;
    }

    fn finish(&mut self, ctx: &egui::Context, kind: Kind, result: anyhow::Result<Outcome>) {
        if matches!(kind, Kind::Upload | Kind::Command) {
            self.next_read = Instant::now();
        }
        let applied = std::mem::take(&mut self.applying);
        match result {
            Ok(Outcome::Status(status)) => {
                self.brightness = status.brightness;
                self.read_page(&status);
                self.gallery.sync(&status.storage);
                self.status = Some(status);
                self.offline = None;
                self.read_at = Some(Instant::now());
            }
            Ok(Outcome::Busy) => {}
            Ok(Outcome::Prepared(file)) if self.adopting.is_some() => {
                let Some((media, slot)) = self.adopting.take() else {
                    return;
                };
                let name = slot_name(media, slot);
                self.notice = if file.media != media {
                    Some(Notice::Failed(format!(
                        "That file is not a {}; pick the one stored in {name}.",
                        if media == Media::Gif {
                            "GIF"
                        } else {
                            "picture"
                        }
                    )))
                } else if let Err(e) = self.gallery.adopt(media, slot, &file.data) {
                    Some(Notice::Failed(format!("{e:#}")))
                } else {
                    if let Some(status) = &self.status {
                        self.gallery.sync(&status.storage);
                    }
                    self.toast = Some((format!("{name} now shows that file"), Instant::now()));
                    None
                };
            }
            Ok(Outcome::Prepared(file)) => {
                self.preview = file.preview.as_ref().map(|rgba| {
                    let size = [WIDTH as usize, HEIGHT as usize];
                    let image = egui::ColorImage::from_rgba_unmultiplied(size, rgba);
                    ctx.load_texture("preview", image, TextureOptions::LINEAR)
                });
                self.library = file.media;
                // An empty slot picked before the file came in is where it goes.
                self.target = self
                    .selected
                    .filter(|&slot| {
                        self.status
                            .as_ref()
                            .is_some_and(|s| !s.storage.is_used(file.media, slot))
                    })
                    .filter(|_| self.library == file.media);
                self.file = Some(file);
                self.mode = Some(Mode::Files);
                self.pick = None;
            }
            Ok(Outcome::Done) => {
                if let Some((media, slot, false)) = self.effect.take()
                    && self.pick == Some(Pick::Stored(media, slot))
                {
                    self.pick = None;
                }
                if applied {
                    self.revert();
                }
                let done = std::mem::take(&mut self.doing.1);
                if !done.is_empty() {
                    self.toast = Some((done, Instant::now()));
                }
                self.notice = None;
            }
            Err(e) if kind == Kind::Refresh => {
                self.offline = Some(format!("{e:#}"));
                self.status = None;
            }
            Err(e) => self.notice = Some(Notice::Failed(format!("{e:#}"))),
        }
    }

    /// What `ryujin run` would put on the sensor page now, read the way it reads it.
    fn read_page(&mut self, status: &Status) {
        let config = Config::load().unwrap_or_default();
        self.hot = config.hot.clone();
        self.sensors.sample();
        self.page = config
            .lines
            .iter()
            .map(|line| {
                let value = line
                    .sensor
                    .iter()
                    .map(|s| {
                        self.sensors
                            .read(s, &status.coolant)
                            .map_or("--".into(), reading)
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                (line.label.clone(), value)
            })
            .collect();
    }

    /// The mode the Display page is on: the one picked, else what the panel shows.
    fn shown_mode(&self) -> Mode {
        if self.file.is_some() {
            return Mode::Files;
        }
        self.mode
            .or_else(|| self.status.as_ref().map(|s| Mode::of(s.screen)))
            .unwrap_or(Mode::Rog)
    }

    /// What Apply would do now, if anything.
    fn pending(&self) -> Option<Action> {
        let status = self.status.as_ref()?;
        if let Some(file) = &self.file {
            let (slot, replace) = destination(&status.storage, file.media, self.target)?;
            return Some(Action::Store {
                file: file.clone(),
                slot,
                replace,
                show: true,
            });
        }
        pick_action(self.pick?, status, self.clock_shown)
    }

    // --- layout ----------------------------------------------------------------

    fn sidebar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
            let painter = ui.painter();
            painter.circle_stroke(rect.center(), 10.0, Stroke::new(4.0, COOLANT));
            painter.circle_filled(rect.center(), 3.0, LIGHT);
            ui.label(
                RichText::new("ryujin-lcd")
                    .font(theme::bold(18.0))
                    .color(TEXT),
            );
        });
        ui.add_space(4.0);
        match &self.status {
            Some(status) => {
                ui.label(RichText::new(status.model).color(TEXT));
                ui.label(
                    RichText::new(format!("Firmware {}", status.firmware))
                        .color(DIM)
                        .small(),
                );
            }
            None => {
                ui.label(RichText::new("Looking for the cooler").color(DIM));
            }
        }
        ui.add_space(24.0);
        for (key, (section, label)) in SECTIONS.into_iter().enumerate() {
            let item = nav_item(ui, label, self.section == section)
                .on_hover_text(format!("Ctrl+{}", key + 1));
            if item.clicked() {
                self.section = section;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
                let color = if self.daemon { ACCENT } else { FAINT };
                ui.painter().circle_filled(rect.center(), 4.0, color);
                let text = if self.daemon {
                    "ryujin run is running"
                } else {
                    "ryujin run is off"
                };
                ui.label(RichText::new(text).color(DIM).small());
            })
            .response
            .on_hover_text(
                "`ryujin run` shows the sensor page while the machine is hot, and takes the \
                 screen back a minute or so after you change it here.",
            );
            if let Some(status) = &self.status {
                ui.add_space(6.0);
                storage_meter(ui, &status.storage);
            }
        });
    }

    /// The panel on the left: what it shows, or the preview of what was picked.
    fn panel_column(&mut self, ui: &mut Ui) -> Option<Action> {
        let mut action = None;
        let (content, previewing) = self.panel_content(ui);
        mirror::show(ui, &content);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (rect, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
            let (dot, text) = match (&self.status, previewing) {
                (None, _) => (FAINT, "No cooler".to_owned()),
                (Some(_), Some(text)) => (ACCENT, text),
                (Some(status), None) => {
                    (DIM, format!("On the panel: {}", screen_name(status.screen)))
                }
            };
            ui.painter().circle_filled(rect.center(), 4.0, dot);
            ui.label(RichText::new(text).color(TEXT));
        });
        let Some(status) = &self.status else {
            ui.add_space(16.0);
            match &self.offline {
                Some(error) => offline(ui, error),
                None => {
                    ui.label(RichText::new("Reading the cooler…").color(DIM));
                }
            }
            return None;
        };
        ui.add_space(24.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Brightness").color(DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{}%", self.brightness))
                        .font(theme::mono(15.0))
                        .color(TEXT),
                );
            });
        });
        ui.spacing_mut().slider_width = mirror::size().x;
        let slider = ui
            .add_enabled(
                self.job.is_none(),
                egui::Slider::new(&mut self.brightness, 0..=100).show_value(false),
            )
            .on_hover_text("Applies when you let go.");
        let down = slider.is_pointer_button_down_on() || slider.dragged();
        if !down && (self.dragging || slider.changed()) {
            action = Some(Action::Brightness(self.brightness));
        }
        self.dragging = down;
        ui.add_space(24.0);
        let water = status.coolant.temperature;
        let limit = self.hot.water;
        ui.label(RichText::new("Coolant").color(DIM));
        ui.label(
            RichText::new(format!("{water:.1} °C"))
                .font(theme::mono(36.0))
                .color(heat_color(water, limit, ACCENT)),
        );
        gauge(ui, water, limit);
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 32.0;
            for (label, value) in [
                ("Pump", status.coolant.pump_rpm),
                ("Pump fan", status.coolant.fan_rpm),
            ] {
                ui.vertical(|ui| {
                    ui.label(RichText::new(label).color(DIM));
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(
                            RichText::new(value.to_string())
                                .font(theme::mono(22.0))
                                .color(TEXT),
                        );
                        ui.label(RichText::new("rpm").color(DIM));
                    });
                });
            }
        });
        action
    }

    /// What the drawing of the panel shows, and the caption when it is a preview.
    fn panel_content<'a>(&'a self, ui: &Ui) -> (mirror::Content<'a>, Option<String>) {
        let Some(status) = &self.status else {
            return (mirror::Content::Offline, None);
        };
        let content = |screen, file, h24| mirror::Content::Screen {
            screen,
            brightness: self.brightness,
            page: &self.page,
            file,
            h24,
        };
        let h24 = self.clock_shown.unwrap_or(true);
        if self.section == Section::Settings {
            let caption = "Preview of the sensor page".to_owned();
            return (content(Screen::Sensors, None, h24), Some(caption));
        }
        if let Some(file) = &self.file {
            let screen = match file.media {
                Media::Gif => Screen::Gif(SLOTS),
                Media::Jpg => Screen::Picture,
            };
            let caption = "Preview of the new file".to_owned();
            return (content(screen, self.preview.as_ref(), h24), Some(caption));
        }
        let previewing = self.pending().is_some();
        match (self.pick, self.mode) {
            (Some(pick), _) if previewing => {
                let caption = Some(format!("Preview: {}", pick_name(pick)));
                let content = match pick {
                    Pick::Rog => content(Screen::Rog, None, h24),
                    Pick::Clock(format) => content(Screen::Clock, None, format),
                    Pick::Stored(Media::Gif, slot) => content(
                        Screen::Gif(slot),
                        animate(ui, &self.gallery, Media::Gif, slot),
                        h24,
                    ),
                    Pick::Stored(Media::Jpg, slot) => {
                        content(Screen::Picture, self.gallery.still(Media::Jpg, slot), h24)
                    }
                };
                (content, caption)
            }
            (_, Some(Mode::Sensors)) if status.screen != Screen::Sensors => (
                content(Screen::Sensors, None, h24),
                Some("Preview of the sensor page".to_owned()),
            ),
            _ => {
                let file = match status.screen {
                    Screen::Gif(slot) => animate(ui, &self.gallery, Media::Gif, slot),
                    _ => None,
                };
                (content(status.screen, file, h24), None)
            }
        }
    }

    fn display_view(&mut self, ui: &mut Ui) -> Option<Action> {
        let status = self.status.as_ref()?;
        let mut action = None;
        ui.label(
            RichText::new("What the panel shows")
                .font(theme::bold(20.0))
                .color(TEXT),
        );
        ui.add_space(12.0);
        let before = self.shown_mode();
        let mut mode = before;
        theme::segmented(
            ui,
            &mut mode,
            &[
                (Mode::Rog, "Animation"),
                (Mode::Files, "Your files"),
                (Mode::Clock, "Clock"),
                (Mode::Sensors, "Sensors"),
            ],
        );
        if mode != before {
            self.file = None;
            self.preview = None;
            self.target = None;
            self.mode = Some(mode);
            self.pick = match mode {
                Mode::Rog => Some(Pick::Rog),
                Mode::Clock => Some(Pick::Clock(self.clock_shown.unwrap_or(true))),
                Mode::Files => self.selected.and_then(|slot| {
                    status
                        .storage
                        .is_used(self.library, slot)
                        .then_some(Pick::Stored(self.library, slot))
                }),
                Mode::Sensors => None,
            };
        }
        ui.add_space(20.0);
        let mut adopt = None;
        let mut browse = None;
        match mode {
            Mode::Rog => {
                let current = self.pick.unwrap_or(Pick::Rog) == Pick::Rog;
                ui.horizontal(|ui| {
                    if option_tile(ui, "ROG animation", current, |p, r| {
                        mirror::ring(p, r.center(), 0.5);
                    })
                    .clicked()
                    {
                        self.pick = Some(Pick::Rog);
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("The animation built into the cooler.").color(DIM));
            }
            Mode::Clock => {
                let picked = match self.pick {
                    Some(Pick::Clock(format)) => format,
                    _ => self.clock_shown.unwrap_or(true),
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    for (format, label) in [(true, "24-hour"), (false, "12-hour")] {
                        let tile = option_tile(ui, label, picked == format, |p, r| {
                            mirror::clock(p, r.center(), format, 0.42);
                        });
                        if tile.clicked() {
                            self.pick = Some(Pick::Clock(format));
                        }
                    }
                });
                ui.add_space(8.0);
                ui.label(
                    RichText::new("The cooler takes the time from this computer when you apply.")
                        .color(DIM),
                );
            }
            Mode::Sensors => {
                ui.label("The sensor page shows the lines set under Sensor page.");
                ui.label(
                    RichText::new("`ryujin run` draws it and keeps its readings current.")
                        .color(DIM),
                );
                ui.add_space(8.0);
                if !self.daemon {
                    ui.label(
                        RichText::new(
                            "ryujin run is off, so nothing would keep it current. Start it with \
                             `systemctl --user start ryujin`.",
                        )
                        .color(AMBER),
                    );
                    ui.add_space(8.0);
                }
                if theme::secondary(ui, "Edit the lines").clicked() {
                    self.section = Section::Settings;
                }
            }
            Mode::Files => {
                (adopt, browse, action) = self.files(ui);
            }
        }
        ui.add_space(28.0);
        ui.separator();
        ui.add_space(12.0);
        let pending = self.pending();
        let (mut apply, mut store_only, mut revert) = (false, false, false);
        ui.horizontal(|ui| {
            let summary = match (&pending, mode) {
                (Some(Action::Store { slot, replace, .. }), _) => {
                    let media = self.library;
                    if *replace {
                        format!(
                            "Replaces {} and shows the new file.",
                            slot_name(media, *slot)
                        )
                    } else {
                        format!("Stores it in {} and shows it.", slot_name(media, *slot))
                    }
                }
                (Some(_), _) => "Apply to put the preview on the panel.".to_owned(),
                (None, Mode::Sensors) => "`ryujin run` puts this page up, not this window.".into(),
                (None, _) if self.file.is_some() => {
                    "Every slot is in use: pick one to replace.".into()
                }
                (None, _) => "This is what the panel shows.".to_owned(),
            };
            ui.label(RichText::new(summary).color(DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if self.file.is_some() {
                    "Store and show"
                } else {
                    "Apply"
                };
                apply = ui
                    .add_enabled_ui(pending.is_some(), |ui| theme::primary(ui, label))
                    .inner
                    .on_hover_text("Ctrl+Enter")
                    .clicked();
                let dirty = self.file.is_some() || self.pick.is_some() || self.mode.is_some();
                revert = ui
                    .add_enabled_ui(dirty, |ui| theme::secondary(ui, "Revert"))
                    .inner
                    .on_hover_text("Esc")
                    .clicked();
                if matches!(pending, Some(Action::Store { .. })) {
                    store_only = theme::secondary(ui, "Store only")
                        .on_hover_text("Keeps the panel as it is")
                        .clicked();
                }
            });
        });
        if revert {
            self.revert();
        } else if (apply || store_only)
            && let Some(mut pending) = pending
        {
            if let Action::Store { show, .. } = &mut pending {
                *show = !store_only;
            }
            action = Some(pending);
            self.applying = true;
        }
        if self.daemon {
            ui.add_space(6.0);
            ui.label(
                RichText::new("ryujin run is on and takes the panel back when the machine is hot.")
                    .color(DIM)
                    .small(),
            );
        }
        if let Some(key) = adopt
            && let Some(path) = pick_file()
        {
            self.adopting = Some(key);
            return Some(Action::Prepare(path));
        }
        if let Some(target) = browse
            && let Some(path) = pick_file()
        {
            self.selected = target;
            return Some(Action::Prepare(path));
        }
        action
    }

    /// The stored files and the new one. Returns a slot to pick an original for, a request to
    /// browse for a new file (with the slot it should go to), and an action.
    #[allow(clippy::type_complexity)]
    fn files(&mut self, ui: &mut Ui) -> (Option<(Media, u8)>, Option<Option<u8>>, Option<Action>) {
        let (mut adopt, mut browse, mut action) = (None, None, None);
        let Some(status) = &self.status else {
            return (adopt, browse, action);
        };
        let busy = self.job.is_some();
        ui.horizontal(|ui| {
            let before = self.library;
            if self.file.is_none() {
                theme::segmented(
                    ui,
                    &mut self.library,
                    &[(Media::Gif, "GIFs"), (Media::Jpg, "Pictures")],
                );
            }
            if before != self.library {
                self.selected = None;
                self.pick = None;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled_ui(!busy, |ui| theme::secondary(ui, "Upload file…"))
                    .inner
                    .on_hover_text("Ctrl+O, or drop a file on the window")
                    .clicked()
                {
                    browse = Some(None);
                }
            });
        });
        ui.add_space(6.0);
        ui.label(
            RichText::new(format!(
                "GIF, PNG, JPEG, WebP or BMP, cropped to 320 × 240 · {:.1} MB free",
                status.storage.free_kb as f32 / 1024.0
            ))
            .color(DIM)
            .small(),
        );
        ui.add_space(12.0);
        let media = self.library;
        let marked = match (&self.file, self.pick) {
            (Some(file), _) => destination(&status.storage, file.media, self.target).map(|d| d.0),
            (None, Some(Pick::Stored(m, slot))) if m == media => Some(slot),
            _ => self.selected,
        };
        let grid = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 24.0;
            let picked = slot_grid(
                ui,
                vec2(96.0, 72.0),
                |slot| SlotLook::of(status, media, slot, &self.gallery),
                marked,
            );
            ui.vertical(|ui| {
                ui.set_width(ui.available_width().min(260.0));
                if let Some(file) = &self.file {
                    let name = file.path.file_name().map_or_else(
                        || file.path.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    ui.label(RichText::new(name).font(theme::bold(16.0)));
                    ui.label(
                        RichText::new(format!(
                            "A {} of {} KB",
                            if file.media == Media::Gif {
                                "GIF"
                            } else {
                                "picture"
                            },
                            file.data.len().div_ceil(1024)
                        ))
                        .color(DIM),
                    );
                    ui.add_space(8.0);
                    match destination(&status.storage, file.media, self.target) {
                        None => {
                            ui.label(
                                RichText::new("Every slot is in use. Pick one to replace.")
                                    .color(AMBER),
                            );
                        }
                        Some((slot, true)) => {
                            ui.label(
                                RichText::new(format!("Replaces {}", slot_name(media, slot)))
                                    .color(AMBER),
                            );
                        }
                        Some((slot, false)) => {
                            ui.label(format!("Goes to {}", slot_name(media, slot)));
                        }
                    }
                    ui.label(
                        RichText::new("Pick another slot in the grid to change it.")
                            .color(DIM)
                            .small(),
                    );
                    return;
                }
                let Some(slot) = marked else {
                    ui.label(RichText::new("Pick a file to preview it on the panel.").color(DIM));
                    return;
                };
                let look = SlotLook::of(status, media, slot, &self.gallery);
                ui.label(
                    RichText::new(capitalized(&slot_name(media, slot))).font(theme::bold(16.0)),
                );
                ui.label(RichText::new(look.sentence()).color(DIM));
                ui.add_space(10.0);
                if !look.used {
                    if ui
                        .add_enabled_ui(!busy, |ui| theme::secondary(ui, "Upload here…"))
                        .inner
                        .clicked()
                    {
                        browse = Some(Some(slot));
                    }
                    return;
                }
                if look.file.is_none() {
                    ui.label(
                        RichText::new("No picture of it here: the cooler cannot send files back.")
                            .color(DIM)
                            .small(),
                    );
                    if ui
                        .add_enabled_ui(!busy, |ui| theme::secondary(ui, "Pick its original…"))
                        .inner
                        .on_hover_text(
                            "Choose the file that was stored here, to see it in this window. \
                             Nothing is sent to the cooler.",
                        )
                        .clicked()
                    {
                        adopt = Some((media, slot));
                    }
                    ui.add_space(6.0);
                }
                let delete = ui.add_enabled_ui(!look.on_screen && !busy, |ui| {
                    theme::secondary(ui, "Delete…")
                });
                delete
                    .response
                    .on_disabled_hover_text("It is on the panel. Show something else first.");
                if delete.inner.clicked() {
                    action = Some(Action::Delete(media, slot));
                }
            });
            picked
        });
        if let Some(slot) = grid.inner {
            if self.file.is_some() {
                self.target = Some(slot);
            } else {
                self.selected = Some(slot);
                self.pick = status
                    .storage
                    .is_used(media, slot)
                    .then_some(Pick::Stored(media, slot));
            }
        }
        (adopt, browse, action)
    }

    fn settings_view(&mut self, ui: &mut Ui) {
        ui.label(
            RichText::new("Sensor page")
                .font(theme::bold(20.0))
                .color(TEXT),
        );
        ui.add_space(12.0);
        match &mut self.settings {
            Ok(settings) => settings.ui(ui),
            Err(e) => {
                ui.colored_label(HEAT, format!("{e:#}"));
            }
        }
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal_centered(|ui| {
            if let Some(job) = &self.job {
                ui.spinner();
                ui.label(RichText::new(&self.doing.0).color(TEXT));
                if job.kind == Kind::Upload {
                    let percent = job.progress.percent.load(Ordering::Relaxed);
                    ui.add(
                        egui::ProgressBar::new(percent as f32 / 100.0)
                            .desired_width(240.0)
                            .fill(ACCENT)
                            .show_percentage(),
                    );
                    if job.progress.cancel.load(Ordering::Relaxed)
                        || self.quit.load(Ordering::Relaxed)
                    {
                        ui.label(RichText::new("Cancelling, cleaning up the slot…").color(AMBER));
                    } else if ui.button("Cancel").clicked() {
                        job.progress.cancel.store(true, Ordering::Relaxed);
                    }
                }
            } else if let Some(Notice::Failed(text)) = &self.notice {
                ui.label(RichText::new(text).color(HEAT));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let idle = self.job.is_none() && !self.dragging;
                if ui
                    .add_enabled(idle, egui::Button::new("Refresh"))
                    .on_hover_text("F5")
                    .clicked()
                {
                    self.start(Action::Refresh);
                }
                if let Some(at) = self.read_at {
                    let secs = at.elapsed().as_secs();
                    let text = if secs < 2 {
                        "Updated just now".into()
                    } else {
                        format!("Updated {secs} s ago")
                    };
                    ui.label(RichText::new(text).color(DIM).small());
                }
            });
        });
    }

    fn take_dropped_file(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped
            && self.job.is_none()
        {
            self.section = Section::Display;
            self.start(Action::Prepare(path));
        }
    }

    /// Ctrl+1 and Ctrl+2 switch sections, F5 or Ctrl+R reads the cooler, Ctrl+O picks a file,
    /// Ctrl+Enter applies and Esc reverts.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let pressed = |modifiers, key| {
            ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(modifiers, key)))
        };
        for (key, (section, _)) in [egui::Key::Num1, egui::Key::Num2].into_iter().zip(SECTIONS) {
            if pressed(egui::Modifiers::COMMAND, key) {
                self.section = section;
            }
        }
        let refresh = pressed(egui::Modifiers::NONE, egui::Key::F5)
            || pressed(egui::Modifiers::COMMAND, egui::Key::R);
        if refresh && !self.dragging {
            self.start(Action::Refresh);
        }
        if self.job.is_some() || self.confirm.is_some() {
            return;
        }
        if pressed(egui::Modifiers::COMMAND, egui::Key::O) {
            self.section = Section::Display;
            if let Some(path) = pick_file() {
                self.start(Action::Prepare(path));
            }
        }
        if self.section == Section::Display {
            if pressed(egui::Modifiers::COMMAND, egui::Key::Enter)
                && let Some(action) = self.pending()
            {
                self.apply(action);
            }
            if pressed(egui::Modifiers::NONE, egui::Key::Escape) {
                self.revert();
            }
        }
    }

    fn toast(&self, ctx: &egui::Context) {
        let Some((text, at)) = &self.toast else {
            return;
        };
        let left = TOAST.saturating_sub(at.elapsed()).as_secs_f32();
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -64.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_opacity((left / 0.4).clamp(0.0, 1.0));
                Frame::NONE
                    .fill(RISE)
                    .stroke(Stroke::new(1.0, LINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(18, 10))
                    .show(ui, |ui| {
                        ui.label(RichText::new(text.as_str()).color(TEXT));
                    });
            });
    }

    /// While a file is dragged over the window, says what dropping it does.
    fn drop_hint(&self, ctx: &egui::Context) {
        if ctx.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        let rect = ctx.content_rect().shrink(16.0);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("drop"),
        ));
        painter.rect(
            rect,
            CornerRadius::same(14),
            INK.gamma_multiply(0.88),
            Stroke::new(2.0, ACCENT),
            StrokeKind::Inside,
        );
        painter.text(
            rect.center() - vec2(0.0, 12.0),
            Align2::CENTER_CENTER,
            "Drop to preview it on the panel",
            theme::bold(22.0),
            TEXT,
        );
        painter.text(
            rect.center() + vec2(0.0, 18.0),
            Align2::CENTER_CENTER,
            "Nothing is stored until you apply.",
            theme::body(14.0),
            DIM,
        );
    }
}

/// The frame of a stored file to draw now, asking for a repaint when the next one is due.
fn animate<'a>(ui: &Ui, gallery: &'a Gallery, media: Media, slot: u8) -> Option<&'a TextureHandle> {
    let time = ui.input(|i| i.time);
    let (texture, next) = gallery.frame(media, slot, time)?;
    if next != Duration::MAX {
        ui.ctx().request_repaint_after(next);
    }
    Some(texture)
}

fn pick_file() -> Option<std::path::PathBuf> {
    rfd::FileDialog::new()
        .add_filter(
            "GIF or picture",
            &["gif", "png", "jpg", "jpeg", "webp", "bmp"],
        )
        .pick_file()
}

/// What Apply does for a pick, or nothing when the panel already shows it.
fn pick_action(pick: Pick, status: &Status, clock_shown: Option<bool>) -> Option<Action> {
    match pick {
        Pick::Rog => (status.screen != Screen::Rog).then_some(Action::Rog),
        Pick::Clock(h24) => {
            let same = status.screen == Screen::Clock && clock_shown == Some(h24);
            (!same).then_some(Action::Clock(h24))
        }
        Pick::Stored(media, slot) => {
            let shown = media == Media::Gif && status.screen == Screen::Gif(slot);
            let pending = status.pending.contains(&(media, slot));
            (status.storage.is_used(media, slot) && !shown)
                .then_some(Action::Show(media, slot, pending))
        }
    }
}

fn pick_name(pick: Pick) -> String {
    match pick {
        Pick::Rog => "ROG animation".into(),
        Pick::Clock(true) => "24-hour clock".into(),
        Pick::Clock(false) => "12-hour clock".into(),
        Pick::Stored(media, slot) => capitalized(&slot_name(media, slot)),
    }
}

/// A choice drawn as a small panel, with its name below.
fn option_tile(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    draw: impl FnOnce(&egui::Painter, Rect),
) -> egui::Response {
    let screen = vec2(160.0, 120.0);
    let (rect, response) = ui.allocate_exact_size(screen + vec2(0.0, 28.0), Sense::click());
    let tile = Rect::from_min_size(rect.min, screen);
    let radius = CornerRadius::same(8);
    let painter = ui.painter();
    painter.rect_filled(tile, radius, Color32::BLACK);
    draw(&painter.with_clip_rect(tile), tile);
    mark(ui, tile, radius, selected, response.hovered());
    theme::focus_ring(ui, tile, radius, &response);
    ui.painter().text(
        pos2(tile.center().x, tile.bottom() + 16.0),
        Align2::CENTER_CENTER,
        label,
        if selected {
            theme::bold(14.0)
        } else {
            theme::body(14.0)
        },
        if selected { TEXT } else { DIM },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Selection by more than colour: an accent outline and a check badge.
fn mark(ui: &Ui, rect: Rect, radius: CornerRadius, selected: bool, hovered: bool) {
    let painter = ui.painter();
    if selected {
        painter.rect_stroke(
            rect.expand(2.0),
            radius,
            Stroke::new(2.0, ACCENT),
            StrokeKind::Outside,
        );
        let c = rect.right_top() + vec2(-12.0, 12.0);
        painter.circle_filled(c, 9.0, ACCENT);
        painter.line_segment(
            [c + vec2(-4.0, 0.0), c + vec2(-1.0, 3.0)],
            Stroke::new(2.0, INK),
        );
        painter.line_segment(
            [c + vec2(-1.0, 3.0), c + vec2(4.5, -3.5)],
            Stroke::new(2.0, INK),
        );
    } else if hovered {
        painter.rect_stroke(
            rect.expand(2.0),
            radius,
            Stroke::new(1.0, DIM),
            StrokeKind::Outside,
        );
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if ctx.input(|i| i.viewport().close_requested()) {
            self.quit.store(true, Ordering::Relaxed);
        }
        if let Some(job) = &mut self.job
            && let Some(result) = job.poll()
        {
            let kind = job.kind;
            self.job = None;
            self.finish(ctx, kind, result);
        }
        self.take_dropped_file(ctx);
        self.shortcuts(ctx);
        self.gallery.poll(ctx);
        if self
            .toast
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() >= TOAST)
        {
            self.toast = None;
        }
        if self.quit.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(if self.job.is_some() {
                ViewportCommand::CancelClose
            } else {
                ViewportCommand::Close
            });
        } else if self.job.is_none()
            && self.confirm.is_none()
            && !self.dragging
            && Instant::now() >= self.next_read
        {
            self.start(Action::Refresh);
        }
        ctx.request_repaint_after(if self.job.is_some() || self.toast.is_some() {
            Duration::from_millis(50)
        } else {
            Duration::from_secs(1)
        });
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.toast(ui.ctx());
        egui::Panel::bottom("status")
            .exact_size(44.0)
            .frame(
                Frame::NONE
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(20, 6))
                    .stroke(Stroke::new(1.0, LINE)),
            )
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("sections")
            .exact_size(232.0)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(PANEL)
                    .inner_margin(Margin::symmetric(18, 22)),
            )
            .show(ui, |ui| self.sidebar(ui));
        egui::CentralPanel::default()
            .frame(
                Frame::NONE
                    .fill(INK)
                    .inner_margin(Margin::symmetric(32, 28)),
            )
            .show(ui, |ui| {
                let action = ui
                    .horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 40.0;
                        let left = ui
                            .vertical(|ui| {
                                ui.set_width(mirror::size().x);
                                self.panel_column(ui)
                            })
                            .inner;
                        let right = ui
                            .vertical(|ui| {
                                // Long lines and far-apart controls are hard to follow.
                                ui.set_max_width(640.0);
                                egui::ScrollArea::vertical()
                                    .id_salt(self.section as u8)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| match self.section {
                                        Section::Settings => {
                                            self.settings_view(ui);
                                            None
                                        }
                                        Section::Display => {
                                            ui.add_enabled_ui(self.job.is_none(), |ui| {
                                                self.display_view(ui)
                                            })
                                            .inner
                                        }
                                    })
                                    .inner
                            })
                            .inner;
                        left.or(right)
                    })
                    .inner;
                if let Some(action) = action {
                    if std::mem::take(&mut self.applying) {
                        self.apply(action);
                    } else {
                        match confirmation(&action) {
                            Some((title, button)) => self.confirm = Some((title, button, action)),
                            None => self.start(action),
                        }
                    }
                }
            });
        self.drop_hint(ui.ctx());
        if let Some((title, button, _)) = &self.confirm {
            let mut accept = false;
            let mut cancel = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm")).show(ui.ctx(), |ui| {
                ui.set_width(340.0);
                ui.label(RichText::new(title.as_str()).font(theme::bold(18.0)));
                ui.label(RichText::new("The file in that slot is gone for good.").color(DIM));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    accept = theme::danger(ui, button).clicked();
                    cancel = theme::secondary(ui, "Keep it").clicked();
                });
            });
            if cancel || modal.should_close() {
                self.confirm = None;
                self.applying = false;
            } else if accept && let Some((_, _, action)) = self.confirm.take() {
                self.start(action);
            }
        }
    }
}

// --- pieces ----------------------------------------------------------------------

fn nav_item(ui: &mut Ui, label: &str, selected: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, CornerRadius::same(7), RISE);
        let bar = Rect::from_min_size(rect.min + vec2(0.0, 9.0), vec2(3.0, 20.0));
        painter.rect_filled(bar, CornerRadius::same(2), ACCENT);
    } else if response.hovered() {
        painter.rect_filled(
            rect,
            CornerRadius::same(7),
            Color32::from_rgb(0x18, 0x1F, 0x29),
        );
    }
    let font = if selected {
        theme::bold(15.0)
    } else {
        theme::body(15.0)
    };
    let color = if selected { TEXT } else { DIM };
    painter.text(
        rect.left_center() + vec2(16.0, 0.0),
        Align2::LEFT_CENTER,
        label,
        font,
        color,
    );
    theme::focus_ring(ui, rect, CornerRadius::same(7), &response);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn storage_meter(ui: &mut Ui, storage: &Storage) {
    let total = storage.total_kb.max(1) as f32;
    let used = total - storage.free_kb as f32;
    ui.label(
        RichText::new(format!(
            "{} GIFs and {} pictures",
            storage.used(Media::Gif).len(),
            storage.used(Media::Jpg).len()
        ))
        .color(DIM)
        .small(),
    );
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(3), RISE);
    let fill = Rect::from_min_size(rect.min, vec2(rect.width() * used / total, rect.height()));
    ui.painter().rect_filled(fill, CornerRadius::same(3), DIM);
    ui.label(
        RichText::new(format!(
            "{:.1} MB free of {:.1} MB",
            storage.free_kb as f32 / 1024.0,
            total / 1024.0
        ))
        .color(TEXT)
        .small(),
    );
}

/// The coolant between 20 and 60 °C, with the limit that turns `ryujin run` to the sensors.
fn gauge(ui: &mut Ui, water: f64, limit: f64) {
    let (lo, hi) = (20.0, 60.0);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    let painter = ui.painter();
    let bar = Rect::from_min_size(rect.min + vec2(0.0, 4.0), vec2(rect.width(), 6.0));
    let x = |v: f64| bar.left() + bar.width() * (((v - lo) / (hi - lo)).clamp(0.0, 1.0) as f32);
    painter.rect_filled(bar, CornerRadius::same(3), RISE);
    let filled = Rect::from_min_max(bar.min, pos2(x(water), bar.max.y));
    painter.rect_filled(
        filled,
        CornerRadius::same(3),
        heat_color(water, limit, ACCENT),
    );
    let at = x(limit);
    painter.line_segment(
        [pos2(at, bar.top() - 4.0), pos2(at, bar.bottom() + 4.0)],
        Stroke::new(2.0, if water >= limit { HEAT } else { DIM }),
    );
    painter.text(
        pos2(at, bar.bottom() + 6.0),
        Align2::CENTER_TOP,
        format!("{limit:.0} °C, sensors take over"),
        theme::body(11.5),
        DIM,
    );
}

/// Cool, close to the limit, or over it: a blend of cyan and red would pass through grey.
fn heat_color(water: f64, limit: f64, cool: Color32) -> Color32 {
    if water >= limit {
        HEAT
    } else if water >= limit - 5.0 {
        AMBER
    } else {
        cool
    }
}

fn offline(ui: &mut Ui, error: &str) {
    ui.label(
        RichText::new("The cooler is not answering")
            .font(theme::bold(20.0))
            .color(AMBER),
    );
    ui.add_space(4.0);
    ui.label(RichText::new(error).color(TEXT));
    ui.add_space(4.0);
    ui.label(
        RichText::new(
            "Check its USB cable and the udev rule from the README. This window keeps trying.",
        )
        .color(DIM),
    );
}

/// How one slot is drawn and described.
struct SlotLook<'a> {
    used: bool,
    pending: bool,
    on_screen: bool,
    file: Option<&'a TextureHandle>,
}

impl<'a> SlotLook<'a> {
    fn of(status: &Status, media: Media, slot: u8, gallery: &'a Gallery) -> Self {
        Self {
            used: status.storage.is_used(media, slot),
            pending: status.pending.contains(&(media, slot)),
            on_screen: media == Media::Gif && status.screen == Screen::Gif(slot),
            file: gallery.still(media, slot),
        }
    }

    fn sentence(&self) -> &'static str {
        match (self.used, self.pending, self.on_screen) {
            (_, _, true) => "On the panel now.",
            (true, true, _) => {
                "Its upload did not finish, so the file may be damaged. Show it to check it, or delete it."
            }
            (true, false, _) => "Holds a file.",
            (false, true, _) => "Empty. An upload here did not finish.",
            (false, false, _) => "Empty.",
        }
    }
}

/// Sixteen slots, four by four. Returns the slot clicked.
fn slot_grid<'a>(
    ui: &mut Ui,
    tile: egui::Vec2,
    look: impl Fn(u8) -> SlotLook<'a>,
    selected: Option<u8>,
) -> Option<u8> {
    let gap = if tile.x > 60.0 { 10.0 } else { 6.0 };
    let (area, _) = ui.allocate_exact_size(
        vec2(4.0 * tile.x + 3.0 * gap, 4.0 * tile.y + 3.0 * gap),
        Sense::hover(),
    );
    let mut picked = None;
    for slot in 0..SLOTS {
        let (row, col) = (f32::from(slot / 4), f32::from(slot % 4));
        let rect = Rect::from_min_size(
            area.min + vec2(col * (tile.x + gap), row * (tile.y + gap)),
            tile,
        );
        let l = look(slot);
        let response = ui
            .interact(rect, ui.scope_id().with(("slot", slot)), Sense::click())
            .on_hover_text(format!("Slot {slot}. {}", l.sentence()));
        let painter = ui.painter();
        let radius = CornerRadius::same(if tile.x > 60.0 { 6 } else { 4 });
        painter.rect_filled(rect, radius, if l.used { RISE } else { INK });
        if let Some(texture) = l.file {
            egui::Image::new(texture)
                .corner_radius(radius)
                .paint_at(ui, rect.shrink(1.0));
        }
        let painter = ui.painter();
        let pictured = l.file.is_some();
        let edge = if l.pending {
            Stroke::new(2.0, AMBER)
        } else if l.used {
            Stroke::new(1.0, Color32::from_rgb(0x3A, 0x47, 0x57))
        } else {
            Stroke::new(1.0, Color32::from_rgb(0x1E, 0x26, 0x31))
        };
        painter.rect_stroke(rect, radius, edge, StrokeKind::Inside);
        mark(ui, rect, radius, selected == Some(slot), response.hovered());
        theme::focus_ring(ui, rect, radius, &response);
        let big = tile.x > 60.0;
        let number_color = if l.used { TEXT } else { FAINT };
        if big {
            tag(
                painter,
                rect.left_top() + vec2(9.0, 7.0),
                Align2::LEFT_TOP,
                slot.to_string(),
                theme::bold(15.0),
                number_color,
                pictured,
            );
            let note = if l.on_screen {
                Some(("On screen", ACCENT))
            } else if l.pending {
                Some(("Unfinished", AMBER))
            } else {
                None
            };
            if let Some((text, color)) = note {
                tag(
                    painter,
                    rect.left_bottom() + vec2(9.0, -7.0),
                    Align2::LEFT_BOTTOM,
                    text.to_owned(),
                    theme::body(12.0),
                    color,
                    pictured,
                );
            }
        } else {
            tag(
                painter,
                rect.center(),
                Align2::CENTER_CENTER,
                slot.to_string(),
                theme::body(13.0),
                number_color,
                pictured,
            );
        }
        if response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            picked = Some(slot);
        }
    }
    picked
}

/// Text on a tile. Over a picture it sits on a dark backdrop so it stays legible.
fn tag(
    painter: &egui::Painter,
    at: Pos2,
    align: Align2,
    text: String,
    font: egui::FontId,
    color: Color32,
    pictured: bool,
) {
    let galley = painter.layout_no_wrap(text, font, color);
    let rect = align.anchor_size(at, galley.size());
    if pictured {
        painter.rect_filled(
            rect.expand2(vec2(5.0, 2.0)),
            CornerRadius::same(4),
            INK.gamma_multiply(0.85),
        );
    }
    painter.galley(rect.min, galley, color);
}

fn destination(storage: &Storage, media: Media, selected: Option<u8>) -> Option<(u8, bool)> {
    match selected {
        None => storage.first_free(media).map(|slot| (slot, false)),
        Some(slot) if slot < SLOTS => Some((slot, storage.is_used(media, slot))),
        _ => None,
    }
}

/// Title and button of the confirmation that destructive actions need.
fn confirmation(action: &Action) -> Option<(String, String)> {
    match action {
        Action::Delete(media, slot) => Some((
            format!("Delete {}?", slot_name(*media, *slot)),
            "Delete".into(),
        )),
        Action::Store {
            file,
            slot,
            replace: true,
            ..
        } => Some((
            format!("Replace {}?", slot_name(file.media, *slot)),
            "Replace".into(),
        )),
        _ => None,
    }
}

fn slot_name(media: Media, slot: u8) -> String {
    match media {
        Media::Gif => format!("GIF slot {slot}"),
        Media::Jpg => format!("picture slot {slot}"),
    }
}

fn screen_name(screen: Screen) -> String {
    match screen {
        Screen::Rog => "ROG animation".into(),
        Screen::Gif(slot) => format!("GIF {slot}"),
        Screen::Picture => "A stored picture".into(),
        Screen::Clock => "Clock".into(),
        Screen::Sensors => "Sensor page".into(),
        Screen::Other(kind) => format!("Unknown screen {kind:02X}"),
    }
}

/// The panel's unit glyphs are private code points; the window writes them out.
fn reading(reading: Reading) -> String {
    match reading {
        Reading::Celsius(v) => format!("{v:.0} °C"),
        Reading::Rpm(v) => format!("{v:.0} RPM"),
        Reading::Percent(v) => format!("{v:.0}%"),
    }
}

/// What the status bar says while an action runs, and once it is done.
fn describe(action: &Action) -> (String, String) {
    let pair = |a: String, b: String| (a, b);
    match action {
        Action::Refresh => pair("Reading the cooler".into(), String::new()),
        Action::Prepare(path) => pair(
            format!(
                "Converting {}",
                path.file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
            ),
            String::new(),
        ),
        Action::Rog => pair(
            "Switching to the ROG animation".into(),
            "The ROG animation is on the panel".into(),
        ),
        Action::Clock(_) => pair(
            "Switching to the clock".into(),
            "The clock is on the panel".into(),
        ),
        Action::Brightness(v) => pair(
            format!("Setting brightness to {v}%"),
            format!("Brightness set to {v}%"),
        ),
        Action::Show(media, slot, _) => pair(
            format!("Showing {}", slot_name(*media, *slot)),
            format!("{} is on the panel", capitalized(&slot_name(*media, *slot))),
        ),
        Action::Delete(media, slot) => pair(
            format!("Deleting {}", slot_name(*media, *slot)),
            format!("Deleted {}", slot_name(*media, *slot)),
        ),
        Action::Store { file, slot, .. } => pair(
            format!("Storing in {}", slot_name(file.media, *slot)),
            format!("Stored in {}", slot_name(file.media, *slot)),
        ),
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().collect::<String>() + chars.as_str()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_selection_never_authorizes_replacement() -> anyhow::Result<()> {
        let mut reply = [0; 27];
        reply[4] = 1;
        reply[18] = 3;
        reply[23..25].fill(255);
        let storage = Storage::parse(&reply)?;
        assert_eq!(destination(&storage, Media::Gif, None), None);
        assert_eq!(destination(&storage, Media::Jpg, None), Some((2, false)));
        assert_eq!(destination(&storage, Media::Jpg, Some(1)), Some((1, true)));
        assert_eq!(destination(&storage, Media::Gif, Some(SLOTS)), None);
        Ok(())
    }

    fn status(screen: Screen) -> Status {
        let mut reply = [0; 27];
        reply[4] = 1;
        reply[23] = 0b11;
        Status {
            model: "test",
            firmware: String::new(),
            coolant: ryujin_lcd::protocol::Coolant {
                temperature: 30.0,
                pump_rpm: 0,
                fan_rpm: 0,
            },
            screen,
            brightness: 100,
            storage: Storage::parse(&reply).unwrap(),
            pending: vec![(Media::Gif, 1)],
        }
    }

    #[test]
    fn apply_does_nothing_for_what_the_panel_shows() {
        let shows = |pick, screen, clock| pick_action(pick, &status(screen), clock).is_some();
        assert!(!shows(Pick::Rog, Screen::Rog, None));
        assert!(shows(Pick::Rog, Screen::Clock, None));
        // The cooler does not say which clock format it shows, so only one put there counts.
        assert!(shows(Pick::Clock(true), Screen::Clock, None));
        assert!(!shows(Pick::Clock(true), Screen::Clock, Some(true)));
        assert!(shows(Pick::Clock(false), Screen::Clock, Some(true)));
        assert!(!shows(Pick::Stored(Media::Gif, 0), Screen::Gif(0), None));
        assert!(
            !shows(Pick::Stored(Media::Gif, 5), Screen::Rog, None),
            "empty slot"
        );
        assert!(matches!(
            pick_action(Pick::Stored(Media::Gif, 1), &status(Screen::Rog), None),
            Some(Action::Show(Media::Gif, 1, true))
        ));
    }

    #[test]
    fn destructive_actions_require_confirmation() {
        let store = |replace| Action::Store {
            file: Prepared {
                path: "cat.gif".into(),
                media: Media::Gif,
                data: Arc::default(),
                preview: None,
            },
            slot: 3,
            replace,
            show: true,
        };
        assert!(confirmation(&store(false)).is_none());
        assert!(confirmation(&store(true)).is_some());
        assert!(confirmation(&Action::Delete(Media::Jpg, 3)).is_some());
    }
}
