//! Fixed storage DSP over Kira's existing preloaded sound and handle lifecycle.
use super::acoustics::{AcousticPath, RoomResponse};
use super::hrtf::{Kernel, TAPS};
use kira::command::{CommandReader, CommandWriter, command_writer_and_reader};
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::sound::{Sound, SoundData};
use kira::{Frame, info::Info};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Parameters {
    pub kernel: Kernel,
    pub binaural: f32,
    pub transmission: f32,
    pub lowpass: f32,
    pub admitted: bool,
    pub valid_until: Option<std::time::Instant>,
}
impl Parameters {
    pub fn new(kernel: &Kernel, binaural: bool, path: AcousticPath) -> Self {
        Self {
            kernel: *kernel,
            admitted: true,
            valid_until: None,
            binaural: if binaural { 1.0 } else { 0.0 },
            transmission: path.transmission,
            lowpass: if path.cutoff_hz >= 20_000.0 {
                1.0
            } else {
                1.0 - (-std::f32::consts::TAU * path.cutoff_hz / 48_000.0).exp()
            },
        }
    }
}
pub(super) struct WorldEpoch {
    pub current: Arc<AtomicU64>,
    pub voice: u64,
}
impl WorldEpoch {
    fn retired(&self) -> bool {
        self.current.load(Ordering::Acquire) != self.voice
    }
}
pub(super) struct SpatialData {
    epoch: Option<WorldEpoch>,
    data: StaticSoundData,
    receiver: CommandReader<Parameters>,
    initial: Parameters,
}
pub(super) fn spatial(
    data: StaticSoundData,
    initial: &Parameters,
    epoch: Option<WorldEpoch>,
) -> (SpatialData, CommandWriter<Parameters>) {
    let (sender, receiver) = command_writer_and_reader();
    (
        SpatialData {
            epoch,
            data,
            receiver,
            initial: *initial,
        },
        sender,
    )
}
impl SoundData for SpatialData {
    type Error = <StaticSoundData as SoundData>::Error;
    type Handle = StaticSoundHandle;
    fn into_sound(self) -> Result<(Box<dyn Sound>, Self::Handle), Self::Error> {
        let (inner, handle) = self.data.into_sound()?;
        Ok((
            Box::new(SpatialSound {
                epoch: self.epoch,
                inner,
                receiver: self.receiver,
                current: self.initial,
                target: self.initial,
                history: [0.0; TAPS * 2],
                cursor: 0,
                ramp: 0,
                silent_frames: 0,
                filtered: Frame::ZERO,
            }),
            handle,
        ))
    }
}
struct SpatialSound {
    epoch: Option<WorldEpoch>,
    inner: Box<dyn Sound>,
    receiver: CommandReader<Parameters>,
    current: Parameters,
    target: Parameters,
    history: [f32; TAPS * 2],
    cursor: usize,
    ramp: u16,
    silent_frames: usize,
    filtered: Frame,
}
impl Sound for SpatialSound {
    fn on_start_processing(&mut self) {
        self.inner.on_start_processing();
        if let Some(value) = self.receiver.read() {
            if self.target.kernel != value.kernel {
                self.ramp = 576;
            }
            if !self.current.admitted && value.admitted {
                // Start with the verified filter, fading gain from digital silence.
                self.current = value;
                self.current.transmission = 0.0;
            }
            self.target = value;
        }
    }

