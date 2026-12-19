//! Colours, fonts and widget style. The palette follows the README header: the dark of the pump
//! cap, coolant cyan for what is live, a warm red for heat and destructive actions.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Response, RichText,
    Stroke, TextStyle, Ui, vec2,
};

pub const INK: Color32 = Color32::from_rgb(0x0E, 0x12, 0x17);
pub const PANEL: Color32 = Color32::from_rgb(0x14, 0x1A, 0x22);
pub const RISE: Color32 = Color32::from_rgb(0x1C, 0x24, 0x30);
pub const LINE: Color32 = Color32::from_rgb(0x27, 0x32, 0x40);
pub const TEXT: Color32 = Color32::from_rgb(0xD6, 0xDB, 0xE2);
pub const DIM: Color32 = Color32::from_rgb(0x8B, 0x95, 0xA3);
pub const COOLANT: Color32 = Color32::from_rgb(0x22, 0xD3, 0xEE);
pub const LIGHT: Color32 = Color32::from_rgb(0x5F, 0xD4, 0xF4);
/// The interface's one accent: the coolant cyan, lighter and less saturated so it does not
/// vibrate on the dark surfaces. Kept for the primary action, the selection and the key reading.
pub const ACCENT: Color32 = Color32::from_rgb(0x6D, 0xD5, 0xEA);
/// Quiet text that still reaches 3:1 on `INK`.
pub const FAINT: Color32 = Color32::from_rgb(0x5B, 0x66, 0x75);
pub const DEEP: Color32 = Color32::from_rgb(0x25, 0x63, 0xEB);
pub const HEAT: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);
pub const AMBER: Color32 = Color32::from_rgb(0xF5, 0xB4, 0x54);
pub const BEZEL: Color32 = Color32::from_rgb(0x1A, 0x20, 0x29);
pub const BEZEL_EDGE: Color32 = Color32::from_rgb(0x2A, 0x31, 0x3C);

const BOLD: &str = "bold";

/// Buttons side by side share one width (GNOME HIG).
const BUTTON: egui::Vec2 = egui::Vec2::new(104.0, 34.0);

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
            (TextStyle::Small, body(12.0)),
            (TextStyle::Body, body(14.5)),
            (TextStyle::Button, body(14.5)),
            (TextStyle::Heading, bold(19.0)),
            (TextStyle::Monospace, mono(13.5)),
        ]
        .into();
        style.spacing.item_spacing = vec2(10.0, 10.0);
        style.spacing.button_padding = vec2(14.0, 7.0);
        style.spacing.interact_size.y = 30.0;
        let v = &mut style.visuals;
        v.panel_fill = INK;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.window_corner_radius = CornerRadius::same(12);
        v.extreme_bg_color = Color32::from_rgb(0x0A, 0x0D, 0x11);
        v.faint_bg_color = PANEL;
        v.error_fg_color = HEAT;
        v.warn_fg_color = AMBER;
        v.hyperlink_color = LIGHT;
        v.selection.bg_fill = Color32::from_rgb(0x12, 0x4E, 0x5C);
        v.selection.stroke = Stroke::new(1.0, LIGHT);
        let radius = CornerRadius::same(7);
        let w = &mut v.widgets;
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        w.noninteractive.corner_radius = radius;
        for (state, fill, edge) in [
            (&mut w.inactive, RISE, RISE),
            (&mut w.hovered, Color32::from_rgb(0x25, 0x30, 0x3F), LINE),
            (&mut w.active, Color32::from_rgb(0x2B, 0x38, 0x4A), LIGHT),
            (&mut w.open, RISE, LINE),
        ] {
            state.bg_fill = fill;
            state.weak_bg_fill = fill;
            state.bg_stroke = Stroke::new(1.0, edge);
            state.fg_stroke = Stroke::new(1.0, TEXT);
            state.corner_radius = radius;
            state.expansion = 0.0;
        }
    });
}

/// The one action a view is about.
pub fn primary(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).font(bold(14.5)).color(INK))
            .fill(ACCENT)
            .stroke(Stroke::NONE)
            .min_size(BUTTON),
    )
}

/// Deleting or replacing a file.
pub fn danger(ui: &mut Ui, text: &str) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).font(bold(14.5)).color(HEAT))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, HEAT.gamma_multiply(0.6)))
            .min_size(BUTTON),
    )
}

pub fn secondary(ui: &mut Ui, text: &str) -> Response {
    ui.add(egui::Button::new(text).min_size(BUTTON))
}

/// A choice between a few options that look like one control.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        for &(option, label) in options {
            let selected = *value == option;
            let text = RichText::new(label).color(if selected { INK } else { TEXT });
            let button = egui::Button::new(if selected {
                text.font(bold(14.0))
            } else {
                text
            })
            .fill(if selected { ACCENT } else { RISE })
            .stroke(Stroke::NONE);
            if ui.add(button).clicked() {
                *value = option;
            }
        }
    });
}

/// Keyboard focus, drawn on the custom widgets the way egui draws it on its own.
pub fn focus_ring(ui: &Ui, rect: egui::Rect, radius: CornerRadius, response: &Response) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(3.0),
            radius,
            Stroke::new(2.0, ACCENT),
            egui::StrokeKind::Outside,
        );
    }
}

pub fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(mix(a.r(), b.r()), mix(a.g(), b.g()), mix(a.b(), b.b()))
}
