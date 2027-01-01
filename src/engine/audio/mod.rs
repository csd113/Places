//! Bounded preloaded game audio, independent of level and player ownership.
//!
//! Native playback uses Kira's maintained mixer on the existing SDL3 platform.
//! WAV files are validated and decoded once at loading time. Playback only
//! shares their samples and creates small bounded voice controls. Spatial audio
//! retains stereo distance/panning plus optional measured HRTF, cached solid/door
//! occlusion and material/room response. Browser builds deliberately remain silent.

pub mod acoustics;
mod catalog;
#[cfg(not(target_arch = "wasm32"))]
mod dsp;
#[cfg(not(target_arch = "wasm32"))]
mod hrtf;
mod installed;
#[cfg(not(target_arch = "wasm32"))]
mod native;
mod wav;

use std::path::Path;

use glam::Vec3;
use serde::{Deserialize, Serialize};

pub use catalog::AudioCatalog;
pub(crate) const MAX_AUDIO_FILE_BYTES: u64 = 32 * 1024 * 1024;
use crate::engine::level::{MusicId, RoomAmbience};
pub use installed::LevelAudio;

std::thread_local! { static REALTIME_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
/// True only inside Places' native audio callback, for explicit allocator diagnostics.
#[must_use]
pub fn realtime_active() -> bool {
    REALTIME_ACTIVE.with(std::cell::Cell::get)
}
#[cfg(not(target_arch = "wasm32"))]
struct RealtimeGuard;
#[cfg(not(target_arch = "wasm32"))]
impl RealtimeGuard {
    fn enter() -> Self {
        REALTIME_ACTIVE.with(|flag| flag.set(true));
        Self
    }
}
#[cfg(not(target_arch = "wasm32"))]
impl Drop for RealtimeGuard {
    fn drop(&mut self) {
        REALTIME_ACTIVE.with(|flag| flag.set(false));
    }
}

/// Maximum simultaneously live mixer voices, including loops.
pub const MAX_VOICES: usize = 64;
/// Combined retained sample budget, including level-selected cues and PCM music.
pub const MAX_DECODED_BYTES: usize = 128 * 1024 * 1024;

/// Which simulation clock controls a sound's speed and pitch.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TimeDomain {
    /// Follows world simulation speed and pauses when that speed reaches zero.
    #[default]
    World,
    /// Retains normal speed at zero world time; application pause still stops it.
    Real,
}

/// Independently adjustable volume category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioBus {
    /// Player actions, doors and other uncategorized effects.
    #[default]
    Effects,
    /// Continuous environmental beds and regional ambience.
    Ambient,
    /// Audio emitted by props, independent of looping or spatialization.
    Prop,
}

/// Application-owned stable identity for a looping or moving source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceId(pub u64);

/// Which system publishes this playback's gameplay perception event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum PerceptionOwner {
    /// Ordinary sounds are observed when the backend accepts playback.
    #[default]
    Playback,
    /// Gameplay has already published the semantic event, even if playback fails.
    Gameplay { event: u64 },
    /// Pure presentation has no gameplay stimulus or event queue slot.
    Presentation,
}

/// One preloaded cue playback request. No paths are accepted at playback time.
#[derive(Clone, Copy, Debug)]
pub struct PlayRequest {
    /// Optional source identity for replacement, movement and explicit stop.
    pub source: Option<SourceId>,
    /// World metres; absent means listener-centred playback.
    pub position: Option<Vec3>,
    /// Optional actual emitter forward axis. None preserves omnidirectional cues.
    pub direction: Option<Vec3>,
    /// Override the cue's positional/ambient mode for a standalone emitter.
    pub spatial: Option<bool>,
    /// Explicit loop override; absent uses the catalog's authored default.
    pub looping: Option<bool>,
    /// Finite linear amplitude in `0..=1`.
    pub gain: f32,
    /// Optional per-emitter near/far attenuation distances in metres.
    pub attenuation: Option<[f32; 2]>,
    /// Playback clock policy.
    pub time_domain: TimeDomain,
    /// Volume category.
    pub bus: AudioBus,
    /// Explicit provenance; prevents a semantic event acquiring a backend echo.
    pub perception: PerceptionOwner,
    /// Resume position in the source waveform, in simulation seconds.
    pub cursor_seconds: f64,
    /// Retire a replaced source with a bounded fade. Zero retains existing policy.
    pub replacement_fade: f32,
}