    fn process(&mut self, out: &mut [Frame], dt: f64, info: &Info) {
        if self.epoch.as_ref().is_some_and(WorldEpoch::retired) {
            out.fill(Frame::ZERO);
            return;
        }
        if !self.target.admitted {
            // Hold the source cursor: even a short clip survives bounded query admission.
            // Settle immediate stop/pause controls without advancing a sample.
            self.inner.process(&mut [], dt, info);
            out.fill(Frame::ZERO);
            return;
        }
        if self
            .target
            .valid_until
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            self.target.transmission = 0.0;
        }
        self.inner.process(out, dt, info);
        if out.iter().all(|frame| digital_zero(*frame)) {
            // Keep the complete FIR/IIR tail before skipping truly silent blocks.
            if self.silent_frames >= TAPS && digital_zero(self.filtered) {
                self.current = self.target;
                self.ramp = 0;
                self.silent_frames = self.silent_frames.saturating_add(out.len());
                return;
            }
            self.silent_frames = self.silent_frames.saturating_add(out.len());
        } else {
            self.silent_frames = 0;
        }
        for frame in out {
            const BLEND: f32 = 1.0 / 576.0;
            self.current.transmission = (self.target.transmission - self.current.transmission)
                .mul_add(BLEND, self.current.transmission);
            // A stale path targets zero. Settle at the existing digital-silence
            // floor instead of retaining subnormal gain during a long stall.
            if self.target.transmission.to_bits() == 0 {
                self.current.transmission = flush_silence(self.current.transmission);
            }
            self.current.lowpass =
                (self.target.lowpass - self.current.lowpass).mul_add(BLEND, self.current.lowpass);
            self.current.binaural = (self.target.binaural - self.current.binaural)
                .mul_add(BLEND, self.current.binaural);
            self.filtered.left =
                (frame.left - self.filtered.left).mul_add(self.current.lowpass, self.filtered.left);
            self.filtered.right = (frame.right - self.filtered.right)
                .mul_add(self.current.lowpass, self.filtered.right);
            self.filtered.left = flush_silence(self.filtered.left);
            self.filtered.right = flush_silence(self.filtered.right);
            let mono = f32::midpoint(self.filtered.left, self.filtered.right);
            if let Some(slot) = self.history.get_mut(self.cursor) {
                *slot = mono;
            }
            if let Some(slot) = self.history.get_mut(self.cursor.saturating_add(TAPS)) {
                *slot = mono;
            }
            let convolution = if self.current.binaural > 0.000_01 || self.target.binaural > 0.0 {
                let history = self
                    .history
                    .get(
                        self.cursor.saturating_add(1)
                            ..self.cursor.saturating_add(TAPS).saturating_add(1),
                    )
                    .unwrap_or_default();
                if self.ramp > 0 {
                    blend_kernel(
                        &mut self.current.kernel,
                        &self.target.kernel,
                        1.0 / f32::from(self.ramp),
                    );
                    self.ramp = self.ramp.saturating_sub(1);
                    if self.ramp == 0 {
                        self.current.kernel = self.target.kernel;
                    }
                }
                convolve(&self.current.kernel, history)
            } else {
                Frame::ZERO
            };
            frame.left = (convolution.left - self.filtered.left)
                .mul_add(self.current.binaural, self.filtered.left)
                * self.current.transmission;
            frame.right = (convolution.right - self.filtered.right)
                .mul_add(self.current.binaural, self.filtered.right)
                * self.current.transmission;
            self.cursor = self
                .cursor
                .saturating_add(1)
                .checked_rem(TAPS)
                .unwrap_or_default();
        }
    }
    fn finished(&self) -> bool {
        self.epoch.as_ref().is_some_and(WorldEpoch::retired)
            || (self.inner.finished()
                && (!self.target.admitted
                    || self.silent_frames >= 2048
                    || (self.silent_frames >= TAPS && digital_zero(self.filtered))))
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct OutputParameters {
    pub room: RoomResponse,
    pub gain: f32,
    pub music: Option<super::MusicId>,
    pub music_gain: f32,
    pub paused: bool,
    pub epoch: u64,
}

/// Stereo PCM remains packed. Loading, validation and retirement all happen
/// off the audio thread, with just a frame read needed during rendering.
pub(super) struct Score {
    samples: Box<[[u8; 4]]>,
    scale: f32,
}

impl Score {
    pub fn new(bytes: &[u8], pcm: std::ops::Range<usize>, gain: f32) -> Result<Self, String> {
        let data = bytes.get(pcm).ok_or("Missing music data")?;
        let (frames, rest) = data.as_chunks::<4>();
        if frames.is_empty() || !rest.is_empty() {
            return Err("Expected complete stereo music frames".into());
        }
        Ok(Self {
            samples: Box::from(frames),
            scale: gain / 32_768.0,
        })
    }
}

/// One sample clock for explicitly scored rooms. Returning during the hold or
/// fade reverses the envelope without seeking. Volume zero leaves time intact.
#[derive(Default)]
struct Transport {
    cursor: usize,
    dwell: u32,
    envelope: f32,
    selected: bool,
    last: Frame,
}

impl Transport {
    fn sample(&mut self, score: &Score, selected: bool, paused: bool) -> Frame {
        if paused {
            return self.last;
        }
        if selected != self.selected {
            self.dwell = 0;
            self.selected = selected;
        }
        self.dwell = self.dwell.saturating_add(1);
        if selected {
            if self.envelope <= 0.0 && self.dwell < 72_000 {
                return Frame::ZERO;
            }
            self.envelope = (self.envelope + 1.0 / (6.0 * 48_000.0)).min(1.0);
        } else if self.dwell >= 48_000 {
            self.envelope = (self.envelope - 1.0 / (4.0 * 48_000.0)).max(0.0);
        }
        if self.envelope <= 0.0 {
            self.last = Frame::ZERO;
            return Frame::ZERO;
        }
        let Some(&[a, b, c, d]) = score.samples.get(self.cursor) else {
            return Frame::ZERO;
        };
        self.cursor = self.cursor.saturating_add(1);
        if self.cursor == score.samples.len() {
            self.cursor = 0;
        }
        let gain = score.scale * smooth(self.envelope);
        self.last = Frame::new(
            f32::from(i16::from_le_bytes([a, b])) * gain,
            f32::from(i16::from_le_bytes([c, d])) * gain,
        );
        self.last
    }
}

fn smooth(x: f32) -> f32 {
    x * x * (-2.0_f32).mul_add(x, 3.0)
}

#[derive(Default)]
struct Gain {
    value: f32,
    remaining: u16,
}
impl Gain {
    const fn target(&mut self, old: f32, next: f32) {
        if old.to_bits() != next.to_bits() {
            self.remaining = 576;
        }
    }

    fn sample(&mut self, target: f32) -> f32 {
        if self.remaining > 0 {
            self.value += (target - self.value) / f32::from(self.remaining);
            self.remaining = self.remaining.saturating_sub(1);
            if self.remaining == 0 {
                self.value = target;
            }
        }
        self.value
    }
}

const DELAY_SAMPLES: usize = 8192;
struct Comb {
    data: Box<[Frame]>,
    cursor: usize,
    filtered: Frame,
}
impl Comb {
    fn new() -> Self {
        Self {
            data: vec![Frame::ZERO; DELAY_SAMPLES].into_boxed_slice(),
            cursor: 0,
            filtered: Frame::ZERO,
        }
    }
    fn clear(&mut self) {
        self.data.fill(Frame::ZERO);
        self.filtered = Frame::ZERO;
    }
    fn sample(&self, delay: f32) -> Frame {
        // Delay stays in 1..8190; integer conversion is bounded and cannot overflow.
        #[expect(
            clippy::as_conversions,
            clippy::cast_sign_loss,
            clippy::cast_possible_truncation,
            reason = "finite clamped delay below the fixed buffer length"
        )]
        let whole = delay as usize;
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "delay index is at most 8190, exactly representable as f32"
        )]
        let fraction = delay - whole as f32;
        let index = self
            .cursor
            .saturating_add(DELAY_SAMPLES)
            .saturating_sub(whole)
            % DELAY_SAMPLES;
        let next = index.saturating_add(DELAY_SAMPLES).saturating_sub(1) % DELAY_SAMPLES;
        let a = self.data.get(index).copied().unwrap_or(Frame::ZERO);
        let b = self.data.get(next).copied().unwrap_or(Frame::ZERO);
        Frame::new(
            (b.left - a.left).mul_add(fraction, a.left),
            (b.right - a.right).mul_add(fraction, a.right),
        )
    }
    fn read_pair(&self, a: Tap, b: Tap, blend: f32) -> Frame {
        let first = self.sample(a.delay);
        if blend <= 0.0 || a.delay.to_bits() == b.delay.to_bits() {
            return first;
        }
        let second = self.sample(b.delay);
        Frame::new(
            (second.left - first.left).mul_add(blend, first.left),
            (second.right - first.right).mul_add(blend, first.right),
        )
    }

    fn process(&mut self, input: Frame, a: Tap, b: Tap, blend: f32, damping: f32) -> Frame {
        let delayed = self.read_pair(a, b, blend);
        let feedback = (b.gain - a.gain).mul_add(blend, a.gain);
        self.filtered.left =
            (delayed.left - self.filtered.left).mul_add(damping, self.filtered.left);
        self.filtered.right =
            (delayed.right - self.filtered.right).mul_add(damping, self.filtered.right);
        self.filtered.left = flush_silence(self.filtered.left);
        self.filtered.right = flush_silence(self.filtered.right);
        if let Some(slot) = self.data.get_mut(self.cursor) {
            *slot = Frame::new(
                self.filtered.right.mul_add(feedback, input.left),
                self.filtered.left.mul_add(feedback, input.right),
            );
        }
        self.cursor = self.cursor.saturating_add(1) % DELAY_SAMPLES;
        delayed
    }
}
#[derive(Clone, Copy, PartialEq)]
struct Tap {
    delay: f32,
    gain: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct Field {
    tail: [Tap; 4],
    early: [Tap; 3],
}

impl From<RoomResponse> for Field {
    fn from(room: RoomResponse) -> Self {
        const SAMPLES_PER_METRE: f32 = 48_000.0 / 343.0;
        let [w, h, d] = room.size;
        let duration = room.decay_seconds.clamp(0.12, 3.0);
        // Slightly different round trips keep square-room modes from aligning.
        let tail = [w * 2.03, h * 1.87, d * 1.97, (w + h + d) * 0.75].map(|path| {
            let delay = (path * SAMPLES_PER_METRE).clamp(600.0, 8_000.0);
            Tap {
                delay,
                gain: 10.0_f32
                    .powf(-3.0 * delay / (48_000.0 * duration))
                    .min(0.97),
            }
        });
        let early = room.early_paths.map(|path| Tap {
            delay: (path * SAMPLES_PER_METRE).clamp(72.0, 8_000.0),
            gain: 0.21 * (1.0 - room.damping) / path.mul_add(0.055, 1.0),
        });
        Self { tail, early }
    }
}

/// One fixed four-comb stereo room. Crossfade between fixed read positions
/// instead of sweeping a delay through the existing tail and bending its pitch.
pub(super) struct RoomEffect {
    lines: [Comb; 4],
    early: Comb,
    receiver: CommandReader<OutputParameters>,
    target: OutputParameters,
    master: Gain,
    music_gain: Gain,
    transport: Transport,
    wet: f32,
    damping: f32,
    field: Field,
    next: Field,
    pending: bool,
    blend: u16,
}

impl RoomEffect {
    pub fn new(receiver: CommandReader<OutputParameters>) -> Self {
        let field = Field::from(RoomResponse::default());
        Self {
            lines: std::array::from_fn(|_| Comb::new()),
            early: Comb::new(),
            receiver,
            target: OutputParameters::default(),
            master: Gain::default(),
            music_gain: Gain::default(),
            transport: Transport::default(),
            wet: 0.0,
            damping: 0.0,
            field,
            next: field,
            pending: false,
            blend: 0,
        }
    }
    pub const fn epoch(&self) -> u64 {
        self.target.epoch
    }

