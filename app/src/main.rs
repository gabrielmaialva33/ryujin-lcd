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

const SECTIONS: [(Section, &str); 4] = [
    (Section::Screen, "Screen"),
    (Section::Slots, "Stored files"),
    (Section::Upload, "Upload"),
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
            .with_inner_size([1080.0, 780.0])
            .with_min_inner_size([920.0, 660.0]),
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
    Screen,
    Slots,
    Upload,
    Settings,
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
    next_read: Instant,
    read_at: Option<Instant>,
    daemon: bool,
    status: Option<Status>,
    offline: Option<String>,
    notice: Option<Notice>,
    section: Section,
    brightness: u8,
    dragging: bool,
    h24: bool,
    library: Media,
    selected: Option<u8>,
    file: Option<Prepared>,
    preview: Option<TextureHandle>,
    target: Option<u8>,
    show_after: bool,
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
            next_read: Instant::now(),
            read_at: None,
            daemon: false,
            status: None,
            offline: None,
            notice: None,
            section: Section::Screen,
            brightness: 0,
            dragging: false,
            h24: true,
            library: Media::Gif,
            selected: None,
            file: None,
            preview: None,
            target: None,
            show_after: true,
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
        match Job::start(action, self.quit.clone()) {
            Ok(job) => self.job = Some(job),
            Err(e) => self.notice = Some(Notice::Failed(format!("{e:#}"))),
        }
    }

    fn finish(&mut self, ctx: &egui::Context, kind: Kind, result: anyhow::Result<Outcome>) {
        if matches!(kind, Kind::Upload | Kind::Command) {
            self.next_read = Instant::now();
        }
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
                self.file = Some(file);
            }
            Ok(Outcome::Done) => {
                // The copy of a stored file shows up with the next reading, which comes right away.
                if let Some((_, _, true)) = self.effect.take() {
                    self.preview = None;
                    self.file = None;
                    self.target = None;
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
        ui.add_space(22.0);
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

    fn hero(&mut self, ui: &mut Ui) {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 32.0;
            let content = match &self.status {
                None => mirror::Content::Offline,
                Some(status) => mirror::Content::Screen {
                    screen: status.screen,
                    brightness: status.brightness,
                    page: &self.page,
                    file: match status.screen {
                        Screen::Gif(slot) => animate(ui, &self.gallery, Media::Gif, slot),
                        _ => None,
                    },
                },
            };
            mirror::show(ui, &content);
            ui.vertical(|ui| {
                ui.add_space(6.0);
                match (&self.status, &self.offline) {
                    (Some(status), _) => self.readings(ui, status),
                    (None, Some(error)) => offline(ui, error),
                    (None, None) => {
                        ui.label(RichText::new("Reading the cooler…").color(DIM));
                    }
                }
            });
        });
    }

    fn readings(&self, ui: &mut Ui, status: &Status) {
        let water = status.coolant.temperature;
        let limit = self.hot.water;
        ui.label(RichText::new(format!("{} on the panel", screen_name(status.screen))).color(DIM));
        ui.add_space(8.0);
        ui.label(RichText::new("Coolant").color(DIM));
        ui.label(
            RichText::new(format!("{water:.1} °C"))
                .font(theme::mono(44.0))
                .color(heat_color(water, limit, ACCENT)),
        );
        gauge(ui, water, limit);
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 36.0;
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
                                .font(theme::mono(24.0))
                                .color(TEXT),
                        );
                        ui.label(RichText::new("rpm").color(DIM));
                    });
                });
            }
        });
    }

    fn screen_view(&mut self, ui: &mut Ui) -> Option<Action> {
        let status = self.status.as_ref()?;
        let mut action = None;
        ui.heading("Show on the panel");
        ui.horizontal(|ui| {
            if choice(ui, "ROG animation", status.screen == Screen::Rog).clicked() {
                action = Some(Action::Rog);
            }
            if choice(ui, "Clock", status.screen == Screen::Clock).clicked() {
                action = Some(Action::Clock(self.h24));
            }
            ui.checkbox(&mut self.h24, "24-hour clock");
        });
        ui.label(
            RichText::new("Your own files are under Stored files.")
                .color(DIM)
                .small(),
        );
        ui.add_space(18.0);
        ui.horizontal(|ui| {
            ui.heading("Brightness");
            ui.label(
                RichText::new(format!("{}%", self.brightness))
                    .font(theme::mono(17.0))
                    .color(TEXT),
            );
        });
        ui.spacing_mut().slider_width = (ui.available_width() - 20.0).min(520.0);
        let response = ui.add(egui::Slider::new(&mut self.brightness, 0..=100).show_value(false));
        let down = response.is_pointer_button_down_on() || response.dragged();
        if !down && (self.dragging || response.changed()) {
            action = Some(Action::Brightness(self.brightness));
        }
        self.dragging = down;
        action
    }

    fn slots_view(&mut self, ui: &mut Ui) -> Option<Action> {
        let status = self.status.as_ref()?;
        let mut action = None;
        let mut adopt = None;
        let busy = self.job.is_some();
        ui.horizontal(|ui| {
            ui.heading("Stored files");
            ui.add_space(12.0);
            let before = self.library;
            theme::segmented(
                ui,
                &mut self.library,
                &[(Media::Gif, "GIFs"), (Media::Jpg, "Pictures")],
            );
            if before != self.library {
                self.selected = None;
            }
        });
        ui.add_space(6.0);
        let media = self.library;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 28.0;
            ui.vertical(|ui| {
                let picked = slot_grid(
                    ui,
                    vec2(112.0, 84.0),
                    |slot| SlotLook::of(status, media, slot, &self.gallery),
                    self.selected,
                );
                if picked.is_some() {
                    self.selected = picked;
                }
            });
            ui.vertical(|ui| {
                ui.set_width(ui.available_width().min(300.0));
                let Some(slot) = self.selected else {
                    ui.add_space(4.0);
                    ui.label(RichText::new("Pick a slot to show it or delete it.").color(DIM));
                    return;
                };
                let look = SlotLook::of(status, media, slot, &self.gallery);
                ui.label(RichText::new(slot_name(media, slot)).font(theme::bold(22.0)));
                ui.label(RichText::new(look.sentence()).color(DIM));
                ui.add_space(8.0);
                if look.used {
                    if slot_picture(ui, &self.gallery, busy, media, slot, look.on_screen) {
                        adopt = Some((media, slot));
                    }
                    ui.add_space(10.0);
                }
                if !look.used {
                    if theme::secondary(ui, "Upload a file here").clicked() {
                        self.target = Some(slot);
                        self.section = Section::Upload;
                    }
                    return;
                }
                ui.horizontal(|ui| {
                    let show = if look.pending { "Show anyway" } else { "Show" };
                    if !look.on_screen && theme::primary(ui, show).clicked() {
                        action = Some(Action::Show(media, slot, look.pending));
                    }
                    let delete =
                        ui.add_enabled_ui(!look.on_screen, |ui| theme::secondary(ui, "Delete…"));
                    delete
                        .response
                        .on_disabled_hover_text("It is on screen. Show something else first.");
                    if delete.inner.clicked() {
                        action = Some(Action::Delete(media, slot));
                    }
                });
            });
        });
        if let Some(key) = adopt
            && let Some(path) = pick_file()
        {
            self.adopting = Some(key);
            return Some(Action::Prepare(path));
        }
        action
    }

    fn upload_view(&mut self, ui: &mut Ui) -> Option<Action> {
        let mut action = None;
        ui.heading("Upload a GIF or a picture");
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 28.0;
            let (rect, zone) =
                ui.allocate_exact_size(vec2(WIDTH as f32, HEIGHT as f32), Sense::click());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, CornerRadius::same(6), Color32::BLACK);
            match &self.preview {
                Some(texture) => {
                    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                    painter.image(texture.id(), rect, uv, Color32::WHITE);
                }
                None => {
                    let c = rect.center();
                    painter.text(
                        c - vec2(0.0, 10.0),
                        Align2::CENTER_CENTER,
                        "Drop a file here",
                        theme::bold(17.0),
                        TEXT,
                    );
                    painter.text(
                        c + vec2(0.0, 16.0),
                        Align2::CENTER_CENTER,
                        "or click to choose one",
                        theme::body(13.5),
                        DIM,
                    );
                }
            }
            let edge = if hovering || zone.hovered() || zone.has_focus() {
                ACCENT
            } else {
                LINE
            };
            painter.rect_stroke(
                rect,
                CornerRadius::same(6),
                Stroke::new(1.5, edge),
                StrokeKind::Inside,
            );
            if zone.clicked()
                && let Some(path) = pick_file()
            {
                action = Some(Action::Prepare(path));
            }
            ui.vertical(|ui| {
                ui.set_width(ui.available_width().min(340.0));
                let Some(file) = &self.file else {
                    ui.label("GIFs stay animated. PNG, JPEG, WebP and BMP become a picture.");
                    ui.label(
                        RichText::new(
                            "Everything is cropped to 4:3 from the centre and scaled to 320 × 240.",
                        )
                        .color(DIM),
                    );
                    return;
                };
                let name = file.path.file_name().map_or_else(
                    || file.path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                ui.label(RichText::new(name).font(theme::bold(16.0)));
                let kind = if file.media == Media::Gif {
                    "GIF"
                } else {
                    "picture"
                };
                ui.label(
                    RichText::new(format!(
                        "A {kind} of {} KB, ready to store",
                        file.data.len().div_ceil(1024)
                    ))
                    .color(DIM),
                );
                ui.add_space(8.0);
                let Some(status) = &self.status else {
                    ui.label(RichText::new("Connect the cooler to choose a slot.").color(AMBER));
                    return;
                };
                let media = file.media;
                let auto = status.storage.first_free(media);
                let shown = self.target.or(auto);
                ui.label(
                    RichText::new(if media == Media::Gif {
                        "GIF slot"
                    } else {
                        "Picture slot"
                    })
                    .color(DIM),
                );
                if let Some(slot) = slot_grid(
                    ui,
                    vec2(46.0, 34.5),
                    |slot| SlotLook::of(status, media, slot, &self.gallery),
                    shown,
                ) {
                    self.target = Some(slot);
                }
                ui.checkbox(&mut self.show_after, "Show it when stored");
                ui.add_space(6.0);
                match destination(&status.storage, media, self.target) {
                    None => {
                        ui.label(
                            RichText::new("Every slot is in use. Pick one to replace.")
                                .color(AMBER),
                        );
                    }
                    Some((slot, replace)) => {
                        let label = format!(
                            "{} {}",
                            if replace { "Replace" } else { "Store in" },
                            slot_name(media, slot)
                        );
                        let clicked = if replace {
                            theme::danger(ui, &label).clicked()
                        } else {
                            theme::primary(ui, &label).clicked()
                        };
                        if clicked {
                            self.target = Some(slot);
                            action = Some(Action::Store {
                                file: file.clone(),
                                slot,
                                replace,
                                show: self.show_after,
                            });
                        }
                    }
                }
                ui.label(
                    RichText::new("Keep liquidctl and OpenRGB closed while it uploads.")
                        .color(DIM)
                        .small(),
                );
            });
        });
        action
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
            self.section = Section::Upload;
            self.start(Action::Prepare(path));
        }
    }
}

