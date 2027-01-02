//! The only animated-WebP consumer. Ordinary texture admission stays static.

mod container;

use crate::engine::render::Renderer;
use image_webp::WebPDecoder;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Medium {
    Poster,
    Movie,
}

impl Medium {
    const fn limits(self) -> (&'static str, usize, u32, u32) {
        match self {
            Self::Poster => ("poster.webp", 2 * 1024 * 1024, 1920, 1080),
            Self::Movie => ("loop.webp", 16 * 1024 * 1024, 1280, 720),
        }
    }
}

pub(super) struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Frame {
    pub(super) fn upload(&self, renderer: &mut Renderer) -> Result<(), String> {
        renderer.set_menu_frame(self.width, self.height, &self.rgba)
    }
}

pub(super) struct Sample {
    pub frame: Frame,
    pub cycle: u64,
    delay: Duration,
}

impl Sample {
    pub(super) fn deadline(&self, start: Instant) -> Result<Instant, String> {
        start
            .checked_add(self.delay)
            .ok_or_else(|| "movie clock overflow".into())
    }
}

struct Decoder {
    source: WebPDecoder<Cursor<Vec<u8>>>,
    rgba_len: usize,
    rgb: Vec<u8>,
}

impl Decoder {
    fn open(kind: Medium, cancelled: &AtomicBool) -> Result<Self, String> {
        let bytes = container::read(kind, cancelled)?;
        let mut source = WebPDecoder::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
        let (width, height) = source.dimensions();
        let (_, _, max_width, max_height) = kind.limits();
        let valid_width = (1..=max_width).contains(&width);
        let valid_height = (1..=max_height).contains(&height);
        if !valid_width
            || !valid_height
            || width.saturating_mul(9) != height.saturating_mul(16)
            || source.is_animated() != matches!(kind, Medium::Movie)
        {
            return Err("incorrect menu image type or dimensions".into());
        }
        let pixels = width
            .checked_mul(height)
            .and_then(|area| usize::try_from(area).ok())
            .ok_or("menu image dimensions overflow")?;
        let rgba_len = pixels.checked_mul(4).ok_or("menu RGBA size overflow")?;
        let input_len = pixels
            .checked_mul(if source.has_alpha() { 4 } else { 3 })
            .ok_or("menu image size overflow")?;
        if source.output_buffer_size() != Some(input_len) {
            return Err("inconsistent menu decoder output".into());
        }
        source.set_memory_limit(rgba_len);
        let rgb = if source.has_alpha() {
            Vec::new()
        } else {
            vec![0; input_len]
        };
        Ok(Self {
            source,
            rgba_len,
            rgb,
        })
    }

    /// Reuse the packed RGB scratch plane when the decoder strips opaque
    /// alpha. Composited RGBA frames decode directly into the circulating slot.
    fn decode(&mut self, mut rgba: Vec<u8>) -> Result<(Frame, u32), String> {
        rgba.resize(self.rgba_len, 0);
        let output = if self.rgb.is_empty() {
            rgba.as_mut_slice()
        } else {
            self.rgb.as_mut_slice()
        };
        let delay = if self.source.is_animated() {
            self.source
                .read_frame(output)
                .map_err(|error| error.to_string())?
        } else {
            self.source
                .read_image(output)
                .map_err(|error| error.to_string())?;
            0
        };
        if !self.rgb.is_empty() {
            for (&[red, green, blue], pixel) in self
                .rgb
                .as_chunks::<3>()
                .0
                .iter()
                .zip(rgba.as_chunks_mut::<4>().0)
            {
                *pixel = [red, green, blue, 255];
            }
        }
        let (width, height) = self.source.dimensions();
        Ok((
            Frame {
                width,
                height,
                rgba,
            },
            delay,
        ))
    }
}

pub(super) fn poster(cancelled: &AtomicBool) -> Result<Frame, String> {
    let mut decoder = Decoder::open(Medium::Poster, cancelled)?;
    if cancelled.load(Ordering::Acquire) {
        return Err("poster cancelled".into());
    }
    decoder.decode(Vec::new()).map(|(frame, _)| frame)
}

pub(super) struct Movie {
    decoder: Decoder,
    cycle: u64,
    frame: u32,
}

impl Movie {
    pub(super) fn open(cancelled: &AtomicBool) -> Result<Self, String> {
        let decoder = Decoder::open(Medium::Movie, cancelled)?;
        let source = &decoder.source;
        if !(2..=360).contains(&source.num_frames())
            || !(1_000..=12_000).contains(&source.loop_duration())
        {
            return Err("invalid movie length or frame count".into());
        }
        Ok(Self {
            decoder,
            cycle: 0,
            frame: 0,
        })
    }

    pub(super) fn next(&mut self, rgba: Vec<u8>) -> Result<Sample, String> {
        if self.frame == self.decoder.source.num_frames() {
            self.decoder.source.reset_animation();
            self.cycle = self.cycle.saturating_add(1);
            self.frame = 0;
        }
        let (frame, delay) = self.decoder.decode(rgba)?;
        if !(16..=250).contains(&delay) {
            return Err("movie frame duration is invalid".into());
        }
        self.frame = self.frame.saturating_add(1);
        Ok(Sample {
            frame,
            cycle: self.cycle,
            delay: Duration::from_millis(u64::from(delay)),
        })
    }
}
