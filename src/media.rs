//! Converts pictures and animations to what the panel decodes: 320x240 JPEG or GIF.

use std::fs::File;
use std::io::{BufReader, Cursor, Read};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use gif::{DisposalMethod, Encoder, Frame, Repeat};
use image::codecs::gif::GifDecoder;
use image::imageops::{FilterType, crop_imm, resize};
use image::{AnimationDecoder, ImageDecoder, ImageReader, Limits, RgbImage, RgbaImage};
use jpeg_encoder::{ColorType, SamplingFactor};

use crate::protocol::{HEIGHT, Media, WIDTH};

/// Larger than any sensible source, small enough to decode without exhausting memory.
const MAX_SIDE: u32 = 8192;
const MAX_INPUT: u64 = 256 << 20;
/// The whole storage of the cooler.
const MAX_OUTPUT: usize = 32 << 20;

/// A GIF stays an animation; everything else becomes a JPEG.
pub fn prepare(path: &Path) -> Result<(Media, Vec<u8>)> {
    let mut bytes = Vec::new();
    // Not the size in the metadata: a pipe has none and a file can still grow.
    File::open(path)
        .and_then(|file| file.take(MAX_INPUT + 1).read_to_end(&mut bytes))
        .with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= MAX_INPUT,
        "{} is too large (up to {} MB)",
        path.display(),
        MAX_INPUT >> 20
    );
    let what = || format!("cannot convert {}", path.display());
    if bytes.starts_with(b"GIF8") {
        Ok((Media::Gif, encode_gif(&bytes).with_context(what)?))
    } else {
        let mut reader =
            ImageReader::new(BufReader::new(Cursor::new(bytes))).with_guessed_format()?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        reader.limits(limits);
        let picture = reader.decode().with_context(what)?.into_rgba8();
        check_size(picture.dimensions()).with_context(what)?;
        Ok((Media::Jpg, encode_jpeg(&fit(&picture)).with_context(what)?))
    }
}

fn check_size((w, h): (u32, u32)) -> Result<()> {
    ensure!(w > 0 && h > 0, "the picture has no pixels");
    ensure!(
        w <= MAX_SIDE && h <= MAX_SIDE,
        "{w}x{h} is too large (up to {MAX_SIDE} per side)"
    );
    Ok(())
}

/// Center-crops to 4:3, scales to the panel and puts transparency on black.
fn fit(source: &RgbaImage) -> RgbImage {
    let (w, h) = source.dimensions();
    let (cw, ch) = if u64::from(w) * u64::from(HEIGHT) > u64::from(h) * u64::from(WIDTH) {
        (
            (u64::from(h) * u64::from(WIDTH) / u64::from(HEIGHT)) as u32,
            h,
        )
    } else {
        (
            w,
            (u64::from(w) * u64::from(HEIGHT) / u64::from(WIDTH)) as u32,
        )
    };
    let (cw, ch) = (cw.max(1), ch.max(1));
    let mut cropped = crop_imm(source, (w - cw) / 2, (h - ch) / 2, cw, ch).to_image();
    for p in cropped.pixels_mut() {
        let alpha = u16::from(p[3]);
        for c in 0..3 {
            p[c] = (u16::from(p[c]) * alpha / 255) as u8;
        }
        p[3] = 255;
    }
    let scaled = resize(&cropped, WIDTH, HEIGHT, FilterType::Lanczos3);
    RgbImage::from_fn(WIDTH, HEIGHT, |x, y| {
        let p = scaled.get_pixel(x, y);
        image::Rgb([p[0], p[1], p[2]])
    })
}

/// 4:2:0 baseline, the layout known to work on the panel.
fn encode_jpeg(picture: &RgbImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder.encode(picture, WIDTH as u16, HEIGHT as u16, ColorType::Rgb)?;
    Ok(out)
}