impl App {
    /// Ctrl+1 to Ctrl+4 switch sections, F5 or Ctrl+R reads the cooler, Ctrl+O picks a file.
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let pressed = |modifiers, key| {
            ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(modifiers, key)))
        };
        let keys = [
            egui::Key::Num1,
            egui::Key::Num2,
            egui::Key::Num3,
            egui::Key::Num4,
        ];
        for (key, (section, _)) in keys.into_iter().zip(SECTIONS) {
            if pressed(egui::Modifiers::COMMAND, key) {
                self.section = section;
            }
        }
        let refresh = pressed(egui::Modifiers::NONE, egui::Key::F5)
            || pressed(egui::Modifiers::COMMAND, egui::Key::R);
        if refresh && !self.dragging {
            self.start(Action::Refresh);
        }
        if pressed(egui::Modifiers::COMMAND, egui::Key::O) && self.job.is_none() {
            self.section = Section::Upload;
            if let Some(path) = pick_file() {
                self.start(Action::Prepare(path));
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

/// The file a slot holds, playing, or a way to give it a picture. True when its original
/// should be picked.
fn slot_picture(
    ui: &mut Ui,
    gallery: &Gallery,
    busy: bool,
    media: Media,
    slot: u8,
    on_screen: bool,
) -> bool {
    let size = vec2(WIDTH as f32, HEIGHT as f32) * 0.75;
    if let Some(texture) = animate(ui, gallery, media, slot) {
        // The panel above already plays it; a second copy would only compete with it.
        if !on_screen {
            ui.add(
                egui::Image::new(texture)
                    .fit_to_exact_size(size)
                    .corner_radius(CornerRadius::same(6)),
            );
        }
        return false;
    }
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(6), INK);
    painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, LINE),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center() - vec2(0.0, 10.0),
        Align2::CENTER_CENTER,
        "No picture of this file",
        theme::bold(14.0),
        TEXT,
    );
    painter.text(
        rect.center() + vec2(0.0, 12.0),
        Align2::CENTER_CENTER,
        "The cooler cannot send it back.",
        theme::body(12.5),
        DIM,
    );
    ui.add_space(6.0);
    ui.add_enabled_ui(!busy, |ui| theme::secondary(ui, "Pick its original…"))
        .inner
        .on_hover_text(
            "Choose the file that was stored here, to see it in this window. \
             Nothing is sent to the cooler.",
        )
        .clicked()
}