    pub fn begin(&mut self) {
        if let Some(value) = self.receiver.read() {
            if value.epoch != self.target.epoch {
                for line in &mut self.lines {
                    line.clear();
                }
                self.early.clear();
                self.transport = Transport::default();
                self.field = Field::from(value.room);
                self.next = self.field;
                self.pending = false;
                self.blend = 0;
                self.wet = value.room.wet;
                self.damping = value.room.damping;
            } else if value.room != self.target.room {
                self.pending = true;
            }
            self.master.target(self.target.gain, value.gain);
            self.music_gain
                .target(self.target.music_gain, value.music_gain);
            self.target = value;
        }
    }

    fn reflection(&mut self, input: Frame) -> Frame {
        const TRANSITION: u16 = 3_072;
        let blend = smooth(f32::from(self.blend) / f32::from(TRANSITION));
        self.wet += (self.target.room.wet - self.wet) / 8_640.0;
        self.damping += (self.target.room.damping - self.damping) / 8_640.0;
        let damping = (1.0 - self.damping).clamp(0.05, 0.95);
        let mut wet = Frame::ZERO;
        for ((line, a), b) in self
            .lines
            .iter_mut()
            .zip(self.field.tail)
            .zip(self.next.tail)
        {
            let reflected = line.process(input, a, b, blend, damping);
            wet.left = f32::mul_add(reflected.left, 0.25, wet.left);
            wet.right = f32::mul_add(reflected.right, 0.25, wet.right);
        }
        if let Some(slot) = self.early.data.get_mut(self.early.cursor) {
            *slot = input;
        }
        for (a, b) in self.field.early.into_iter().zip(self.next.early) {
            let early = self.early.read_pair(a, b, blend);
            let gain = (b.gain - a.gain).mul_add(blend, a.gain);
            wet.left = early.left.mul_add(gain, wet.left);
            wet.right = early.right.mul_add(gain, wet.right);
        }
        self.early.cursor = self.early.cursor.saturating_add(1) % DELAY_SAMPLES;
        if self.blend > 0 {
            self.blend = self.blend.saturating_add(1);
            if self.blend >= TRANSITION {
                self.field = self.next;
                self.blend = 0;
            }
        }
        Frame::new(
            wet.left.mul_add(self.wet, input.left),
            wet.right.mul_add(self.wet, input.right),
        )
    }

