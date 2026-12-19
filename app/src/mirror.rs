//! A drawing of the LCD at its real size, showing what the cooler says is on it. The cooler cannot
//! send back the files it stores, so a file appears only if a copy of it was kept (see `gallery`).

use std::f32::consts::TAU;

use eframe::egui::{
    Align2, Color32, CornerRadius, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, TextureHandle, Ui,
    pos2, vec2,
};
use ryujin_lcd::protocol::{HEIGHT, Screen, WIDTH};

use crate::theme::{self, BEZEL, BEZEL_EDGE, COOLANT, DEEP, DIM, LIGHT, TEXT};

pub enum Content<'a> {
    Offline,
    Screen {
        screen: Screen,
        brightness: u8,
        /// The sensor page as `ryujin run` would draw it now.
        page: &'a [(String, String)],
        file: Option<&'a TextureHandle>,
        /// How the clock is drawn; the cooler does not say which format it shows.
        h24: bool,
    },
}

const MARGIN: f32 = 16.0;

pub fn size() -> eframe::egui::Vec2 {
    vec2(WIDTH as f32 + 2.0 * MARGIN, HEIGHT as f32 + 2.0 * MARGIN)
}

pub fn show(ui: &mut Ui, content: &Content) -> Rect {
    let (rect, _) = ui.allocate_exact_size(size(), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect(
        rect,
        CornerRadius::same(20),
        BEZEL,
        Stroke::new(1.5, BEZEL_EDGE),
        StrokeKind::Inside,
    );
    let screen = Rect::from_min_size(
        rect.min + vec2(MARGIN, MARGIN),
        vec2(WIDTH as f32, HEIGHT as f32),
    );
    painter.rect_filled(screen, CornerRadius::same(6), Color32::BLACK);
    let painter = painter.with_clip_rect(screen);
    let c = screen.center();
    match content {
        Content::Offline => {
            painter.text(
                c,
                Align2::CENTER_CENTER,
                "No signal",
                theme::body(18.0),
                DIM,
            );
        }
        Content::Screen {
            screen: shown,
            brightness,
            page,
            file,
            h24,
        } => {
            match (shown, file) {
                (Screen::Gif(_) | Screen::Picture, Some(texture)) => {
                    let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
                    painter.image(texture.id(), screen, uv, Color32::WHITE);
                }
                (Screen::Gif(slot), None) => stored(&painter, c, &format!("GIF {slot}")),
                (Screen::Picture, None) => stored(&painter, c, "Picture"),
                (Screen::Rog, _) => ring(&painter, c, 1.0),
                (Screen::Clock, _) => clock(&painter, c, *h24, 1.0),
                (Screen::Sensors, _) => sensors(&painter, screen, page),
                (Screen::Other(kind), _) => {
                    let text = format!("Screen {kind:02X}");
                    painter.text(c, Align2::CENTER_CENTER, text, theme::body(18.0), DIM);
                }
            }
            // The backlight, as far as a drawing can show it.
            let dim = (1.0 - f32::from(*brightness) / 100.0) * 0.7;
            if dim > 0.0 {
                painter.rect_filled(screen, 0, Color32::from_black_alpha((dim * 255.0) as u8));
            }
        }
    }
    rect
}

/// A file the cooler holds with no copy kept here.
fn stored(painter: &eframe::egui::Painter, c: Pos2, name: &str) {
    painter.text(
        c - vec2(0.0, 10.0),
        Align2::CENTER_CENTER,
        name,
        theme::bold(34.0),
        TEXT,
    );
    painter.text(
        c + vec2(0.0, 26.0),
        Align2::CENTER_CENTER,
        "stored in the cooler",
        theme::body(13.0),
        DIM,
    );
}

/// The built-in animation, drawn as the coolant ring of the README icon.
pub fn ring(painter: &eframe::egui::Painter, c: Pos2, scale: f32) {
    let r = 72.0 * scale;
    painter.circle_stroke(
        c,
        r,
        Stroke::new(16.0 * scale, Color32::from_rgb(0x12, 0x18, 0x20)),
    );
    let steps = 48;
    let start = -0.25 * TAU;
    let sweep = 0.78 * TAU;
    for i in 0..steps {
        let t0 = i as f32 / steps as f32;
        let t1 = (i + 1) as f32 / steps as f32;
        let point = |t: f32| {
            let a = start + sweep * t;
            c + r * vec2(a.cos(), a.sin())
        };
        let color = if t0 < 0.55 {
            theme::lerp(DEEP, COOLANT, t0 / 0.55)
        } else {
            theme::lerp(COOLANT, LIGHT, (t0 - 0.55) / 0.45)
        };
        painter.add(Shape::line_segment(
            [point(t0), point(t1)],
            Stroke::new(10.0 * scale, color),
        ));
    }
    painter.circle_filled(c, 5.0 * scale, LIGHT);
}

/// The firmware's clock page shows only the time; the date here helps tell it from a picture.
pub fn clock(painter: &eframe::egui::Painter, c: Pos2, h24: bool, scale: f32) {
    let now = jiff::Zoned::now();
    let time = if h24 {
        now.strftime("%H:%M").to_string()
    } else {
        now.strftime("%-I:%M").to_string()
    };
    painter.text(
        c - vec2(0.0, 12.0 * scale),
        Align2::CENTER_CENTER,
        time,
        theme::bold(64.0 * scale),
        Color32::WHITE,
    );
    let below = if h24 {
        now.strftime("%A, %-d %B").to_string()
    } else {
        now.strftime("%p").to_string()
    };
    painter.text(
        c + vec2(0.0, 36.0 * scale),
        Align2::CENTER_CENTER,
        below,
        theme::body(15.0 * scale),
        TEXT,
    );
}

/// White on black, labels left and values right, as the firmware draws its hardware page.
fn sensors(painter: &eframe::egui::Painter, screen: Rect, page: &[(String, String)]) {
    if page.is_empty() {
        let c = screen.center();
        painter.text(c, Align2::CENTER_CENTER, "Sensors", theme::body(18.0), DIM);
        return;
    }
    let row = screen.height() / page.len() as f32;
    for (i, (label, value)) in page.iter().enumerate() {
        let y = screen.top() + row * (i as f32 + 0.5);
        painter.text(
            pos2(screen.left() + 22.0, y),
            Align2::LEFT_CENTER,
            label,
            theme::body(24.0),
            Color32::from_gray(0xE6),
        );
        painter.text(
            pos2(screen.right() - 22.0, y),
            Align2::RIGHT_CENTER,
            value,
            theme::bold(30.0),
            Color32::WHITE,
        );
        if i + 1 < page.len() {
            let line_y = screen.top() + row * (i as f32 + 1.0);
            painter.line_segment(
                [
                    pos2(screen.left() + 22.0, line_y),
                    pos2(screen.right() - 22.0, line_y),
                ],
                Stroke::new(1.0, Color32::from_gray(0x24)),
            );
        }
    }
}