impl Default for PlayRequest {
    fn default() -> Self {
        Self {
            source: None,
            position: None,
            direction: None,
            spatial: None,
            looping: None,
            gain: 1.0,
            attenuation: None,
            time_domain: TimeDomain::World,
            bus: AudioBus::Effects,
            perception: PerceptionOwner::Playback,
            cursor_seconds: 0.0,
            replacement_fade: 0.0,
        }
    }
}

/// Listener transform in the same world metres as emitter positions.
#[derive(Clone, Copy, Debug)]
pub struct Listener {
    /// Ear/eye position.
    pub position: Vec3,
    /// Forward direction; normalized after validation.
    pub forward: Vec3,
    /// Up direction; forward and up must not be parallel.
    pub up: Vec3,
}

impl Default for Listener {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            forward: Vec3::NEG_Z,
            up: Vec3::Y,
        }
    }
}

/// Speaker fallback or measured headphone binaural rendering.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SpatialMode {
    Headphones,
    #[default]
    #[serde(other)]
    Speakers,
}
impl SpatialMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Speakers => "Stereo speakers",
            Self::Headphones => "Headphones (HRTF)",
        }
    }
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Speakers => Self::Headphones,
            Self::Headphones => Self::Speakers,
        }
    }
}

/// Application settings, applied immediately to active and future voices.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioSettings {
    /// Explicit listening mode; independent of graphics presets.
    pub spatial_mode: SpatialMode,
    /// Master linear amplitude in `0..=1`.
    pub master_volume: f32,
    /// Effects category linear amplitude in `0..=1`.
    pub effects_volume: f32,
    /// Ambience category linear amplitude in `0..=1`.
    pub ambient_volume: f32,
    /// Prop sound category linear amplitude in `0..=1`.
    pub prop_sound_volume: f32,
    /// Dry room music level in `0..=1`, independent of environmental beds.
    pub music_volume: f32,
    /// Silences output while preserving voice positions and loop ownership.
    pub muted: bool,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            spatial_mode: SpatialMode::default(),
            master_volume: 0.8,
            effects_volume: 1.0,
            ambient_volume: 0.6,
            prop_sound_volume: 1.0,
            music_volume: 0.5,
            muted: false,
        }
    }
}

/// Bounded diagnostic counters; obtaining a snapshot never touches a device.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct AudioStats {
    /// Actual selections, excluding exact cached local directions and speakers.
    pub hrtf_kernel_queries: u64,
    pub parameter_updates: u64,
    pub output_control_updates: u64,
    /// Wall-clock dirty-path observations, never a promised latency bound.
    pub stale_paths: usize,
    pub oldest_stale_path_nanos: u64,
    pub max_path_wait_nanos: u64,
    pub acoustic_queries: u64,
    pub acoustic_budget_exhausted: u64,
    pub acoustic_surfaces: usize,
    pub acoustic_nodes: usize,
    pub parameter_queue_full: u64,
    pub acoustic_update_nanos: u64,
    pub acoustic_updates: u64,
    /// Whether a native output stream was initialized successfully.
    pub enabled: bool,
    /// Number of decoded files shared by every voice.
    pub loaded_clips: usize,
    /// Retained stereo float cues and packed PCM16 score bytes.
    pub decoded_bytes: usize,
    /// Active controls, including paused voices.
    pub active_voices: usize,
    /// Loop starts waiting for stopped mixer slots to retire.
    pub pending_voices: usize,
    /// Accepted playback requests since initialization.
    pub played: u64,
    /// Rejected invalid, unknown or over-capacity requests.
    pub dropped: u64,
    /// Loading, device or callback failures.
    pub errors: u64,
    /// Stereo frames actually mixed by the device callback.
    pub output_frames: u64,
    /// Current main-thread world generation.
    pub world_epoch: u64,
    /// Latest room epoch actually consumed by the device callback.
    pub output_epoch: u64,
    /// Opt-in whole callback boundary: controls/admission, render, room, tap and SDL copy.
    /// Excludes SDL/driver work outside this function; observations are not deadlines.
    pub callback_wall_nanos: u64,
    pub callback_calls: u64,
    pub callback_max_nanos: u64,
    pub admission_wall_nanos: u64,
    pub renderer_wall_nanos: u64,
    pub room_wall_nanos: u64,
    pub submission_wall_nanos: u64,
    /// Noncumulative counts at <=0.25/0.5/1/2/4/8/16 ms and >16 ms.
    pub callback_histogram: [u64; 8],
    /// Opt-in native benchmark: wall nanoseconds inside mixer process calls.
    pub mix_wall_nanos: u64,
    /// Number of timed mixer blocks, excluding SDL submission and PCM capture.
    pub mix_blocks: u64,
    /// Largest timed mixer block. Scheduler preemption can affect this value.
    pub mix_max_nanos: u64,
    /// Largest absolute mixed sample since initialization, before SDL conversion.
    pub peak_amplitude: f32,
    /// Developer tap frames discarded when its fixed queue was full.
    pub capture_dropped: u64,
}

