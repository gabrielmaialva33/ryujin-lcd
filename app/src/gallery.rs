//! What each slot holds, from the copies this program keeps of the files it stored.
//!
//! The cooler cannot send its files back, so a slot filled by another program, or before copies
//! were kept, has no picture until its original file is picked. Decoding happens on a thread of
//! its own: it never waits for the cooler and the cooler never waits for it.

use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result};
use eframe::egui::{self, ColorImage, TextureHandle, TextureOptions};
use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;
use ryujin_lcd::copies::Copies;
use ryujin_lcd::protocol::{Media, SLOTS, Storage};

/// Enough for a few seconds of a typical GIF; longer ones are thinned out evenly.
const MAX_FRAMES: usize = 180;
/// Browsers draw delays under 20 ms as 100 ms; the cooler plays them fast, so this keeps them fast.
const MIN_DELAY: Duration = Duration::from_millis(20);

type Key = (Media, u8);
/// Changes whenever the copy is replaced.
type Stamp = (SystemTime, u64);
type Frames = Vec<(ColorImage, Duration)>;

struct Item {
    frames: Vec<(TextureHandle, Duration)>,
    total: Duration,
}

pub struct Gallery {
    copies: Copies,
    stamps: HashMap<Key, Stamp>,
    items: HashMap<Key, Item>,
    sender: Sender<(Key, Stamp, Result<Frames>)>,
    receiver: Receiver<(Key, Stamp, Result<Frames>)>,
}

impl Gallery {
    pub fn new() -> Self {
        let (sender, receiver) = channel();
        Self {
            copies: Copies::on_disk().unwrap_or_default(),
            stamps: HashMap::new(),
            items: HashMap::new(),
            sender,
            receiver,
        }
    }

    /// Looks at the copies again after each reading of the storage table.
    pub fn sync(&mut self, storage: &Storage) {
        for media in [Media::Gif, Media::Jpg] {
            for slot in 0..SLOTS {
                let key = (media, slot);
                let stamp = storage
                    .is_used(media, slot)
                    .then(|| self.copies.path(media, slot))
                    .flatten()
                    .and_then(|path| fs::metadata(path).ok())
                    .and_then(|m| Some((m.modified().ok()?, m.len())));
                match stamp {
                    None => {
                        self.stamps.remove(&key);
                        self.items.remove(&key);
                    }
                    Some(stamp) if self.stamps.get(&key) != Some(&stamp) => {
                        self.stamps.insert(key, stamp);
                        self.load(key, stamp);
                    }
                    Some(_) => {}
                }
            }
        }
    }

    fn load(&self, key: Key, stamp: Stamp) {
        let Some(path) = self.copies.path(key.0, key.1) else {
            return;
        };
        let sender = self.sender.clone();
        thread::spawn(move || {
            let frames = fs::read(&path)
                .with_context(|| format!("cannot read {}", path.display()))
                .and_then(|data| decode(key.0, &data));
            let _closed = sender.send((key, stamp, frames));
        });
    }

    /// Turns finished decodes into textures.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((key, stamp, frames)) = self.receiver.try_recv() {
            // A newer copy may have arrived in the meantime; its own decode is on the way.
            if self.stamps.get(&key) != Some(&stamp) {
                continue;
            }
            let Ok(frames) = frames else {
                self.items.remove(&key);
                continue;
            };
            let name = format!("{}-{}", key.0.name(), key.1);
            let frames: Vec<_> = frames
                .into_iter()
                .enumerate()
                .map(|(i, (image, delay))| {
                    let texture =
                        ctx.load_texture(format!("{name}-{i}"), image, TextureOptions::LINEAR);
                    (texture, delay)
                })
                .collect();
            let total = frames.iter().map(|(_, delay)| *delay).sum();
            self.items.insert(key, Item { frames, total });
        }
    }

    /// Writes the copy for a slot filled elsewhere, from its original file.
    pub fn adopt(&mut self, media: Media, slot: u8, data: &[u8]) -> Result<()> {
        self.copies.keep(media, slot, data)?;
        // The next sync sees the new stamp and decodes it.
        self.stamps.remove(&(media, slot));
        Ok(())
    }

    pub fn still(&self, media: Media, slot: u8) -> Option<&TextureHandle> {
        Some(&self.items.get(&(media, slot))?.frames.first()?.0)
    }

    /// The frame to draw at `time` seconds, and when the next one is due.
    pub fn frame(&self, media: Media, slot: u8, time: f64) -> Option<(&TextureHandle, Duration)> {
        let item = self.items.get(&(media, slot))?;
        if item.frames.len() < 2 || item.total.is_zero() {
            return Some((&item.frames.first()?.0, Duration::MAX));
        }
        let total = item.total.as_secs_f64();
        let mut at = Duration::from_secs_f64(time.rem_euclid(total));
        for (texture, delay) in &item.frames {
            if at < *delay {
                return Some((texture, *delay - at));
            }
            at -= *delay;
        }
        Some((&item.frames.last()?.0, MIN_DELAY))
    }
}

fn decode(media: Media, data: &[u8]) -> Result<Frames> {
    let color = |image: image::RgbaImage| {
        let size = [image.width() as usize, image.height() as usize];
        ColorImage::from_rgba_unmultiplied(size, image.as_raw())
    };
    if media == Media::Jpg {
        let image = image::load_from_memory(data)?.into_rgba8();
        return Ok(vec![(color(image), Duration::ZERO)]);
    }
    let frames = GifDecoder::new(Cursor::new(data))?
        .into_frames()
        .collect_frames()?;
    let step = frames.len().div_ceil(MAX_FRAMES).max(1);
    let mut out: Frames = Vec::new();
    for (i, frame) in frames.into_iter().enumerate() {
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let delay = Duration::from_millis(u64::from(numerator / denominator.max(1))).max(MIN_DELAY);
        if i % step == 0 {
            out.push((color(frame.into_buffer()), delay));
        } else if let Some(last) = out.last_mut() {
            // A dropped frame's time goes to the one kept before it, so the length stays right.
            last.1 += delay;
        }
    }
    anyhow::ensure!(!out.is_empty(), "the GIF has no frames");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba, RgbaImage};

    fn gif(frames: usize, ms: u32) -> Vec<u8> {
        let mut data = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut data);
            for i in 0..frames {
                let image = RgbaImage::from_pixel(4, 3, Rgba([i as u8, 0, 0, 255]));
                let delay = Delay::from_numer_denom_ms(ms, 1);
                encoder
                    .encode_frame(Frame::from_parts(image, 0, 0, delay))
                    .unwrap();
            }
        }
        data
    }

    #[test]
    fn long_gifs_are_thinned_but_keep_their_length() {
        let frames = decode(Media::Gif, &gif(MAX_FRAMES * 2 + 1, 40)).unwrap();
        assert!(frames.len() <= MAX_FRAMES);
        let total: Duration = frames.iter().map(|(_, d)| *d).sum();
        assert_eq!(
            total,
            Duration::from_millis(40 * (MAX_FRAMES as u64 * 2 + 1))
        );
        assert_eq!(frames[0].0.size, [4, 3]);
    }

    #[test]
    fn zero_delays_still_play() {
        let frames = decode(Media::Gif, &gif(3, 0)).unwrap();
        assert!(frames.iter().all(|(_, d)| *d == MIN_DELAY));
    }
}
