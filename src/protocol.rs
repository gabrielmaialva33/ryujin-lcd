//! Byte layouts of the Ryujin III LCD protocol. No I/O here; see docs/protocol.md.

use anyhow::{Context, Result, ensure};

pub const VENDOR_ID: u16 = 0x0B05;
pub const COMMAND: u8 = 0xEC;
pub const EVENT: u8 = 0xEE;
pub const WIDTH: u32 = 320;
pub const HEIGHT: u32 = 240;
pub const SLOTS: u8 = 16;
pub const MAX_LINES: usize = 3;

/// One output report: the report id and 64 bytes.
pub type Report = [u8; 65];

/// The Extreme (0b05:1bcb) is left out on purpose: its panel is 640x480 and its endpoints differ.
pub fn model_name(product: u16) -> Option<&'static str> {
    match product {
        0x1AA2 => Some("ROG Ryujin III 360"),
        0x1ADA => Some("ROG Ryujin III White Edition"),
        0x1ADE => Some("ROG Ryujin III EVA Edition"),
        _ => None,
    }
}

pub fn report(payload: &[u8]) -> Result<Report> {
    ensure!(
        (1..=64).contains(&payload.len()),
        "a command has 1 to 64 bytes, not {}",
        payload.len()
    );
    let mut out = [0; 65];
    out[0] = COMMAND;
    out[1..=payload.len()].copy_from_slice(payload);
    Ok(out)
}

/// "Get" commands answer with another id; every other command echoes its own.
pub fn reply_id(command: u8) -> u8 {
    match command {
        0x82 => 0x02,
        0x99 => 0x19,
        0xD0 => 0x50,
        0xDC => 0x5C,
        0xF1 => 0x71,
        other => other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Hash)]
pub enum Media {
    Gif,
    Jpg,
}

impl Media {
    /// File type used by the storage commands.
    pub fn file_type(self) -> u8 {
        match self {
            Media::Gif => 0x02,
            Media::Jpg => 0x01,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Media::Gif => "gif",
            Media::Jpg => "jpg",
        }
    }
}

/// What the panel reports it is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Rog,
    Gif(u8),
    /// A stored picture. The panel does not say which one.
    Picture,
    Clock,
    Sensors,
    Other(u8),
}