    pub fn process(&mut self, samples: &mut [f32], score: Option<&Score>) {
        // Finish a 64 ms crossfade before accepting the latest moving target.
        // Neither the old nor new read head moves while it is audible.
        if self.pending && self.blend == 0 {
            self.next = Field::from(self.target.room);
            self.blend = u16::from(self.next != self.field);
            self.pending = false;
        }
        for pair in samples.as_chunks_mut::<2>().0 {
            let world = self.reflection(Frame::new(pair[0], pair[1]));
            let music = score.map_or(Frame::ZERO, |clip| {
                self.transport
                    .sample(clip, self.target.music.is_some(), self.target.paused)
            });
            let music_gain = self.music_gain.sample(self.target.music_gain);
            let master = self.master.sample(self.target.gain);
            pair[0] = music.left.mul_add(music_gain, world.left) * master;
            pair[1] = music.right.mul_add(music_gain, world.right) * master;
        }
    }
}

fn flush_silence(value: f32) -> f32 {
    if value.abs() < 1.0e-20 { 0.0 } else { value }
}

// Explicit vector multiply/add avoids scalar fused-operation fallbacks on
// portable targets without FMA. Complete taps/sample rate are retained.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam Vec4 multiply/add operate only on floats; they have no integer-overflow or panic path"
)]
fn convolve(kernel: &Kernel, history: &[f32]) -> Frame {
    let mut left = glam::Vec4::ZERO;
    let mut right = glam::Vec4::ZERO;
    for (taps, samples) in kernel
        .as_chunks::<4>()
        .0
        .iter()
        .zip(history.as_chunks::<4>().0.iter().rev())
    {
        let input = glam::Vec4::new(samples[3], samples[2], samples[1], samples[0]);
        left += input * glam::Vec4::new(taps[0].left, taps[1].left, taps[2].left, taps[3].left);
        right +=
            input * glam::Vec4::new(taps[0].right, taps[1].right, taps[2].right, taps[3].right);
    }
    Frame::new(left.element_sum(), right.element_sum())
}
fn blend_kernel(current: &mut Kernel, target: &Kernel, blend: f32) {
    for (previous, next) in current
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(target.as_chunks::<2>().0)
    {
        let from = glam::Vec4::new(
            previous[0].left,
            previous[0].right,
            previous[1].left,
            previous[1].right,
        );
        let to = glam::Vec4::new(next[0].left, next[0].right, next[1].left, next[1].right);
        let [a, b, c, d] = from.lerp(to, blend).to_array();
        previous[0] = Frame::new(a, b);
        previous[1] = Frame::new(c, d);
    }
}

const fn digital_zero(frame: Frame) -> bool {
    frame.left.abs().to_bits() == 0 && frame.right.abs().to_bits() == 0
}