/// Explicit developer snapshot of one active or queued voice. Constructing
/// snapshots allocates only when the caller requests this diagnostic.
#[derive(Clone, Debug, Serialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "diagnostics record independent spatial, loop, pause and queue facts rather than one state machine"
)]
pub struct AudioVoiceSnapshot {
    /// Logical cue ID.
    pub cue: String,
    /// Mix category of this playback, not a property of the sample.
    pub bus: AudioBus,
    /// Application source identity.
    pub source: Option<u64>,
    /// Current world position, or listener-centred playback.
    pub position: Option<[f32; 3]>,
    pub direction: Option<[f32; 3]>,
    /// Actual positional/ambient mixer mode, including authored overrides.
    pub spatial: bool,
    /// Linear target amplitude after distance, categories, mute and pause.
    pub gain: f32,
    /// Stereo balance in `-1..=1`.
    pub pan: f32,
    /// Speed/pitch multiplier.
    pub playback_rate: f64,
    /// Current waveform cursor, or requested cursor while pending admission.
    pub cursor_seconds: f64,
    /// Whether playback repeats the complete sample.
    pub looping: bool,
    /// Clock policy.
    pub time_domain: TimeDomain,
    /// Whether application pause or this sound's clock currently pauses it.
    pub paused: bool,
    /// Whether the start is queued behind stopped mixer voices.
    pub pending: bool,
    pub acoustic_path: acoustics::AcousticPath,
}

/// A bounded game-thread observation of a successfully started cue.
/// The following shared-perception task can consume these without owning audio.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct SoundEvent {
    pub serial: u64,
    pub source: Option<u64>,
    pub position: [f32; 3],
    pub gain: f32,
    pub max_distance: f32,
    pub looping: bool,
    pub perception: PerceptionOwner,
}

/// Device-free library ownership, transferable to the existing preparation worker.
pub struct PreparedAudio {
    #[cfg(not(target_arch = "wasm32"))]
    native: Option<native::PreparedLibrary>,
}

/// A single visit's selected recordings. This moves to the loader and back,
/// never carrying a mixer, callback, playback cursor or SDL handle.
pub(crate) struct RecordingPlan {
    selection: Option<LevelAudio>,
    #[cfg(not(target_arch = "wasm32"))]
    native: Option<native::Recordings>,
}

impl RecordingPlan {
    pub(crate) fn matches(&self, scene: &acoustics::AcousticScene) -> bool {
        self.selection == Some(scene.audio)
    }