fn pick_file() -> Option<std::path::PathBuf> {
    rfd::FileDialog::new()
        .add_filter(
            "GIF or picture",
            &["gif", "png", "jpg", "jpeg", "webp", "bmp"],
        )
        .pick_file()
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
                // Long lines and far-apart controls are hard to follow on a wide window.
                ui.set_max_width(1040.0);
                self.hero(ui);
                ui.add_space(26.0);
                let action = egui::ScrollArea::vertical()
                    .id_salt(self.section as u8)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_max_width(1040.0);
                        if self.section == Section::Settings {
                            match &mut self.settings {
                                Ok(settings) => settings.ui(ui),
                                Err(e) => {
                                    ui.colored_label(HEAT, format!("{e:#}"));
                                }
                            }
                            return None;
                        }
                        ui.add_enabled_ui(self.job.is_none(), |ui| match self.section {
                            Section::Screen => self.screen_view(ui),
                            Section::Slots => self.slots_view(ui),
                            Section::Upload => self.upload_view(ui),
                            Section::Settings => None,
                        })
                        .inner
                    })
                    .inner;
                if let Some(action) = action {
                    match confirmation(&action) {
                        Some((title, button)) => self.confirm = Some((title, button, action)),
                        None => self.start(action),
                    }
                }
            });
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
    let (rect, _) = ui.allocate_exact_size(vec2(300.0, 30.0), Sense::hover());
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

