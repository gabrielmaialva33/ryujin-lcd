//! Black chassis, red controls. Amber and orange are reserved for warnings and heat.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, TextStyle, Ui,
    vec2,
};

pub const INK: Color32 = Color32::from_rgb(0x0A, 0x0A, 0x0B);
pub const PANEL: Color32 = Color32::from_rgb(0x12, 0x12, 0x14);
pub const RISE: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1D);
pub const SELECTED: Color32 = Color32::from_rgb(0x24, 0x24, 0x28);
pub const LINE: Color32 = Color32::from_rgb(0x2C, 0x2C, 0x31);
pub const EDGE: Color32 = Color32::from_rgb(0x49, 0x49, 0x50);
pub const TEXT: Color32 = Color32::from_rgb(0xF2, 0xF2, 0xF2);
pub const DIM: Color32 = Color32::from_rgb(0xB3, 0xB3, 0xB3);
pub const FAINT: Color32 = Color32::from_rgb(0x7A, 0x7A, 0x80);
// White on RED is 5.4:1. For text on dark surfaces use ACCENT (at least 4.7:1), not SIGNAL.
pub const RED: Color32 = Color32::from_rgb(0xD3, 0x12, 0x1E);
pub const SIGNAL: Color32 = Color32::from_rgb(0xF5, 0x19, 0x28);
pub const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x4D, 0x57);
pub const HEAT: Color32 = Color32::from_rgb(0xFF, 0x6A, 0x1A);
pub const AMBER: Color32 = Color32::from_rgb(0xFF, 0xB0, 0x20);

const BOLD: &str = "bold";

/// Buttons side by side share one width (GNOME HIG).
const BUTTON: egui::Vec2 = egui::Vec2::new(100.0, 36.0);
const FOOTER_HEIGHT: f32 = 80.0;

pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}

pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}

/// The desktop's own sans and monospace through fontconfig, when it answers; egui's otherwise.
fn system_font(pattern: &str) -> Option<Vec<u8>> {
    let output = Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()?;
    let path = PathBuf::from(String::from_utf8(output.stdout).ok()?);
    std::fs::read(path).ok()
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let proportional = fonts.families[&FontFamily::Proportional].clone();
    let mut bold_family = proportional.clone();
    for (name, pattern, family) in [
        ("sans", "sans-serif", Some(FontFamily::Proportional)),
        ("sans-bold", "sans-serif:bold", None),
        ("mono", "monospace", Some(FontFamily::Monospace)),
    ] {
        let Some(bytes) = system_font(pattern) else {
            continue;
        };
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_owned(bytes)));
        match family {
            Some(family) => fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, name.into()),
            None => bold_family.insert(0, name.into()),
        }
    }
    fonts
        .families
        .insert(FontFamily::Name(BOLD.into()), bold_family);
    fonts
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, body(13.0)),
            (TextStyle::Body, body(15.0)),
            (TextStyle::Button, body(15.0)),
            (TextStyle::Heading, bold(18.0)),
            (TextStyle::Monospace, mono(15.0)),
        ]
        .into();
        style.spacing.item_spacing = vec2(8.0, 8.0);
        style.spacing.button_padding = vec2(12.0, 6.0);
        style.spacing.interact_size.y = 32.0;
        let v = &mut style.visuals;
        v.panel_fill = INK;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.window_corner_radius = CornerRadius::same(4);
        v.window_shadow = egui::epaint::Shadow::NONE;
        v.popup_shadow = egui::epaint::Shadow::NONE;
        v.extreme_bg_color = INK;
        v.faint_bg_color = PANEL;
        v.weak_text_color = Some(DIM);
        v.disabled_alpha = 0.7;
        v.error_fg_color = AMBER;
        v.warn_fg_color = AMBER;
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = SELECTED;
        v.selection.stroke = Stroke::new(2.0, ACCENT);
        v.text_cursor.stroke = v.selection.stroke;
        v.ime_composition.active_underline_stroke = v.selection.stroke;
        v.ime_composition.inactive_underline_stroke = Stroke::new(1.0, DIM);
        let radius = CornerRadius::same(3);
        v.menu_corner_radius = radius;
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.corner_radius = radius;
        for (state, fill, edge) in [
            (&mut w.inactive, RISE, EDGE),
            (&mut w.hovered, SELECTED, DIM),
            (&mut w.active, SELECTED, ACCENT),
            (&mut w.open, RISE, ACCENT),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, edge);
            state.fg_stroke = Stroke::new(1.0, TEXT);
            state.corner_radius = radius;
            state.expansion = 0.0;
        }
        w.active.bg_stroke.width = 2.0;
    });
}

pub fn card() -> Frame {
    Frame::NONE
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(4)
        .inner_margin(16)
}

/// Clip opposite corners at 45 degrees. Widget hit areas stay rectangular.
pub fn corners(rect: Rect) -> [Pos2; 6] {
    let cut = 8.0_f32.min(rect.height() / 2.0).min(rect.width() / 2.0);
    [
        rect.left_top(),
        rect.right_top() - vec2(cut, 0.0),
        rect.right_top() + vec2(0.0, cut),
        rect.right_bottom(),
        rect.left_bottom() + vec2(cut, 0.0),
        rect.left_bottom() - vec2(0.0, cut),
    ]
}

pub fn plate(rect: Rect, fill: Color32, stroke: Stroke) -> Shape {
    Shape::convex_polygon(corners(rect).to_vec(), fill, stroke)
}

pub fn glow(painter: &Painter, rect: Rect) {
    for (spread, alpha) in [(3.0, 0.07), (2.0, 0.15), (1.0, 0.28)] {
        painter.add(plate(
            rect.expand(spread),
            Color32::TRANSPARENT,
            Stroke::new(1.5, SIGNAL.gamma_multiply(alpha)),
        ));
    }
}