    pub(in crate::engine) fn prepare(
        &mut self,
        selection: LevelAudio,
        root: &Path,
        verified: &crate::engine::package::dependencies::VerifiedInputs,
    ) -> Result<(), String> {
        if self.selection.is_some() {
            return Err("Duplicate level audio preparation".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(clips) = self.native.as_mut() {
            clips.read(selection, Some(verified))?;
            self.selection = Some(selection);
            return Ok(());
        }
        // A silent output still requires full provenance and sample checks.
        selection.read(root, Some(verified), |_, _, _| Ok(()))?;
        self.selection = Some(selection);
        Ok(())
    }
}

/// Reusable audio owner. Dropping it closes the stream before decoded data.
pub struct AudioSystem {
    #[cfg(not(target_arch = "wasm32"))]
    native: Option<Box<native::NativeAudio>>,
    fallback_stats: AudioStats,
}

impl AudioSystem {
    /// Validates/decodes the bounded shared library without SDL or a device.
    /// Cancellation is checked between files; dropping the result releases its samples.
    /// # Errors
    /// Returns invalid content, I/O or cooperative cancellation errors.
    pub fn prepare(
        asset_root: &Path,
        cancelled: impl Fn() -> bool,
    ) -> Result<PreparedAudio, String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let native = if std::env::var("PLACES_AUDIO_DISABLE").as_deref() == Ok("1") {
                None
            } else {
                Some(native::PreparedLibrary::load(asset_root, &cancelled)?)
            };
            Ok(PreparedAudio { native })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (asset_root, cancelled);
            Ok(PreparedAudio {})
        }
    }

    /// Initializes SDL playback on the device-owning thread from prepared data.
    /// Device/library failure produces the existing graceful silent fallback.
    #[must_use]
    pub fn from_prepared(prepared: Result<PreparedAudio, String>, sdl: &sdl3::Sdl) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let result = prepared.and_then(|library| {
                library
                    .native
                    .map(|data| native::NativeAudio::from_prepared(data, sdl))
                    .transpose()
            });
            match result {
                Ok(native) => Self {
                    native: native.map(Box::new),
                    fallback_stats: AudioStats::default(),
                },
                Err(error) => {
                    crate::engine::logging::warn_once(
                        "audio-init",
                        format!("[audio] silent fallback: {error}"),
                    );
                    Self {
                        native: None,
                        fallback_stats: AudioStats {
                            errors: 1,
                            ..AudioStats::default()
                        },
                    }
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (prepared, sdl);
            Self {
                fallback_stats: AudioStats::default(),
            }
        }
    }

    /// Synchronous convenience for editor/offline callers that already own loading.
    #[must_use]
    pub fn new(asset_root: &Path, sdl: &sdl3::Sdl) -> Self {
        Self::from_prepared(Self::prepare(asset_root, || false), sdl)
    }