/// Full, non-interlaced frames; the firmware draws interlaced ones as squashed copies.
fn encode_gif(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut encoder: Option<Encoder<Vec<u8>>> = None;
    let decoder = GifDecoder::new(Cursor::new(bytes))?;
    check_size(decoder.dimensions())?;
    for frame in decoder.into_frames() {
        let frame = frame?;
        let (num, den) = frame.delay().numer_denom_ms();
        let picture = fit(frame.buffer());
        let mut converted = Frame::from_rgb_speed(WIDTH as u16, HEIGHT as u16, &picture, 10);
        // Browsers play 0 and 1 hundredths as 10; do the same.
        converted.delay = match (num / den.max(1) + 5) / 10 {
            0 | 1 => 10,
            hundredths => hundredths.min(u32::from(u16::MAX)) as u16,
        };
        converted.dispose = DisposalMethod::Background;
        let encoder = match &mut encoder {
            Some(e) => e,
            none => {
                // The first palette goes in the header, where every decoder looks for one.
                let palette = converted.palette.take().unwrap_or_default();
                let mut e = Encoder::new(Vec::new(), WIDTH as u16, HEIGHT as u16, &palette)?;
                e.set_repeat(Repeat::Infinite)?;
                none.insert(e)
            }
        };
        encoder.write_frame(&converted)?;
        ensure!(
            encoder.get_ref().len() <= MAX_OUTPUT,
            "the converted GIF does not fit in the cooler"
        );
    }
    Ok(encoder.context("the GIF has no frames")?.into_inner()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn animation(colors: &[[u8; 3]], w: u16, h: u16, delay: u16) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = Encoder::new(&mut out, w, h, &[]).unwrap();
        for c in colors {
            let mut f = Frame::from_rgb(w, h, &c.repeat(usize::from(w) * usize::from(h)));
            f.delay = delay;
            e.write_frame(&f).unwrap();
        }
        drop(e);
        out
    }

    #[test]
    fn crops_the_center_and_flattens_transparency() {
        let wide = RgbaImage::from_fn(800, 240, |x, _| {
            if (240..560).contains(&x) {
                Rgba([200, 0, 0, 255])
            } else {
                Rgba([0, 255, 0, 255])
            }
        });
        let out = fit(&wide);
        assert_eq!(out.dimensions(), (WIDTH, HEIGHT));
        assert!(out.pixels().all(|p| p[1] == 0 && p[0] > 190));
        assert!(
            fit(&RgbaImage::from_pixel(50, 90, Rgba([255, 255, 255, 0])))
                .pixels()
                .all(|p| p.0 == [0; 3])
        );
        assert_eq!(fit(&RgbaImage::new(1, 1)).dimensions(), (WIDTH, HEIGHT));
    }

    #[test]
    fn keeps_every_frame_color_and_delay() {
        let source = animation(&[[255, 0, 0], [0, 255, 0], [0, 0, 255]], 64, 64, 7);
        let out = encode_gif(&source).unwrap();
        let frames = GifDecoder::new(Cursor::new(&out))
            .unwrap()
            .into_frames()
            .collect_frames()
            .unwrap();
        assert_eq!(frames.len(), 3);
        for (i, f) in frames.iter().enumerate() {
            assert_eq!(f.buffer().dimensions(), (WIDTH, HEIGHT));
            assert!(f.buffer().get_pixel(160, 120)[i] > 240);
            assert_eq!(
                f.delay().numer_denom_ms().0 / f.delay().numer_denom_ms().1,
                70
            );
        }
        let mut raw = gif::DecodeOptions::new()
            .read_info(Cursor::new(&out))
            .unwrap();
        assert!(raw.global_palette().is_some());
        while let Some(f) = raw.next_frame_info().unwrap() {
            assert!(!f.interlaced);
        }
    }

    #[test]
    fn writes_a_jpeg_of_the_panel_size() {
        let out = encode_jpeg(&RgbImage::new(WIDTH, HEIGHT)).unwrap();
        assert!(out.starts_with(&[0xFF, 0xD8]));
        // Baseline frame header: three components, the first (luma) sampled 2x2.
        let sof = out.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        assert_eq!((out[sof + 9], out[sof + 11]), (3, 0x22));
        assert_eq!(
            image::load_from_memory(&out)
                .unwrap()
                .to_rgb8()
                .dimensions(),
            (WIDTH, HEIGHT)
        );
    }

    #[test]
    fn rejects_pictures_without_pixels_or_absurdly_large() {
        assert!(check_size((0, 10)).is_err());
        assert!(check_size((10, 65_535)).is_err());
        let mut empty = animation(&[[1, 2, 3]], 8, 8, 5);
        empty[6..8].fill(0);
        assert!(encode_gif(&empty).is_err());
    }
}
