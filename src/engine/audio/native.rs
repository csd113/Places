use std::ffi::{c_int, c_void};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use glam::Vec3;
use kira::backend::{Backend, Renderer};
use kira::command::{CommandReader, CommandWriter, command_writer_and_reader};
use kira::sound::PlaybackState;
use kira::sound::static_sound::{StaticSoundData, StaticSoundHandle};
use kira::track::MainTrackBuilder;
use kira::{AudioManager, AudioManagerSettings, Capacities, Decibels, Tween};
use rtrb::{Consumer, Producer, RingBuffer};
use sdl3::sys::audio::{self, SDL_AudioStream};

use super::acoustics::{AcousticPath, AcousticScene};
use super::catalog::{self, Cue, valid_gain};
use super::dsp::{self, OutputParameters, Parameters, RoomEffect, Score};
use super::installed::Role;
use super::wav::{WavInfo, wav_info};
use super::{
    AudioBus, AudioCatalog, AudioSettings, AudioStats, AudioVoiceSnapshot, Listener,
    MAX_AUDIO_FILE_BYTES, MAX_DECODED_BYTES, MAX_VOICES, MusicId, PlayRequest, RoomAmbience,
    SourceId, TimeDomain,
};
use super::{SpatialMode, hrtf};

const OUTPUT_RATE: u32 = 48_000;
const OUTPUT_RATE_I32: i32 = 48_000;
const CALLBACK_SAMPLES: usize = 2048;
const MAX_CALLBACK_SAMPLES: usize = 16_384;
const CAPTURE_FRAMES: usize = 96_000;
// Six nominal query opportunities fit within 120 ms. Under a longer dirty
// interval, fade a stale cached path rather than keep an old open doorway audible.
// This is an age policy, not an OS/callback scheduling deadline.
const MAX_STALE_PATH_AGE: Duration = Duration::from_millis(150);

#[derive(Default)]
struct OutputCounters {
    frames: AtomicU64,
    delivered_epoch: AtomicU64,
    callback_wall_nanos: AtomicU64,
    callback_calls: AtomicU64,
    callback_max_nanos: AtomicU64,
    admission_wall_nanos: AtomicU64,
    renderer_wall_nanos: AtomicU64,
    room_wall_nanos: AtomicU64,
    submission_wall_nanos: AtomicU64,
    callback_histogram: [AtomicU64; 8],
    mix_wall_nanos: AtomicU64,
    mix_blocks: AtomicU64,
    mix_max_nanos: AtomicU64,
    errors: AtomicU64,
    peak: AtomicU32,
    capture_dropped: AtomicU64,
    resource_gate: AtomicBool,
}

/// Kira 0.12.5 frees arena slots before publishing retired sounds, while play
/// reserves then drains retired sounds. Interleaving those boundaries can fill
/// its retired queue and panic on the next retirement. Exclude only publication
/// and `on_start_processing` without waiting: a busy callback keeps rendering
/// existing sounds, and a busy gameplay start follows bounded retry/drop policy.
struct ResourceGate<'a>(&'a AtomicBool);

impl<'a> ResourceGate<'a> {
    fn try_acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_previous| Self(flag))
    }
}

impl Drop for ResourceGate<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn resource_boundary(gate: &AtomicBool, boundary: impl FnOnce()) {
    let Some(_guard) = ResourceGate::try_acquire(gate) else {
        return;
    };
    boundary();
}

struct OutputCallback {
    renderer: Renderer,
    scratch: Box<[f32]>,
    counters: Arc<OutputCounters>,
    capture: Option<Producer<[f32; 2]>>,
    measure_mix: bool,
    room: RoomEffect,
    score: Option<Score>,
}

struct SdlSettings {
    subsystem: sdl3::AudioSubsystem,
    capture: bool,
    output_parameters: CommandReader<OutputParameters>,
}

/// The stream is destroyed before callback storage, so SDL cannot race freed
/// callback userdata. SDL's logical default device follows device changes.
struct SdlBackend {
    subsystem: sdl3::AudioSubsystem,
    stream: Option<NonNull<SDL_AudioStream>>,
    callback: Option<NonNull<OutputCallback>>,
    counters: Arc<OutputCounters>,
    capture: Option<Consumer<[f32; 2]>>,
    capture_enabled: bool,
    output_parameters: Option<CommandReader<OutputParameters>>,
}

impl Backend for SdlBackend {
    type Settings = SdlSettings;
    type Error = String;

    fn setup(settings: Self::Settings, _buffer_size: usize) -> Result<(Self, u32), String> {
        Ok((
            Self {
                subsystem: settings.subsystem,
                stream: None,
                callback: None,
                counters: Arc::new(OutputCounters::default()),
                capture: None,
                capture_enabled: settings.capture,
                output_parameters: Some(settings.output_parameters),
            },
            OUTPUT_RATE,
        ))
    }

    fn start(&mut self, renderer: Renderer) -> Result<(), String> {
        if self.stream.is_some() {
            return Err("audio stream already initialized".to_owned());
        }
        let requested_device = select_output_device(&self.subsystem)?;
        let producer = if self.capture_enabled {
            let (producer, consumer) = RingBuffer::new(CAPTURE_FRAMES);
            self.capture = Some(consumer);
            Some(producer)
        } else {
            None
        };
        let receiver = self
            .output_parameters
            .take()
            .ok_or("missing output controls")?;
        let callback = Box::new(OutputCallback {
            room: RoomEffect::new(receiver),
            score: None,
            renderer,
            scratch: vec![0.0; CALLBACK_SAMPLES].into_boxed_slice(),
            counters: Arc::clone(&self.counters),
            capture: producer,
            measure_mix: std::env::var("PLACES_BENCH").as_deref() == Ok("1"),
        });
        let spec = audio::SDL_AudioSpec {
            format: audio::SDL_AUDIO_F32,
            channels: 2,
            freq: OUTPUT_RATE_I32,
        };
        // Hand stable ownership to the raw-pointer owner before SDL can call
        // it. Scene publication is serialized by SDL's stream lock.
        let callback_raw = Box::into_raw(callback);
        let userdata = callback_raw.cast::<c_void>();
        // SAFETY: SDL is initialized by the retained AudioSubsystem. spec lives
        // through this synchronous open; boxed callback userdata stays stable
        // until Drop destroys the stream and synchronizes its callback first.
        let raw = unsafe {
            audio::SDL_OpenAudioDeviceStream(
                requested_device,
                &raw const spec,
                Some(render_callback),
                userdata,
            )
        };
        let Some(stream) = NonNull::new(raw) else {
            // SAFETY: open failed, so SDL retained no callback. callback_raw
            // came from Box::into_raw above and has not been reconstructed.
            unsafe {
                drop(Box::from_raw(callback_raw));
            }
            return Err(sdl3::get_error().to_string());
        };
        // SAFETY: stream is live and SDL owns the returned device-name pointer.
        let device = unsafe { audio::SDL_GetAudioStreamDevice(stream.as_ptr()) };
        // SAFETY: querying a live logical device; SDL may return null on error.
        let name = unsafe { audio::SDL_GetAudioDeviceName(device) };
        let device_name = if name.is_null() {
            "unavailable".into()
        } else {
            // SAFETY: SDL supplies a valid NUL-terminated name for this query.
            unsafe { std::ffi::CStr::from_ptr(name) }
                .to_string_lossy()
                .into_owned()
        };
        let mut actual = spec;
        let mut frames = 0_i32;
        // SAFETY: output pointers refer to live, uniquely borrowed stack values.
        let format_ok =
            unsafe { audio::SDL_GetAudioDeviceFormat(device, &raw mut actual, &raw mut frames) };
        crate::engine::logging::info(format!(
            "[audio] device={device_name:?} driver={:?} mixer=48000Hz/stereo actual={}Hz/{}channels buffer_frames={frames} format_ok={format_ok}",
            self.subsystem.current_audio_driver(),
            actual.freq,
            actual.channels
        ));
        self.callback = NonNull::new(callback_raw);
        self.stream = Some(stream);
        // SAFETY: stream is an owned, live SDL audio stream from the call above.
        if !unsafe { audio::SDL_ResumeAudioStreamDevice(stream.as_ptr()) } {
            return Err(sdl3::get_error().to_string());
        }
        Ok(())
    }
}