pub fn heading(ui: &mut Ui, text: &str, size: f32) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), size + 4.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            let (tick, _) = ui.allocate_exact_size(vec2(8.0, size - 2.0), Sense::hover());
            ui.painter().line_segment(
                [
                    tick.left_bottom() + vec2(2.0, 0.0),
                    tick.right_top() - vec2(2.0, 0.0),
                ],
                Stroke::new(3.0, SIGNAL),
            );
            ui.label(
                RichText::new(text)
                    .font(bold(size))
                    .extra_letter_spacing(0.6),
            );
        },
    );
}

pub fn page_title(ui: &mut Ui, text: &str) {
    let end = ui.available_rect_before_wrap().right_top();
    for i in 0..16 {
        let top = end + vec2(-2.0 - 8.0 * i as f32, 4.0);
        ui.painter().line_segment(
            [top, top + vec2(-12.0, 24.0)],
            Stroke::new(3.0, Color32::from_white_alpha(8)),
        );
    }
    heading(ui, text, 24.0);
}

/// Let long forms and file details scroll without moving the action row off screen.
pub fn page_body<R>(ui: &mut Ui, id: &'static str, draw: impl FnOnce(&mut Ui) -> R) -> R {
    let gap = 16.0;
    let body = egui::ScrollArea::vertical()
        .id_salt(id)
        .content_margin(Margin::symmetric(0, 4))
        .max_height((ui.available_height() - FOOTER_HEIGHT - gap).max(100.0))
        .auto_shrink([false, false])
        .show(ui, draw);
    ui.add_space(gap - ui.spacing().item_spacing.y);
    body.inner
}

/// With three actions in a narrow window, put the summary above the buttons.
pub fn footer(
    ui: &mut Ui,
    frame: Frame,
    title: RichText,
    detail: &str,
    stacked: bool,
    buttons: impl FnOnce(&mut Ui),
) {
    let frame = if stacked {
        frame.inner_margin(Margin::symmetric(16, 8))
    } else {
        frame
    };
    frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let mut height = FOOTER_HEIGHT - frame.total_margin().sum().y;
        if stacked {
            height -= ui.label(title.clone()).rect.height() + ui.spacing().item_spacing.y;
        }
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), height.max(BUTTON.y)),
            Layout::right_to_left(Align::Center),
            |ui| {
                buttons(ui);
                if !stacked {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.label(title);
                        ui.label(RichText::new(detail).small().color(DIM));
                    });
                }
            },
        );
    });
}

/// The one action a view is about.
pub fn primary(ui: &mut Ui, text: &str) -> Response {
    // Paint behind the native button so keyboard activation and sizing stay with egui.
    let background = ui.painter().add(Shape::Noop);
    let response = ui.add(
        egui::Button::new(RichText::new(text).font(bold(15.0)).color(Color32::WHITE))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .min_size(BUTTON),
    );
    let (fill, edge) = if !ui.is_enabled() {
        (RISE, EDGE)
    } else {
        glow(ui.painter(), response.rect);
        if response.hovered() {
            (Color32::from_rgb(0xDF, 0x11, 0x20), ACCENT)
        } else {
            (RED, SIGNAL)
        }
    };
    ui.painter().set(
        background,
        plate(response.rect, fill, Stroke::new(1.0, edge)),
    );
    response
}

/// Deleting or replacing a file.
pub fn danger(ui: &mut Ui, text: &str) -> Response {
    let (text_color, line) = if ui.is_enabled() {
        (ACCENT, SIGNAL)
    } else {
        (TEXT, EDGE)
    };
    ui.add(
        egui::Button::new(RichText::new(text).font(bold(15.0)).color(text_color))
            .stroke(Stroke::new(1.0, line))
            .min_size(BUTTON),
    )
}

pub fn secondary(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).min_size(BUTTON))
}

/// A choice between a few options that look like one control.
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    width: f32,
    value: &mut T,
    options: &[(T, &str)],
) {
    let frame = card().inner_margin(4);
    let count = options.len() as f32;
    let cell = (width - frame.total_margin().sum().x - (count - 1.0) * 4.0) / count;
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().button_padding = vec2(8.0, 4.0);
            for &(option, label) in options {
                let selected = *value == option;
                let text = if selected {
                    RichText::new(label).font(bold(15.0)).color(ACCENT)
                } else {
                    RichText::new(label).color(TEXT)
                };
                let background = ui.painter().add(Shape::Noop);
                let response = ui.add_sized(
                    vec2(cell.max(1.0), 32.0),
                    egui::Button::selectable(selected, text)
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE),
                );
                if selected || response.hovered() {
                    let rect = response.rect;
                    ui.painter()
                        .set(background, plate(rect, SELECTED, Stroke::NONE));
                    if selected {
                        ui.painter().hline(
                            rect.left() + 8.0..=rect.right(),
                            rect.bottom() - 1.0,
                            Stroke::new(2.0, SIGNAL),
                        );
                    }
                }
                if response.clicked() {
                    *value = option;
                }
            }
        });
    });
}

/// Use the same focus cue for native controls and painted tiles, clipped to the scroll area.
pub fn focus_ring(ctx: &egui::Context) {
    if let Some(id) = ctx.memory(|m| m.focused())
        && let Some(response) = ctx.read_response(id)
        && response.enabled()
        && response.has_focus()
        && response.interact_rect.is_positive()
    {
        let painter = ctx
            .layer_painter(response.layer_id)
            .with_clip_rect(response.interact_rect.expand(4.0));
        let rect = response.rect.expand(2.0);
        glow(&painter, rect);
        painter.add(plate(rect, Color32::TRANSPARENT, Stroke::new(1.5, ACCENT)));
    }
}

pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}