fn choice(ui: &mut Ui, label: &str, current: bool) -> egui::Response {
    let text = RichText::new(label).font(if current {
        theme::bold(15.0)
    } else {
        theme::body(15.0)
    });
    let button = egui::Button::new(text)
        .min_size(vec2(150.0, 44.0))
        .fill(if current {
            Color32::from_rgb(0x12, 0x3A, 0x46)
        } else {
            RISE
        })
        .stroke(Stroke::new(1.0, if current { ACCENT } else { RISE }));
    ui.add(button)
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
        let edge = if l.on_screen {
            Stroke::new(2.0, ACCENT)
        } else if l.pending {
            Stroke::new(2.0, AMBER)
        } else if l.used {
            Stroke::new(1.0, Color32::from_rgb(0x3A, 0x47, 0x57))
        } else {
            Stroke::new(1.0, Color32::from_rgb(0x1E, 0x26, 0x31))
        };
        painter.rect_stroke(rect, radius, edge, StrokeKind::Inside);
        if selected == Some(slot) {
            painter.rect_stroke(
                rect.expand(3.0),
                radius,
                Stroke::new(1.5, TEXT),
                StrokeKind::Outside,
            );
        } else if response.hovered() {
            painter.rect_stroke(
                rect.expand(2.0),
                radius,
                Stroke::new(1.0, DIM),
                StrokeKind::Outside,
            );
        }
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