impl Screen {
    pub fn parse(reply: &[u8]) -> Result<Self> {
        ensure!(reply.len() >= 8, "short screen reply");
        Ok(match (reply[5], reply[6], reply[7]) {
            (0x14, ..) => Screen::Rog,
            (0x10, 0x01, slot) => Screen::Gif(slot),
            (0x1F, ..) => Screen::Picture,
            (0x08, ..) => Screen::Clock,
            (0x21, ..) => Screen::Sensors,
            (kind, ..) => Screen::Other(kind),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storage {
    pub total_kb: u32,
    pub free_kb: u32,
    jpg: u32,
    gif: u32,
}

impl Storage {
    pub fn parse(reply: &[u8]) -> Result<Self> {
        let word = |at: usize| -> Result<u32> {
            let bytes = reply.get(at..at + 4).context("short storage reply")?;
            Ok(u32::from_le_bytes(bytes.try_into()?))
        };
        ensure!(word(4)? > 0, "empty storage reply");
        Ok(Self {
            total_kb: word(4)?,
            free_kb: word(8)?,
            jpg: word(18)?,
            gif: word(23)?,
        })
    }

    pub fn is_used(&self, media: Media, slot: u8) -> bool {
        let bits = match media {
            Media::Gif => self.gif,
            Media::Jpg => self.jpg,
        };
        slot < SLOTS && bits >> slot & 1 == 1
    }

    pub fn used(&self, media: Media) -> Vec<u8> {
        (0..SLOTS).filter(|&s| self.is_used(media, s)).collect()
    }

    pub fn first_free(&self, media: Media) -> Option<u8> {
        (0..SLOTS).find(|&s| !self.is_used(media, s))
    }
}

/// Readings of the cooler itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coolant {
    pub temperature: f64,
    pub pump_rpm: u16,
    pub fan_rpm: u16,
}

impl Coolant {
    pub fn parse(reply: &[u8]) -> Result<Self> {
        ensure!(reply.len() >= 12, "short coolant reply");
        Ok(Self {
            temperature: f64::from(reply[5]) + f64::from(reply[6]) / 10.0,
            pump_rpm: u16::from_le_bytes([reply[7], reply[8]]),
            fan_rpm: u16::from_le_bytes([reply[10], reply[11]]),
        })
    }
}

/// One line of the sensor page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub label: String,
    pub value: String,
}

const BLACK: [u8; 3] = [0, 0, 0];
const WHITE: [u8; 3] = [255, 255, 255];

pub fn page_begin() -> Vec<u8> {
    let mut p = vec![0x52, 0x82, 0x00, 0x02, 0x02];
    p.extend(BLACK);
    for _ in 0..MAX_LINES {
        p.push(0);
        p.extend(WHITE);
    }
    p
}

/// The panel shows nothing unless the commit carries the line count minus one.
pub fn page_commit(lines: usize) -> Vec<u8> {
    let mut p = vec![0x52, 0x02, lines.saturating_sub(1) as u8, 0x02, 0x02];
    p.extend(BLACK);
    p.extend([0xFF; 17]);
    p
}

pub fn page_line(index: usize, line: &Line) -> Vec<u8> {
    let mut p = vec![0x53, index as u8];
    let label: Vec<u8> = line
        .label
        .chars()
        .take(18)
        .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
        .collect();
    p.extend(&label);
    p.resize(2 + 18, 0);
    p.extend(truncate(&line.value, 42).as_bytes());
    p
}

/// Cuts at a character boundary, so a unit glyph is never sent in half.
fn truncate(text: &str, max: usize) -> &str {
    &text[..text.floor_char_boundary(max)]
}

pub fn play_list(kind: u8, source: u8, slot: u8) -> [u8; 7] {
    [0x5D, 0x00, 0x01, kind, source, slot, 5]
}

/// An empty text line over a stored picture, which clears what was written there before.
pub fn empty_banner_line(index: u8) -> Vec<u8> {
    let mut p = vec![0x60, 0x00, 0x02, index, 3, 0, 0xFF, 0xFF, 0xFF, 0xFF];
    p.extend(8u16.to_le_bytes());
    p.extend((23 + 40 * u16::from(index)).to_le_bytes());
    p
}

pub fn clock(now: &jiff::civil::DateTime, h24: bool) -> [u8; 10] {
    let bcd = |v: i8| (((v / 10) << 4) | (v % 10)) as u8;
    let hour = match (h24, now.hour() % 12) {
        (true, _) => now.hour(),
        (false, 0) => 12,
        (false, h) => h,
    };
    [
        0x11,
        0xC6,
        now.month() as u8,
        now.day() as u8,
        now.date().weekday().to_sunday_zero_offset() as u8,
        u8::from(!h24),
        bcd(hour),
        bcd(now.minute()),
        bcd(now.second()),
        u8::from(now.hour() >= 12),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Replies read from a real Ryujin III 360, firmware AURJ2-S750-0108.
    const STORAGE: &[u8] = &[
        0xEC, 0x71, 0x00, 0x01, 0xA8, 0x7E, 0x00, 0x00, 0x18, 0x4B, 0x00, 0x00, 0x10, 0x00, 0x00,
        0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x10, 0xFF, 0x01, 0x00, 0x00,
    ];

    #[test]
    fn parses_the_storage_table() {
        let s = Storage::parse(STORAGE).unwrap();
        assert_eq!((s.total_kb, s.free_kb), (32424, 19224));
        assert_eq!(s.used(Media::Gif), (0..9).collect::<Vec<_>>());
        assert!(s.used(Media::Jpg).is_empty());
        assert_eq!(
            (s.first_free(Media::Gif), s.first_free(Media::Jpg)),
            (Some(9), Some(0))
        );
        assert!(!s.is_used(Media::Gif, 200));
        assert!(Storage::parse(&STORAGE[..20]).is_err());
        assert!(
            Storage::parse(&[0; 64]).is_err(),
            "the echo of a refresh is not a table"
        );
    }

    #[test]
    fn parses_the_screen_on_display() {
        let reply = |k, t, s| [0xEC, 0x50, 0, 1, 0x30, k, t, s, 1];
        assert_eq!(Screen::parse(&reply(0x14, 0, 0)).unwrap(), Screen::Rog);
        assert_eq!(Screen::parse(&reply(0x10, 1, 2)).unwrap(), Screen::Gif(2));
        assert_eq!(Screen::parse(&reply(0x21, 0, 0)).unwrap(), Screen::Sensors);
        assert!(Screen::parse(&[0xEC, 0x50]).is_err());
    }

    #[test]
    fn parses_coolant_readings() {
        let reply = [0xEC, 0x19, 0, 0, 0, 34, 8, 0xBE, 0x05, 0, 0x2A, 0x03];
        let c = Coolant::parse(&reply).unwrap();
        assert_eq!((c.temperature, c.pump_rpm, c.fan_rpm), (34.8, 1470, 810));
    }

    #[test]
    fn matches_the_captured_clock_command() {
        let now = jiff::civil::date(2026, 9, 2).at(23, 21, 49, 0);
        assert_eq!(
            clock(&now, false),
            [0x11, 0xC6, 9, 2, 3, 1, 0x11, 0x21, 0x49, 1]
        );
        assert_eq!(clock(&now, true)[5..7], [0, 0x23]);
        let midnight = jiff::civil::date(2026, 9, 2).at(0, 5, 0, 0);
        assert_eq!(clock(&midnight, false)[6], 0x12);
    }

    #[test]
    fn sensor_lines_fit_one_report_and_keep_glyphs_whole() {
        let line = Line {
            label: "A very long label indeed".into(),
            value: "\u{2103}".repeat(30),
        };
        let p = page_line(2, &line);
        assert!(p.len() <= 64);
        assert_eq!(&p[..2], &[0x53, 2]);
        assert!(std::str::from_utf8(&p[20..]).is_ok());
        assert_eq!(page_begin().len(), 20);
        assert_eq!(page_commit(3)[2], 2);
    }

    #[test]
    fn rejects_payloads_that_do_not_fit() {
        assert!(report(&[]).is_err());
        assert!(report(&[0; 65]).is_err());
        assert_eq!(report(&[0xDC]).unwrap()[..3], [0xEC, 0xDC, 0]);
    }
}