    /// Plays an already decoded cue. Returns false for a rejected/silent request.
    pub fn play(&mut self, cue: &str, request: PlayRequest) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            return audio.play(cue, request);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (cue, request);
        self.fallback_stats.dropped = self.fallback_stats.dropped.saturating_add(1);
        false
    }

    /// Updates spatial mix and clocks. Invalid transforms retain the last valid
    /// listener. Volumes clamp to `0..=1`, world speed to `0..=4`; nonfinite
    /// volume/speed values become zero.
    pub fn update(
        &mut self,
        listener: Listener,
        paused: bool,
        world_scale: f32,
        settings: AudioSettings,
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.update(listener, paused, world_scale, settings);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (listener, paused, world_scale, settings);
    }

    /// Includes admitted and pending replacement voices; silent fallback is false.
    #[must_use]
    pub fn source_playing(&self, source: SourceId, cue: &str) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &self.native {
            return audio.source_playing(source, cue);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (source, cue);
        false
    }

    /// Drains at most 64 source observations, retiring them on the game thread.
    pub fn drain_events(&mut self, mut consume: impl FnMut(SoundEvent)) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.drain_events(&mut consume);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = &mut consume;
    }
    pub(crate) fn recording_plan(&self) -> RecordingPlan {
        RecordingPlan {
            selection: None,
            #[cfg(not(target_arch = "wasm32"))]
            native: self.native.as_ref().map(|audio| audio.recordings()),
        }
    }

    pub(crate) fn install_prepared(
        &mut self,
        scene: acoustics::AcousticScene,
        recordings: RecordingPlan,
    ) -> Result<(), String> {
        if !recordings.matches(&scene) {
            return Err("Prepared recordings do not match the installed world".into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            let clips = recordings.native.ok_or("Missing prepared audio")?;
            return audio.install_prepared(scene, clips);
        }
        Ok(())
    }

    /// Install scene geometry and only its selected recordings on the game thread.
    ///
    /// # Errors
    /// Rejects invalid installed content before making the new resources audible.
    pub fn install_scene(&mut self, scene: acoustics::AcousticScene) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if let Some(audio) = &mut self.native {
                return audio.install_scene(scene);
            }
            // An unavailable output may silence playback, but must not hide a
            // missing or corrupted recording during Test.
            if !scene.audio.is_empty() {
                scene.audio.validate(crate::engine::paths::assets()?)?;
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = scene;
        Ok(())
    }

    /// Resolve explicit selections at the body, independently of a cutaway camera.
    #[must_use]
    pub fn room_audio_at(&self, position: Vec3) -> (Option<RoomAmbience>, Option<MusicId>) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &self.native {
            return audio.room_audio_at(position);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = position;
        (None, None)
    }

    /// Request a stable selection. The transport owns fades and the sample clock.
    pub fn set_music(&mut self, music: Option<MusicId>) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.set_music(music);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = music;
    }
    /// Synchronize actual oriented door leaves without allocating.
    pub fn update_acoustic_doors(&mut self, doors: &crate::engine::door::Doors) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.update_doors(doors);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = doors;
    }

    /// Synchronize the shared elevator shells and sliding leaves on the game thread.
    pub fn update_acoustic_elevators(&mut self, elevators: &[crate::engine::elevator::Elevator]) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.update_elevators(elevators);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = elevators;
    }

    /// Moves every active voice belonging to a source; ignores nonfinite poses.
    pub fn set_source_position(&mut self, source: SourceId, position: Vec3) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.set_source_position(source, position);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (source, position);
    }

    /// Resolves only currently active source identities. A missing source is
    /// stopped immediately, so despawned objects cannot retain orphaned loops.
    pub fn update_source_positions(&mut self, mut resolve: impl FnMut(SourceId) -> Option<Vec3>) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.update_source_positions(&mut resolve);
        }
        let _ = &mut resolve;
    }

    /// Update a directional voice from its actual final posed emitter axis.
    pub fn set_source_direction(&mut self, source: SourceId, direction: Vec3) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.set_source_direction(source, direction);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (source, direction);
    }

    /// Release a threat voice without cutting its tail or changing other sources.
    pub fn stop_source_with_fade(&mut self, source: SourceId, seconds: f32) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.stop_source_with_fade(source, seconds);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (source, seconds);
    }

    /// Smoothly adjusts an existing source without restarting or decoding it.
    pub fn set_source_gain(&mut self, source: SourceId, gain: f32) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.set_source_gain(source, gain);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (source, gain);
    }

    /// Stops all voices owned by one source, including paused loops.
    pub fn stop_source(&mut self, source: SourceId) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.stop_source(source);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = source;
    }

    /// Stops old-world playback and publishes room disposal immediately,
    /// retaining the shared library for the next map. No later update is needed.
    pub fn clear_world(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.clear_world();
        }
    }

    /// Clears prior-run voices and queued starts while retaining map acoustics.
    pub(crate) fn restart_world_playback(
        &mut self,
        doors: &crate::engine::door::Doors,
        elevators: &[crate::engine::elevator::Elevator],
    ) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            audio.restart_world_playback();
            audio.reset_dynamic(doors, elevators);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (doors, elevators);
    }

    /// Closes playback and releases the decoded library. Safe to call repeatedly.
    pub fn unload(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.native = None;
        }
    }

    /// Current playback/resource counters and observed device output.
    #[must_use]
    pub fn stats(&self) -> AudioStats {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &self.native {
            return audio.stats();
        }
        self.fallback_stats
    }

    /// Allocates a bounded snapshot only for an explicit developer inspection.
    #[must_use]
    pub fn voice_snapshot(&self) -> Vec<AudioVoiceSnapshot> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &self.native {
            return audio.voice_snapshot();
        }
        Vec::new()
    }

    /// Drains the optional bounded PCM tap into caller-owned stereo frames.
    /// Enable `PLACES_AUDIO_CAPTURE=1` before initialization; sample rate is
    /// 48 kHz. This never records a microphone and never writes a file.
    pub fn drain_capture(&mut self, output: &mut [[f32; 2]]) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(audio) = &mut self.native {
            return audio.drain_capture(output);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = output;
        0
    }
}