impl SdlBackend {
    /// The game thread only exchanges a prepared buffer during scene changes.
    /// SDL already holds the stream lock when calling `render_callback`. No
    /// waiting, allocation or retirement is added to that callback.
    fn replace_score(&self, score: Option<Score>) -> Result<(), String> {
        let stream = self.stream.ok_or("Music requires the live audio stream")?;
        let mut callback = self.callback.ok_or("Missing audio callback")?;
        // SAFETY: this backend owns the live stream. SDL serializes this lock
        // with its callback, so no callback can access the slot during the swap.
        if !unsafe { audio::SDL_LockAudioStream(stream.as_ptr()) } {
            return Err(sdl3::get_error().to_string());
        }
        // SAFETY: the callback allocation stays pinned until stream destruction.
        // The exclusive borrow ends here, before the stream can resume rendering.
        let old = std::mem::replace(&mut unsafe { callback.as_mut() }.score, score);
        // SAFETY: same stream and thread as the successful lock above. The swap
        // is infallible, with no other SDL calls or deallocations under the lock.
        let unlocked = unsafe { audio::SDL_UnlockAudioStream(stream.as_ptr()) };
        drop(old);
        if unlocked {
            Ok(())
        } else {
            Err(sdl3::get_error().to_string())
        }
    }
}

impl Drop for SdlBackend {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            // SAFETY: this uniquely owned stream is destroyed exactly once;
            // SDL unbinds/closes its device and finishes callbacks before our
            // callback Box and AudioSubsystem fields are dropped afterward.
            unsafe {
                audio::SDL_DestroyAudioStream(stream.as_ptr());
            }
        }
        if let Some(callback) = self.callback.take() {
            // SAFETY: the stream and all callbacks have finished above. This
            // pointer uniquely owns the original Box::into_raw allocation.
            unsafe {
                drop(Box::from_raw(callback.as_ptr()));
            }
        }
    }
}

unsafe extern "C" fn render_callback(
    userdata: *mut c_void,
    stream: *mut SDL_AudioStream,
    additional_bytes: c_int,
    _total_bytes: c_int,
) {
    if userdata.is_null() || stream.is_null() || additional_bytes <= 0_i32 {
        return;
    }
    // SAFETY: SDL passes the stable boxed OutputCallback pointer supplied at
    // open. Its per-stream lock serializes callbacks; the owner destroys the
    // stream before freeing this Box. Only a locked score exchange shares it.
    let _realtime = super::RealtimeGuard::enter();
    // SAFETY: userdata is the uniquely owned stable callback Box described above.
    let output = unsafe { &mut *userdata.cast::<OutputCallback>() };
    let callback_start = output.measure_mix.then(std::time::Instant::now);
    let requested = usize::try_from(additional_bytes)
        .unwrap_or_default()
        .checked_div(size_of::<f32>())
        .unwrap_or_default();
    let mut remaining = requested.min(MAX_CALLBACK_SAMPLES);
    remaining = remaining.saturating_sub(remaining % 2);
    output.room.begin();
    output
        .counters
        .delivered_epoch
        .store(output.room.epoch(), Ordering::Relaxed);
    resource_boundary(&output.counters.resource_gate, || {
        output.renderer.on_start_processing();
    });
    if let Some(start) = callback_start {
        add_elapsed(&output.counters.admission_wall_nanos, start);
    }
    while remaining > 0 {
        let count = remaining.min(output.scratch.len());
        let Some(samples) = output.scratch.get_mut(..count) else {
            break;
        };
        let mix_start = output.measure_mix.then(std::time::Instant::now);
        output.renderer.process(samples, 2);
        if let Some(start) = mix_start {
            add_elapsed(&output.counters.renderer_wall_nanos, start);
        }
        let room_start = output.measure_mix.then(std::time::Instant::now);
        output.room.process(samples, output.score.as_ref());
        if let Some(start) = room_start {
            add_elapsed(&output.counters.room_wall_nanos, start);
        }
        if let Some(start) = mix_start {
            let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let _time = output
                .counters
                .mix_wall_nanos
                .fetch_add(nanos, Ordering::Relaxed);
            let _blocks = output.counters.mix_blocks.fetch_add(1, Ordering::Relaxed);
            let _maximum = output
                .counters
                .mix_max_nanos
                .fetch_max(nanos, Ordering::Relaxed);
        }
        let mut peak = 0.0_f32;
        for sample in samples.iter_mut() {
            if !sample.is_finite() {
                *sample = 0.0;
            }
            peak = peak.max(sample.abs());
        }
        let _previous_peak = output
            .counters
            .peak
            .fetch_max(peak.to_bits(), Ordering::Relaxed);
        if let Some(capture) = &mut output.capture {
            for pair in samples.as_chunks::<2>().0 {
                if capture.push(*pair).is_err() {
                    let _dropped = output
                        .counters
                        .capture_dropped
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let byte_count =
            c_int::try_from(count.saturating_mul(size_of::<f32>())).unwrap_or_default();
        // SAFETY: samples is a valid contiguous f32 buffer of byte_count bytes;
        // SDL copies it synchronously while its callback holds the stream lock.
        let submission_start = output.measure_mix.then(std::time::Instant::now);
        // SAFETY: the same live, contiguous sample buffer and synchronous SDL
        // copy contract documented above apply across the optional clock read.
        let submitted =
            unsafe { audio::SDL_PutAudioStreamData(stream, samples.as_ptr().cast(), byte_count) };
        if let Some(start) = submission_start {
            add_elapsed(&output.counters.submission_wall_nanos, start);
        }
        if !submitted {
            let _errors = output.counters.errors.fetch_add(1, Ordering::Relaxed);
            break;
        }
        let _frames = output.counters.frames.fetch_add(
            u64::try_from(count / 2).unwrap_or_default(),
            Ordering::Relaxed,
        );
        remaining = remaining.saturating_sub(count);
    }
    record_callback(&output.counters, callback_start);
}

fn record_callback(counters: &OutputCounters, callback_start: Option<std::time::Instant>) {
    if let Some(start) = callback_start {
        let nanos = u64::try_from(start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let _time = counters
            .callback_wall_nanos
            .fetch_add(nanos, Ordering::Relaxed);
        let _calls = counters.callback_calls.fetch_add(1, Ordering::Relaxed);
        let _maximum = counters
            .callback_max_nanos
            .fetch_max(nanos, Ordering::Relaxed);
        // Fixed noncumulative histogram boundaries: 0.25/0.5/1/2/4/8/16 ms, then infinity.
        let bucket = [
            250_000_u64,
            500_000,
            1_000_000,
            2_000_000,
            4_000_000,
            8_000_000,
            16_000_000,
        ]
        .partition_point(|limit| nanos > *limit);
        if let Some(counter) = counters.callback_histogram.get(bucket) {
            let _sample = counter.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn add_elapsed(counter: &AtomicU64, started: std::time::Instant) {
    let nanos = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let _time = counter.fetch_add(nanos, Ordering::Relaxed);
}

struct LoadedCue {
    id: String,
    variants: Vec<StaticSoundData>,
    next_variant: usize,
    gain: f32,
    looping: bool,
    spatial: bool,
    min_distance: f32,
    max_distance: f32,
}

impl LoadedCue {
    fn new(cue: &Cue, variants: Vec<StaticSoundData>) -> Self {
        Self {
            id: cue.id.clone(),
            variants,
            next_variant: 0,
            gain: cue.gain,
            looping: cue.looping,
            spatial: cue.spatial,
            min_distance: cue.min_distance,
            max_distance: cue.max_distance,
        }
    }
}

struct Voice {
    parameters: CommandWriter<Parameters>,
    path: AcousticPath,
    last_parameters: Parameters,
    last_direction: Option<Vec3>,
    dirty_since: Option<std::time::Instant>,
    cached_position: Option<Vec3>,
    cached_listener: Vec3,
    revision: u64,
    handle: StaticSoundHandle,
    source: Option<SourceId>,
    position: Option<Vec3>,
    direction: Option<Vec3>,
    gain: f32,
    time_domain: TimeDomain,
    bus: AudioBus,
    spatial: bool,
    min_distance: f32,
    max_distance: f32,
    paused: bool,
    cue_index: usize,
    looping: bool,
}

#[derive(Clone, Copy)]
struct PendingPlay {
    cue_index: usize,
    request: PlayRequest,
}

#[derive(Clone, Copy)]
struct Mix {
    listener: Listener,
    right: Vec3,
    settings: AudioSettings,
    paused: bool,
    world_scale: f32,
}

impl Default for Mix {
    fn default() -> Self {
        Self {
            listener: Listener::default(),
            right: Vec3::X,
            settings: AudioSettings::default(),
            paused: false,
            world_scale: 1.0,
        }
    }
}

pub(super) struct NativeAudio {
    manager: AudioManager<SdlBackend>,
    cues: Vec<LoadedCue>,
    asset_root: PathBuf,
    shared_cues: usize,
    level_bytes: usize,
    music: Option<MusicId>,
    voices: Vec<Option<Voice>>,
    pending: Vec<Option<PendingPlay>>,
    mix: Mix,
    stats: AudioStats,
    counters: Arc<OutputCounters>,
    scene: AcousticScene,
    scene_active: bool,
    room: super::acoustics::RoomResponse,
    room_sample: Option<(Vec3, u64)>,
    output_parameters: CommandWriter<OutputParameters>,
    last_output: Option<OutputParameters>,
    acoustic_cursor: usize,
    acoustic_tick: std::time::Instant,
    epoch: u64,
    world_epoch: Arc<AtomicU64>,
    events: std::collections::VecDeque<super::SoundEvent>,
}

pub(super) struct PreparedLibrary {
    asset_root: PathBuf,
    cues: Vec<LoadedCue>,
    loaded_clips: usize,
    decoded_bytes: usize,
}

impl PreparedLibrary {
    pub fn load(asset_root: &Path, cancelled: &impl Fn() -> bool) -> Result<Self, String> {
        let mut timing = crate::engine::perf::loading::StageTimer::new("audio-init");
        let catalog = AudioCatalog::load(asset_root)?;
        timing.step("catalog");
        let (cues, loaded_clips, decoded_bytes) = load_clips(asset_root, &catalog, cancelled)?;
        timing.step("clips");
        Ok(Self {
            asset_root: asset_root.to_path_buf(),
            cues,
            loaded_clips,
            decoded_bytes,
        })
    }
}

/// Device-free variants and packed music. Account for the shared library
/// and the current scene while another scene is still cancellable.
pub(super) struct Recordings {
    root: PathBuf,
    before: usize,
    pub(super) bytes: usize,
    cues: Vec<LoadedCue>,
    score: Option<Score>,
}

impl Recordings {
    pub(super) fn read(
        &mut self,
        selection: super::LevelAudio,
        verified: Option<&crate::engine::package::dependencies::VerifiedInputs>,
    ) -> Result<(), String> {
        let mut total = self.before;
        selection.read(&self.root, verified, |cue, data, info| {
            crate::engine::resources::checkpoint()?;
            let _work = crate::engine::perf::workload::span("audio_decode", data.len());
            let music = cue.role == Some(Role::PoolSpa01);
            let bytes = checked_memory(total, &info, music)?;
            // Non-music decodes own temporary mixer frames as well as the
            // finished sample array. The score copies only packed PCM.
            let scratch = bytes
                .saturating_sub(total)
                .saturating_mul(if music { 1 } else { 2 });
            let _charge = crate::engine::resources::allocation(scratch)?;
            if music {
                self.score = Some(Score::new(data, info.pcm, cue.gain)?);
            } else {
                let sound = decode(data, &info, &cue.id)?;
                if let Some(entry) = self.cues.last_mut().filter(|entry| entry.id == cue.id) {
                    entry.variants.push(sound);
                } else {
                    self.cues.push(LoadedCue::new(cue, vec![sound]));
                }
            }
            total = bytes;
            crate::engine::resources::checkpoint()
        })?;
        self.bytes = total.saturating_sub(self.before);
        Ok(())
    }
}

impl NativeAudio {
    pub fn from_prepared(prepared: PreparedLibrary, sdl: &sdl3::Sdl) -> Result<Self, String> {
        let PreparedLibrary {
            asset_root,
            cues,
            loaded_clips,
            decoded_bytes,
        } = prepared;
        let mut timing = crate::engine::perf::loading::StageTimer::new("audio-device");
        let subsystem = sdl.audio().map_err(|error| error.to_string())?;
        let (output_parameters, output_receiver) = command_writer_and_reader();
        let mut manager = AudioManager::<SdlBackend>::new(AudioManagerSettings {
            capacities: Capacities {
                sub_track_capacity: 0,
                send_track_capacity: 0,
                clock_capacity: 0,
                modulator_capacity: 0,
                listener_capacity: 0,
            },
            main_track_builder: MainTrackBuilder::new().sound_capacity(MAX_VOICES),
            internal_buffer_size: 128,
            backend_settings: SdlSettings {
                subsystem,
                output_parameters: output_receiver,
                capture: std::env::var("PLACES_AUDIO_CAPTURE").is_ok_and(|value| value == "1"),
            },
        })?;
        timing.step("SDL-device-and-mixer");
        let counters = Arc::clone(&manager.backend_mut().counters);
        Ok(Self {
            manager,
            asset_root,
            shared_cues: cues.len(),
            level_bytes: 0,
            music: None,
            cues,
            voices: std::iter::repeat_with(|| None).take(MAX_VOICES).collect(),
            pending: vec![None; MAX_VOICES],
            mix: Mix::default(),
            stats: AudioStats {
                enabled: true,
                loaded_clips,
                decoded_bytes,
                ..AudioStats::default()
            },
            counters,
            scene: AcousticScene::default(),
            scene_active: false,
            room: super::acoustics::RoomResponse::default(),
            room_sample: None,
            output_parameters,
            last_output: None,
            acoustic_cursor: 0,
            acoustic_tick: std::time::Instant::now(),
            epoch: 1,
            world_epoch: Arc::new(AtomicU64::new(1)),
            events: std::collections::VecDeque::with_capacity(64),
        })
    }

    pub fn play(&mut self, id: &str, request: PlayRequest) -> bool {
        if !request.cursor_seconds.is_finite()
            || !(0.0_f64..=10_000_000.0_f64).contains(&request.cursor_seconds)
            || !request.replacement_fade.is_finite()
            || !(0.0..=1.0).contains(&request.replacement_fade)
            || request.attenuation.is_some_and(|[near, far]| {
                !near.is_finite() || !far.is_finite() || near < 0.0 || far <= near || far > 1_000.0
            })
            || request
                .direction
                .is_some_and(|axis| !axis.is_finite() || axis.length_squared() < 1.0e-12)
            || !valid_gain(request.gain)
            || request
                .position
                .is_some_and(|position| !valid_position(position))
        {
            return self.reject();
        }
        self.reap();
        let Some((cue_index, cue)) = self.cues.iter().enumerate().find(|(_, cue)| cue.id == id)
        else {
            return self.reject();
        };
        let looping = request.looping.unwrap_or(cue.looping);
        // Distant replicated gestures and mechanisms need no mixer voice.
        if request.perception == super::PerceptionOwner::Presentation
            && request.source.is_none()
            && request.spatial.unwrap_or(cue.spatial)
            && !looping
            && let Some(point) = request.position
        {
            let far = request.attenuation.map_or(cue.max_distance, |[_, far]| far);
            if point.distance_squared(self.mix.listener.position) >= far * far {
                return false;
            }
        }
        if let Some(source) = request.source {
            if request.replacement_fade > 0.0 {
                self.stop_source_with_fade(source, request.replacement_fade);
            } else {
                self.stop_source(source);
            }
        }
        if self
            .voices
            .iter()
            .flatten()
            .count()
            .saturating_add(self.pending.iter().flatten().count())
            >= MAX_VOICES
        {
            return self.reject();
        }
        if self.start(cue_index, request) {
            return true;
        }
        // A source-owned loop must survive replacement while its old voice is
        // asynchronously retiring. Short one-shot overflow is deliberately dropped.
        if looping
            && request.source.is_some()
            && let Some(slot) = self.pending.iter_mut().find(|slot| slot.is_none())
        {
            *slot = Some(PendingPlay { cue_index, request });
            return true;
        }
        self.reject()
    }

    fn start(&mut self, cue_index: usize, request: PlayRequest) -> bool {
        let Some(resource_guard) = ResourceGate::try_acquire(&self.counters.resource_gate) else {
            return false;
        };
        // Stopped voices remain in Kira until the next device callback. Check
        // its real bounded occupancy before creating even small voice controls.
        if self.manager.main_track().num_sounds() >= MAX_VOICES {
            return false;
        }
        let Some(slot) = self.voices.iter_mut().find(|slot| slot.is_none()) else {
            return false;
        };
        let Some(cue) = self.cues.get_mut(cue_index) else {
            return false;
        };
        let Some(data) = cue.variants.get(cue.next_variant) else {
            return false;
        };
        let looping = request.looping.unwrap_or(cue.looping);
        let duration = data.duration().as_secs_f64();
        if duration <= 0.0_f64 || (!looping && request.cursor_seconds >= duration) {
            return false;
        }
        let cursor = if looping {
            request.cursor_seconds.rem_euclid(duration)
        } else {
            request.cursor_seconds
        };
        let (amplitude, pan) = voice_mix(cue, request, self.mix);
        let paused = world_paused(self.mix, request.time_domain);
        let sound = prepare_sound(data, looping, self.mix, amplitude, pan, request.time_domain)
            .start_position(cursor);
        let spatial = request.spatial.unwrap_or(cue.spatial);
        let direction = kernel_direction(self.mix, request.position, spatial);
        let kernel = select_kernel(direction);
        self.stats.hrtf_kernel_queries = self
            .stats
            .hrtf_kernel_queries
            .saturating_add(u64::from(direction.is_some()));
        let path_started = std::time::Instant::now();
        let initial = admission_parameters(
            &kernel,
            spatial && self.mix.settings.spatial_mode == SpatialMode::Headphones,
            spatial,
            path_started,
        );
        let (prepared, parameters) = dsp::spatial(
            sound,
            &initial,
            Some(dsp::WorldEpoch {
                current: Arc::clone(&self.world_epoch),
                voice: self.epoch,
            }),
        );
        match self.manager.play(prepared) {
            Ok(mut handle) => {
                if paused {
                    handle.pause(immediate());
                }
                *slot = Some(Voice {
                    parameters,
                    path: AcousticPath {
                        transmission: initial.transmission,
                        ..AcousticPath::default()
                    },
                    last_parameters: initial,
                    last_direction: direction,
                    dirty_since: spatial.then_some(path_started),
                    cached_position: None,
                    cached_listener: Vec3::splat(f32::INFINITY),
                    revision: 0,
                    handle,
                    source: request.source,
                    position: request.position,
                    direction: request.direction,
                    gain: request.gain * cue.gain,
                    time_domain: request.time_domain,
                    bus: request.bus,
                    spatial: request.spatial.unwrap_or(cue.spatial),
                    min_distance: request
                        .attenuation
                        .map_or(cue.min_distance, |[near, _]| near),
                    max_distance: request.attenuation.map_or(cue.max_distance, |[_, far]| far),
                    paused,
                    cue_index,
                    looping,
                });
                cue.next_variant = cue
                    .next_variant
                    .saturating_add(1)
                    .checked_rem(cue.variants.len())
                    .unwrap_or_default();
                let gain = request.gain * cue.gain;
                let max_distance = request.attenuation.map_or(cue.max_distance, |[_, far]| far);
                drop(resource_guard);
                self.record_play(request, gain, max_distance, looping);
                true
            }
            Err(_capacity_error) => {
                self.stats.errors = self.stats.errors.saturating_add(1);
                false
            }
        }
    }

    fn record_play(&mut self, request: PlayRequest, gain: f32, max_distance: f32, looping: bool) {
        self.stats.played = self.stats.played.saturating_add(1);
        if request.perception == super::PerceptionOwner::Presentation {
            return;
        }
        if self.events.len() == 64 {
            let _oldest = self.events.pop_front();
        }
        self.events.push_back(super::SoundEvent {
            serial: self.stats.played,
            source: request.source.map(|source| source.0),
            position: request
                .position
                .unwrap_or(self.mix.listener.position)
                .to_array(),
            gain,
            max_distance,
            looping,
            perception: request.perception,
        });
    }

    const fn reject(&mut self) -> bool {
        self.stats.dropped = self.stats.dropped.saturating_add(1);
        false
    }

    fn reap(&mut self) {
        for slot in &mut self.voices {
            if slot
                .as_ref()
                .is_some_and(|voice| voice.handle.state() == PlaybackState::Stopped)
            {
                *slot = None;
            }
        }
    }

    pub fn update(
        &mut self,
        listener: Listener,
        paused: bool,
        scale: f32,
        settings: AudioSettings,
    ) {
        if let Some((validated_listener, right)) = normalize_listener(listener) {
            self.mix.listener = validated_listener;
            self.mix.right = right;
        }
        self.mix.paused = paused;
        self.mix.world_scale = sanitize_world_scale(scale);
        self.mix.settings = AudioSettings {
            spatial_mode: settings.spatial_mode,
            master_volume: sanitize_gain(settings.master_volume),
            effects_volume: sanitize_gain(settings.effects_volume),
            ambient_volume: sanitize_gain(settings.ambient_volume),
            prop_sound_volume: sanitize_gain(settings.prop_sound_volume),
            music_volume: sanitize_gain(settings.music_volume),
            muted: settings.muted,
        };
        self.reap();
        self.retry_pending();
        self.update_acoustics();
        for voice in self.voices.iter_mut().flatten() {
            update_voice(voice, self.mix);
        }
    }

    pub fn drain_events(&mut self, consume: &mut impl FnMut(super::SoundEvent)) {
        for event in self.events.drain(..) {
            consume(event);
        }
    }
    pub fn install_scene(&mut self, scene: AcousticScene) -> Result<(), String> {
        // Retire the old world before opening any replacement files. A failed
        // install cannot keep its transport, stale tail or queued cue indices.
        // Initial admission may already have ordinary game cues in flight.
        if self.scene_active {
            self.clear_world();
        }
        let mut clips = self.recordings();
        clips.read(scene.audio, None)?;
        self.install_prepared(scene, clips)
    }

    pub(super) fn recordings(&self) -> Recordings {
        Recordings {
            root: self.asset_root.clone(),
            before: self.stats.decoded_bytes.saturating_add(self.level_bytes),
            bytes: 0,
            cues: Vec::new(),
            score: None,
        }
    }

    pub(super) fn install_prepared(
        &mut self,
        scene: AcousticScene,
        clips: Recordings,
    ) -> Result<(), String> {
        if self.scene_active {
            self.clear_world();
        }
        if clips.root != self.asset_root
            || clips.bytes.saturating_add(self.stats.decoded_bytes) > MAX_DECODED_BYTES
        {
            return Err("Prepared audio does not fit this installed library".into());
        }
        if clips.score.is_some() {
            self.manager.backend_mut().replace_score(clips.score)?;
        }
        self.cues.extend(clips.cues);
        self.level_bytes = clips.bytes;
        self.room = scene.room_at(self.mix.listener.position);
        self.room_sample = Some((self.mix.listener.position, scene.revision));
        self.scene = scene;
        self.scene_active = true;
        for voice in self.voices.iter_mut().flatten() {
            voice.revision = 0;
            self.stats.parameter_updates = self
                .stats
                .parameter_updates
                .saturating_add(u64::from(mark_path_dirty(voice, std::time::Instant::now())));
        }
        self.publish_output();
        Ok(())
    }

    pub fn room_audio_at(&self, position: Vec3) -> (Option<RoomAmbience>, Option<MusicId>) {
        self.scene.room_audio_at(position)
    }

    pub fn set_music(&mut self, music: Option<MusicId>) {
        let selected = music.filter(|_| self.scene.audio.has_music());
        if selected != self.music {
            self.music = selected;
            self.publish_output();
        }
    }
    pub(super) fn reset_dynamic(
        &mut self,
        doors: &crate::engine::door::Doors,
        elevators: &[crate::engine::elevator::Elevator],
    ) {
        self.scene.reset_dynamic(doors, elevators);
    }

    pub fn update_doors(&mut self, doors: &crate::engine::door::Doors) {
        let previous_revision = self.scene.revision;
        self.scene.update_doors(doors);
        self.invalidate_changed_geometry(previous_revision);
    }
    pub fn update_elevators(&mut self, elevators: &[crate::engine::elevator::Elevator]) {
        let previous_revision = self.scene.revision;
        self.scene.update_elevators(elevators);
        self.invalidate_changed_geometry(previous_revision);
    }
    fn invalidate_changed_geometry(&mut self, previous_revision: u64) {
        if previous_revision == self.scene.revision {
            return;
        }
        let changed_at = std::time::Instant::now();
        for voice in self.voices.iter_mut().flatten() {
            self.stats.parameter_updates = self
                .stats
                .parameter_updates
                .saturating_add(u64::from(mark_path_dirty(voice, changed_at)));
        }
    }
    fn update_acoustics(&mut self) {
        let started = std::time::Instant::now();
        let geometry_due = self.acoustic_tick.elapsed() >= Duration::from_millis(20);
        if geometry_due {
            self.acoustic_tick = started;
        }
        let cursor = self.acoustic_cursor;
        // Fixed storage and oldest-first admission keep frequently moved young
        // paths from displacing an older pending doorway/scene invalidation.
        let mut priorities: [Option<(std::time::Instant, usize)>; MAX_VOICES] =
            std::array::from_fn(|offset| {
                let index = cursor.saturating_add(offset) % MAX_VOICES;
                let voice = self.voices.get_mut(index).and_then(Option::as_mut)?;
                let dirty = voice.spatial
                    && (voice.revision != self.scene.revision
                        || voice.cached_position != voice.position
                        || voice
                            .cached_listener
                            .distance_squared(self.mix.listener.position)
                            > 0.0025);
                if dirty {
                    self.stats.parameter_updates = self
                        .stats
                        .parameter_updates
                        .saturating_add(u64::from(mark_path_dirty(voice, started)));
                } else {
                    voice.dirty_since = None;
                }
                voice.dirty_since.map(|since| (since, offset))
            });
        if geometry_due {
            priorities.sort_unstable();
            for (_, offset) in priorities.into_iter().flatten().take(8) {
                let index = cursor.saturating_add(offset) % MAX_VOICES;
                let Some(voice) = self.voices.get_mut(index).and_then(Option::as_mut) else {
                    continue;
                };
                voice.path = voice
                    .position
                    .map_or_else(AcousticPath::default, |position| {
                        self.scene.path(self.mix.listener.position, position)
                    });
                voice.cached_position = voice.position;
                voice.cached_listener = self.mix.listener.position;
                voice.revision = self.scene.revision;
                if let Some(since) = voice.dirty_since.take() {
                    let age =
                        u64::try_from(started.duration_since(since).as_nanos()).unwrap_or(u64::MAX);
                    self.stats.max_path_wait_nanos = self.stats.max_path_wait_nanos.max(age);
                }
                self.stats.acoustic_queries = self.stats.acoustic_queries.saturating_add(1);
                self.stats.acoustic_budget_exhausted = self
                    .stats
                    .acoustic_budget_exhausted
                    .saturating_add(u64::from(voice.path.budget_exhausted));
                self.acoustic_cursor = index.saturating_add(1) % MAX_VOICES;
            }
            for voice in self.voices.iter_mut().flatten() {
                let direction = kernel_direction(self.mix, voice.position, voice.spatial);
                let kernel = if direction == voice.last_direction {
                    voice.last_parameters.kernel
                } else {
                    self.stats.hrtf_kernel_queries = self
                        .stats
                        .hrtf_kernel_queries
                        .saturating_add(u64::from(direction.is_some()));
                    select_kernel(direction)
                };
                let mut parameters = Parameters::new(
                    &kernel,
                    voice.spatial && self.mix.settings.spatial_mode == SpatialMode::Headphones,
                    voice.path,
                );
                parameters.admitted = voice.last_parameters.admitted || voice.revision != 0;
                parameters.valid_until = voice
                    .dirty_since
                    .and_then(|since| since.checked_add(MAX_STALE_PATH_AGE));
                if parameters != voice.last_parameters {
                    voice.parameters.write(parameters);
                    voice.last_parameters = parameters;
                    self.stats.parameter_updates = self.stats.parameter_updates.saturating_add(1);
                }
                voice.last_direction = direction;
            }
            let position = self.mix.listener.position;
            if self.room_sample.is_none_or(|(previous, revision)| {
                revision != self.scene.revision || previous.distance_squared(position) > 0.0025
            }) {
                self.room = self.scene.room_at(position);
                self.room_sample = Some((position, self.scene.revision));
            }
        }
        self.publish_output();
        self.stats.acoustic_update_nanos = self
            .stats
            .acoustic_update_nanos
            .saturating_add(u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX));
        self.stats.acoustic_updates = self.stats.acoustic_updates.saturating_add(1);
    }

    fn publish_output(&mut self) {
        let output = OutputParameters {
            room: self.room,
            gain: output_gain(self.mix),
            music: self.music,
            music_gain: self.mix.settings.music_volume,
            paused: self.mix.paused,
            epoch: self.epoch,
        };
        if self.last_output != Some(output) {
            self.output_parameters.write(output);
            self.last_output = Some(output);
            self.stats.output_control_updates = self.stats.output_control_updates.saturating_add(1);
        }
    }
    pub fn set_source_position(&mut self, source: SourceId, position: Vec3) {
        if !valid_position(position) {
            return;
        }
        for voice in self
            .voices
            .iter_mut()
            .flatten()
            .filter(|voice| voice.source == Some(source))
        {
            if voice.position != Some(position) {
                self.stats.parameter_updates = self
                    .stats
                    .parameter_updates
                    .saturating_add(u64::from(mark_path_dirty(voice, std::time::Instant::now())));
            }
            voice.position = Some(position);
            update_voice(voice, self.mix);
        }
        for pending in self
            .pending
            .iter_mut()
            .flatten()
            .filter(|pending| pending.request.source == Some(source))
        {
            pending.request.position = Some(position);
        }
    }

    pub fn set_source_gain(&mut self, source: SourceId, gain: f32) {
        if !valid_gain(gain) {
            return;
        }
        for voice in self
            .voices
            .iter_mut()
            .flatten()
            .filter(|voice| voice.source == Some(source))
        {
            if let Some(cue) = self.cues.get(voice.cue_index) {
                voice.gain = gain * cue.gain;
                update_voice(voice, self.mix);
            }
        }
        for pending in self
            .pending
            .iter_mut()
            .flatten()
            .filter(|play| play.request.source == Some(source))
        {
            pending.request.gain = gain;
        }
    }

    pub fn set_source_direction(&mut self, source: SourceId, direction: Vec3) {
        let Some(unit_axis) = direction.try_normalize().filter(|value| value.is_finite()) else {
            return;
        };
        for voice in self
            .voices
            .iter_mut()
            .flatten()
            .filter(|v| v.source == Some(source))
        {
            voice.direction = Some(unit_axis);
            update_voice(voice, self.mix);
        }
        for play in self
            .pending
            .iter_mut()
            .flatten()
            .filter(|p| p.request.source == Some(source))
        {
            play.request.direction = Some(unit_axis);
        }
    }

    pub fn source_playing(&self, source: SourceId, cue: &str) -> bool {
        self.voices.iter().flatten().any(|voice| {
            voice.source == Some(source)
                && voice.handle.state() != PlaybackState::Stopped
                && self
                    .cues
                    .get(voice.cue_index)
                    .is_some_and(|entry| entry.id == cue)
        }) || self.pending.iter().flatten().any(|pending| {
            pending.request.source == Some(source)
                && self
                    .cues
                    .get(pending.cue_index)
                    .is_some_and(|entry| entry.id == cue)
        })
    }

    pub fn stop_source(&mut self, source: SourceId) {
        self.stop_source_fade(source, None);
    }

    pub fn stop_source_with_fade(&mut self, source: SourceId, seconds: f32) {
        if seconds.is_finite() && (0.0..=1.0).contains(&seconds) {
            self.stop_source_fade(source, Some(Duration::from_secs_f32(seconds)));
        }
    }

    fn stop_source_fade(&mut self, source: SourceId, fade: Option<Duration>) {
        for pending in &mut self.pending {
            if pending
                .as_ref()
                .is_some_and(|play| play.request.source == Some(source))
            {
                *pending = None;
            }
        }
        for slot in &mut self.voices {
            if slot
                .as_ref()
                .is_some_and(|voice| voice.source == Some(source))
            {
                if let Some(voice) = slot {
                    let tween = if voice.last_parameters.admitted {
                        fade.map_or_else(
                            || retirement_tween(voice.looping, true),
                            |duration| Tween {
                                duration,
                                ..short_tween()
                            },
                        )
                    } else {
                        immediate()
                    };
                    voice.handle.stop(tween);
                }
                *slot = None;
            }
        }
    }

    pub fn update_source_positions(&mut self, resolve: &mut impl FnMut(SourceId) -> Option<Vec3>) {
        for slot in &mut self.voices {
            let Some(voice) = slot else {
                continue;
            };
            let Some(source) = voice.source else {
                continue;
            };
            if let Some(position) = resolve(source).filter(|position| valid_position(*position)) {
                if voice.position != Some(position) {
                    self.stats.parameter_updates =
                        self.stats
                            .parameter_updates
                            .saturating_add(u64::from(mark_path_dirty(
                                voice,
                                std::time::Instant::now(),
                            )));
                }
                voice.position = Some(position);
                update_voice(voice, self.mix);
            } else {
                voice.handle.stop(immediate());
                *slot = None;
            }
        }
        for slot in &mut self.pending {
            let Some(pending) = slot else {
                continue;
            };
            let Some(source) = pending.request.source else {
                continue;
            };
            if let Some(position) = resolve(source).filter(|point| valid_position(*point)) {
                pending.request.position = Some(position);
            } else {
                *slot = None;
            }
        }
    }

    pub fn clear_world(&mut self) {
        let score = self.scene.audio.has_music();
        self.scene = AcousticScene::default();
        self.scene_active = false;
        self.restart_world_playback();
        self.cues.truncate(self.shared_cues);
        self.level_bytes = 0;
        if score && let Err(error) = self.manager.backend_mut().replace_score(None) {
            self.stats.errors = self.stats.errors.saturating_add(1);
            crate::engine::logging::warn_once("audio-retire", format!("[audio] {error}"));
        }
    }

    pub(super) fn restart_world_playback(&mut self) {
        let _work = crate::engine::perf::workload::span("playback_reset", 1);
        self.epoch = self.epoch.wrapping_add(1);
        self.world_epoch.store(self.epoch, Ordering::Release);
        self.music = None;
        self.room = super::acoustics::RoomResponse::default();
        self.room_sample = None;
        self.events.clear();
        self.pending.fill(None);
        for slot in &mut self.voices {
            if let Some(voice) = slot {
                voice.handle.stop(immediate());
            }
            *slot = None;
        }
        self.publish_output();
    }

    fn retry_pending(&mut self) {
        for index in 0..self.pending.len() {
            let Some(request) = self.pending.get_mut(index).and_then(Option::take) else {
                continue;
            };
            if !self.start(request.cue_index, request.request)
                && let Some(slot) = self.pending.get_mut(index)
            {
                *slot = Some(request);
            }
        }
    }

    pub fn stats(&self) -> AudioStats {
        AudioStats {
            loaded_clips: self
                .stats
                .loaded_clips
                .saturating_add(
                    self.cues
                        .iter()
                        .skip(self.shared_cues)
                        .map(|cue| cue.variants.len())
                        .sum(),
                )
                .saturating_add(usize::from(self.scene.audio.has_music())),
            decoded_bytes: self.stats.decoded_bytes.saturating_add(self.level_bytes),
            stale_paths: self
                .voices
                .iter()
                .flatten()
                .filter(|voice| voice.dirty_since.is_some())
                .count(),
            oldest_stale_path_nanos: self
                .voices
                .iter()
                .flatten()
                .filter_map(|voice| voice.dirty_since)
                .map(|since| u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX))
                .max()
                .unwrap_or_default(),
            acoustic_surfaces: self.scene.counts()[0],
            acoustic_nodes: self.scene.counts()[1],
            active_voices: self
                .voices
                .iter()
                .flatten()
                .filter(|voice| voice.handle.state() != PlaybackState::Stopped)
                .count(),
            pending_voices: self.pending.iter().flatten().count(),
            errors: self
                .stats
                .errors
                .saturating_add(self.counters.errors.load(Ordering::Relaxed)),
            output_frames: self.counters.frames.load(Ordering::Relaxed),
            callback_wall_nanos: self.counters.callback_wall_nanos.load(Ordering::Relaxed),
            callback_calls: self.counters.callback_calls.load(Ordering::Relaxed),
            callback_max_nanos: self.counters.callback_max_nanos.load(Ordering::Relaxed),
            admission_wall_nanos: self.counters.admission_wall_nanos.load(Ordering::Relaxed),
            renderer_wall_nanos: self.counters.renderer_wall_nanos.load(Ordering::Relaxed),
            room_wall_nanos: self.counters.room_wall_nanos.load(Ordering::Relaxed),
            submission_wall_nanos: self.counters.submission_wall_nanos.load(Ordering::Relaxed),
            callback_histogram: std::array::from_fn(|index| {
                self.counters
                    .callback_histogram
                    .get(index)
                    .map_or(0, |counter| counter.load(Ordering::Relaxed))
            }),
            world_epoch: self.epoch,
            output_epoch: self.counters.delivered_epoch.load(Ordering::Relaxed),
            mix_wall_nanos: self.counters.mix_wall_nanos.load(Ordering::Relaxed),
            mix_blocks: self.counters.mix_blocks.load(Ordering::Relaxed),
            mix_max_nanos: self.counters.mix_max_nanos.load(Ordering::Relaxed),
            peak_amplitude: f32::from_bits(self.counters.peak.load(Ordering::Relaxed)),
            capture_dropped: self.counters.capture_dropped.load(Ordering::Relaxed),
            ..self.stats
        }
    }

    pub fn voice_snapshot(&self) -> Vec<AudioVoiceSnapshot> {
        let mut snapshots = Vec::with_capacity(MAX_VOICES);
        for voice in self
            .voices
            .iter()
            .flatten()
            .filter(|voice| voice.handle.state() != PlaybackState::Stopped)
        {
            if let Some(cue) = self.cues.get(voice.cue_index) {
                let (gain, pan) = spatial_mix(
                    self.mix,
                    voice.position,
                    voice.spatial,
                    voice.min_distance,
                    voice.max_distance,
                    voice.gain * directional_gain(self.mix, voice.position, voice.direction),
                    voice.bus,
                );
                snapshots.push(AudioVoiceSnapshot {
                    cue: cue.id.clone(),
                    bus: voice.bus,
                    source: voice.source.map(|source| source.0),
                    position: voice.position.as_ref().map(Vec3::to_array),
                    direction: voice.direction.as_ref().map(Vec3::to_array),
                    spatial: voice.spatial,
                    gain: if world_paused(self.mix, voice.time_domain) {
                        0.0
                    } else {
                        gain * output_gain(self.mix)
                    },
                    pan,
                    playback_rate: playback_rate(self.mix, voice.time_domain),
                    cursor_seconds: voice.handle.position(),
                    looping: voice.looping,
                    time_domain: voice.time_domain,
                    paused: world_paused(self.mix, voice.time_domain),
                    pending: false,
                    acoustic_path: voice.path,
                });
            }
        }
        for play in self.pending.iter().flatten() {
            if let Some(cue) = self.cues.get(play.cue_index) {
                let request = play.request;
                let (gain, pan) = spatial_mix(
                    self.mix,
                    request.position,
                    request.spatial.unwrap_or(cue.spatial),
                    request
                        .attenuation
                        .map_or(cue.min_distance, |[near, _]| near),
                    request.attenuation.map_or(cue.max_distance, |[_, far]| far),
                    request_mix_gain(self.mix, request, cue.gain),
                    request.bus,
                );
                snapshots.push(AudioVoiceSnapshot {
                    cue: cue.id.clone(),
                    bus: request.bus,
                    source: request.source.map(|source| source.0),
                    position: request.position.as_ref().map(Vec3::to_array),
                    direction: request.direction.as_ref().map(Vec3::to_array),
                    spatial: request.spatial.unwrap_or(cue.spatial),
                    gain: if world_paused(self.mix, request.time_domain) {
                        0.0
                    } else {
                        gain * output_gain(self.mix)
                    },
                    pan,
                    playback_rate: playback_rate(self.mix, request.time_domain),
                    cursor_seconds: request.cursor_seconds,
                    looping: request.looping.unwrap_or(cue.looping),
                    time_domain: request.time_domain,
                    paused: world_paused(self.mix, request.time_domain),
                    pending: true,
                    acoustic_path: AcousticPath::default(),
                });
            }
        }
        snapshots
    }

    pub fn drain_capture(&mut self, output: &mut [[f32; 2]]) -> usize {
        let Some(capture) = &mut self.manager.backend_mut().capture else {
            return 0;
        };
        let mut written = 0_usize;
        for slot in output {
            let Ok(frame) = capture.pop() else {
                break;
            };
            *slot = frame;
            written = written.saturating_add(1);
        }
        written
    }
}

fn voice_mix(cue: &LoadedCue, request: PlayRequest, mix: Mix) -> (f32, f32) {
    spatial_mix(
        mix,
        request.position,
        request.spatial.unwrap_or(cue.spatial),
        request
            .attenuation
            .map_or(cue.min_distance, |[near, _]| near),
        request.attenuation.map_or(cue.max_distance, |[_, far]| far),
        request_mix_gain(mix, request, cue.gain),
        request.bus,
    )
}

fn prepare_sound(
    data: &StaticSoundData,
    looping: bool,
    mix: Mix,
    amplitude: f32,
    pan: f32,
    domain: TimeDomain,
) -> StaticSoundData {
    let mut sound = data.clone();
    if looping {
        sound = sound.loop_region(..).fade_in_tween(short_tween());
    }
    sound = sound
        .panning(pan)
        .playback_rate(playback_rate(mix, domain))
        .volume(decibels(amplitude));
    if mix.settings.spatial_mode == SpatialMode::Headphones {
        sound = sound.panning(0.0);
    }
    sound
}

fn admission_parameters(
    kernel: &super::hrtf::Kernel,
    binaural: bool,
    spatial: bool,
    started: std::time::Instant,
) -> Parameters {
    let mut initial = Parameters::new(kernel, binaural, AcousticPath::default());
    initial.admitted = !spatial;
    initial.transmission = if spatial { 0.0 } else { 1.0 };
    initial.valid_until = spatial
        .then(|| started.checked_add(MAX_STALE_PATH_AGE))
        .flatten();
    initial
}

fn mark_path_dirty(voice: &mut Voice, now: std::time::Instant) -> bool {
    if !voice.spatial {
        return false;
    }
    let since = *voice.dirty_since.get_or_insert(now);
    let deadline = since.checked_add(MAX_STALE_PATH_AGE);
    if voice.last_parameters.valid_until == deadline {
        return false;
    }
    voice.last_parameters.valid_until = deadline;
    voice.parameters.write(voice.last_parameters);
    true
}

fn update_voice(voice: &mut Voice, mix: Mix) {
    let paused = world_paused(mix, voice.time_domain);
    let (amplitude, pan) = spatial_mix(
        mix,
        voice.position,
        voice.spatial,
        voice.min_distance,
        voice.max_distance,
        voice.gain * directional_gain(mix, voice.position, voice.direction),
        voice.bus,
    );
    voice.handle.set_volume(
        decibels(if paused { 0.0 } else { amplitude }),
        short_tween(),
    );
    voice.handle.set_panning(
        if voice.spatial && mix.settings.spatial_mode == SpatialMode::Headphones {
            0.0
        } else {
            pan
        },
        short_tween(),
    );
    voice
        .handle
        .set_playback_rate(playback_rate(mix, voice.time_domain), short_tween());
    // Kira's pause/resume writers are separate latest-value slots. Reconcile
    // with the acknowledged state so a rapid pause/resume/pause cannot leave
    // a stale resume active after the application has requested pause again.
    if paused {
        voice.handle.pause(immediate());
    } else if voice.paused
        || matches!(
            voice.handle.state(),
            PlaybackState::Paused | PlaybackState::Pausing | PlaybackState::WaitingToResume
        )
    {
        voice.handle.resume(immediate());
    }
    voice.paused = paused;
}

const fn output_gain(mix: Mix) -> f32 {
    if mix.settings.muted || mix.paused {
        0.0
    } else {
        mix.settings.master_volume
    }
}
fn kernel_direction(mix: Mix, position: Option<Vec3>, spatial: bool) -> Option<Vec3> {
    if !spatial || mix.settings.spatial_mode == SpatialMode::Speakers {
        return None;
    }
    let direction = position
        .map(|point| {
            Vec3::new(
                point.x - mix.listener.position.x,
                point.y - mix.listener.position.y,
                point.z - mix.listener.position.z,
            )
        })
        .and_then(Vec3::try_normalize)
        .unwrap_or(mix.listener.forward);
    Some(Vec3::new(
        direction.dot(mix.right),
        direction.dot(mix.listener.up),
        direction.dot(mix.listener.forward),
    ))
}
fn select_kernel(direction: Option<Vec3>) -> hrtf::Kernel {
    direction.map_or([kira::Frame::ZERO; hrtf::TAPS], hrtf::kernel)
}
fn world_paused(mix: Mix, domain: TimeDomain) -> bool {
    mix.paused || (domain == TimeDomain::World && mix.world_scale <= 0.0)
}
fn playback_rate(mix: Mix, domain: TimeDomain) -> f64 {
    match domain {
        TimeDomain::World => f64::from(mix.world_scale),
        TimeDomain::Real => 1.0,
    }
}
const fn sanitize_gain(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
const fn sanitize_world_scale(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 4.0)
    } else {
        0.0
    }
}
fn normalize_listener(listener: Listener) -> Option<(Listener, Vec3)> {
    if !valid_position(listener.position)
        || !listener.forward.is_finite()
        || !listener.up.is_finite()
    {
        return None;
    }
    let forward = listener.forward.try_normalize()?;
    let up = listener.up.try_normalize()?;
    let right = forward.cross(up).try_normalize()?;
    Some((
        Listener {
            position: listener.position,
            forward,
            up: right.cross(forward),
        },
        right,
    ))
}
fn valid_position(position: Vec3) -> bool {
    position.is_finite() && position.abs().max_element() <= 1_000_000.0
}
fn decibels(amplitude: f32) -> Decibels {
    if amplitude <= 0.0 {
        Decibels::SILENCE
    } else {
        Decibels(20.0 * amplitude.log10())
    }
}
// An unadmitted source has no audible signal or advancing playback clock.
// Its retirement must not wait for a fade that its held cursor cannot advance.
fn retirement_tween(looping: bool, admitted: bool) -> Tween {
    if looping && admitted {
        short_tween()
    } else {
        immediate()
    }
}

fn immediate() -> Tween {
    Tween {
        duration: Duration::ZERO,
        ..Tween::default()
    }
}
fn short_tween() -> Tween {
    Tween {
        duration: Duration::from_millis(12),
        ..Tween::default()
    }
}

fn request_mix_gain(mix: Mix, request: PlayRequest, cue_gain: f32) -> f32 {
    request.gain * cue_gain * directional_gain(mix, request.position, request.direction)
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite metre-space vector subtraction has no checked-vector alternative; no integer arithmetic occurs here."
)]
fn directional_gain(mix: Mix, position: Option<Vec3>, axis: Option<Vec3>) -> f32 {
    let Some(forward) = axis.and_then(Vec3::try_normalize) else {
        return 1.0;
    };
    let Some(toward_listener) =
        position.and_then(|point| (mix.listener.position - point).try_normalize())
    else {
        return 1.0;
    };
    let facing = toward_listener.dot(forward).max(0.0);
    0.75_f32.mul_add(facing * facing, 0.25)
}

fn spatial_mix(
    mix: Mix,
    position: Option<Vec3>,
    spatial: bool,
    near: f32,
    far: f32,
    gain: f32,
    bus: AudioBus,
) -> (f32, f32) {
    let bus_gain = match bus {
        AudioBus::Effects => mix.settings.effects_volume,
        AudioBus::Ambient => mix.settings.ambient_volume,
        AudioBus::Prop => mix.settings.prop_sound_volume,
    };
    // Master and mute are applied once, after the world return and dry score.
    let mut amplitude = gain * bus_gain;
    let mut pan = 0.0_f32;
    if spatial && let Some(emitter_position) = position {
        // glam component subtraction is finite bounded floating point math.
        #[expect(
            clippy::arithmetic_side_effects,
            reason = "validated world positions use finite bounded floating point components, so vector subtraction cannot overflow integers or panic"
        )]
        let offset = emitter_position - mix.listener.position;
        let distance = offset.length();
        if distance > near {
            let fade = ((far - distance) / (far - near)).clamp(0.0, 1.0);
            amplitude *= fade * fade;
        }
        if let Some(direction) = offset.try_normalize() {
            pan = direction.dot(mix.right).clamp(-1.0, 1.0);
        }
    }
    (amplitude, pan)
}

fn load_clips(
    asset_root: &Path,
    catalog: &AudioCatalog,
    cancelled: &impl Fn() -> bool,
) -> Result<(Vec<LoadedCue>, usize, usize), String> {
    let root = catalog::audio_root(asset_root)?;
    let mut cache: Vec<(PathBuf, StaticSoundData, u16)> = Vec::new();
    let mut decoded_bytes = 0_usize;
    let mut cues = Vec::with_capacity(catalog.cues.len());
    for cue in catalog.cues.iter().filter(|cue| cue.role.is_none()) {
        let mut variants = Vec::with_capacity(cue.files.len());
        for file in &cue.files {
            if cancelled() {
                return Err("Audio preparation cancelled".into());
            }
            let path = catalog::confined(&root, file)?;
            if let Some((_, data, channels)) = cache.iter().find(|(cached, _, _)| *cached == path) {
                if cue.spatial && *channels != 1 {
                    return Err(format!("spatial audio requires a mono WAV: {file}"));
                }
                variants.push(data.clone());
                continue;
            }
            let limit = usize::try_from(MAX_AUDIO_FILE_BYTES).unwrap_or(usize::MAX);
            let bytes = crate::engine::assets::read_live_asset_bytes(&path, limit)
                .map_err(|error| format!("{file}: {error}"))?;
            let info = wav_info(&bytes, cue.spatial)?;
            decoded_bytes = checked_memory(decoded_bytes, &info, false)?;
            let data = decode(&bytes, &info, file)?;
            variants.push(data.clone());
            cache.push((path, data, info.channels));
        }
        cues.push(LoadedCue::new(cue, variants));
    }
    if cancelled() {
        return Err("Audio preparation cancelled".into());
    }
    Ok((cues, cache.len(), decoded_bytes))
}

fn checked_memory(previous: usize, info: &WavInfo, music: bool) -> Result<usize, String> {
    let stride = if music {
        size_of::<[i16; 2]>()
    } else {
        size_of::<kira::Frame>()
    };
    let total = previous.saturating_add(info.frames.saturating_mul(stride));
    if total > MAX_DECODED_BYTES {
        return Err(format!(
            "audio library exceeds the {MAX_DECODED_BYTES}-byte decoded budget"
        ));
    }
    Ok(total)
}

fn decode(bytes: &[u8], info: &WavInfo, file: &str) -> Result<StaticSoundData, String> {
    let data = StaticSoundData::from_cursor(Cursor::new(bytes))
        .map_err(|error| format!("{file}: {error}"))?;
    if data.frames.len() != info.frames
        || data.sample_rate != info.sample_rate
        || data
            .frames
            .iter()
            .any(|frame| !frame.left.is_finite() || !frame.right.is_finite())
    {
        return Err(format!(
            "decoded WAV does not match validated header: {file}"
        ));
    }
    Ok(data)
}

// Explicit process-only diagnostic selection leaves the system default and the
// ordinary logical-default/hotplug policy unchanged when the variable is absent.
fn select_output_device(
    subsystem: &sdl3::AudioSubsystem,
) -> Result<audio::SDL_AudioDeviceID, String> {
    let name = match std::env::var("PLACES_AUDIO_DEVICE") {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return Ok(audio::SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK),
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err("audio output name must be UTF-8".into());
        }
    };
    if name.is_empty() || name.len() > 256 {
        return Err("audio output name must contain 1..256 bytes".into());
    }
    subsystem
        .audio_playback_device_ids()
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|device| device.name().is_ok_and(|candidate| candidate == name))
        .map_or_else(
            || Err(format!("requested audio output unavailable: {name}")),
            |device| Ok(device.id()),
        )
}
