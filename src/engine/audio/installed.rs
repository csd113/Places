//! Explicit room and water selections in the installed audio catalog. An
//! author can choose a role, never a filename, a decoder or an arbitrary bus.
use crate::engine::package::dependencies::VerifiedInputs;
use std::path::Path;

use serde::Deserialize;

use super::catalog::{self, Cue, MAX_FILES};
use super::wav::{WavInfo, wav_info};
use super::{AudioCatalog, MAX_AUDIO_FILE_BYTES, MAX_DECODED_BYTES};
use crate::engine::level::{LevelDef, MusicId, RoomAmbience, WaterSoundProfile};

/// Union of the audio resources explicitly selected by a level or project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LevelAudio {
    pool: bool,
    air: bool,
    score: bool,
}

impl From<&LevelDef> for LevelAudio {
    fn from(level: &LevelDef) -> Self {
        let mut selection = Self::default();
        selection.include(level);
        selection
    }
}

impl LevelAudio {
    /// Installation checks cover even recordings unused in the current project.
    #[must_use]
    pub const fn all() -> Self {
        Self {
            pool: true,
            air: true,
            score: true,
        }
    }

    pub fn include(&mut self, level: &LevelDef) {
        self.pool |= level
            .water
            .iter()
            .any(|water| water.sound_profile == Some(WaterSoundProfile::QuietPool));
        for room in &level.rooms {
            self.air |= room.ambience == Some(RoomAmbience::QuietAir);
            self.score |= room.music == Some(MusicId::PoolSpa01);
        }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        !self.pool && !self.air && !self.score
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(super) const fn has_music(self) -> bool {
        self.score
    }

    fn roles(self) -> impl Iterator<Item = Role> {
        ROLES.into_iter().filter(move |role| match role {
            Role::QuietPool | Role::QuietTransition | Role::QuietWade => self.pool,
            Role::QuietAir => self.air,
            Role::PoolSpa01 => self.score,
        })
    }

    /// Assets-relative inputs, in stable order, for package dependency capture.
    pub fn paths(&self) -> impl Iterator<Item = &'static str> + use<> {
        let selected = !self.is_empty();
        ["audio/catalog.json", "audio/provenance.json"]
            .into_iter()
            .filter(move |_| selected)
            .chain(self.roles().flat_map(Role::paths).copied())
    }

    /// Check choices while editing without scanning sample data.
    ///
    /// # Errors
    /// Rejects missing selections, invalid metadata or an excessive sample budget.
    pub fn validate_metadata(&self, asset_root: &Path) -> Result<(), String> {
        self.inspect(asset_root, |_, _, _| Ok(None))
    }

    /// Check selected bytes even on hosts without audio output.
    ///
    /// # Errors
    /// Also rejects invalid identities, bad PCM, silent/clipped takes and bad seams.
    pub fn validate(&self, asset_root: &Path) -> Result<(), String> {
        self.read(asset_root, None, |_, _, _| Ok(()))
    }

    pub(super) fn read(
        self,
        asset_root: &Path,
        verified: Option<&VerifiedInputs>,
        mut consume: impl FnMut(&Cue, &[u8], WavInfo) -> Result<(), String>,
    ) -> Result<(), String> {
        let _work = crate::engine::perf::workload::span("audio_read", 1);
        self.inspect(asset_root, |root, cue, record| {
            let limit = usize::try_from(MAX_AUDIO_FILE_BYTES).unwrap_or(usize::MAX);
            crate::engine::resources::checkpoint()?;
            let path = catalog::confined(root, &record.file)?;
            let fetched;
            let (bytes, digest) =
                if let Some((data, hash)) = verified.and_then(|inputs| inputs.recording(&path)) {
                    if data.len() > limit {
                        return Err(format!("{}: recording too large", record.file));
                    }
                    let _reuse = crate::engine::perf::workload::span("audio_verified", data.len());
                    (data, Some(hash))
                } else {
                    fetched = crate::engine::assets::read_live_asset_bytes(&path, limit)
                        .map_err(|error| format!("{}: {error}", record.file))?;
                    (fetched.as_slice(), None)
                };
            let (info, rms) = record
                .check(bytes, cue, digest)
                .map_err(|e| format!("{}: {e}", record.file))?;
            consume(cue, bytes, info)?;
            Ok(Some(rms))
        })
    }

    fn inspect(
        self,
        asset_root: &Path,
        mut visit: impl FnMut(&Path, &Cue, &Record) -> Result<Option<f64>, String>,
    ) -> Result<(), String> {
        if self.is_empty() {
            return Ok(());
        }
        let root = catalog::audio_root(asset_root)?;
        let catalog = AudioCatalog::load(asset_root)?;
        let provenance = catalog::read(&root, "provenance.json", 1024 * 1024)?;
        let manifest: Provenance = serde_json::from_slice(&provenance)
            .map_err(|e| format!("audio/provenance.json: {e}"))?;
        if manifest.format_version != 1 || manifest.files.len() > MAX_FILES {
            return Err("invalid audio provenance version or file count".into());
        }
        let mut memory = 0_usize;
        let mut records = std::collections::BTreeMap::new();
        for record in &manifest.files {
            if records.insert(record.file.as_str(), record).is_some() {
                return Err(format!("Duplicate audio provenance for {}", record.file));
            }
            let stride = if Role::PoolSpa01.files().any(|file| file == record.file) {
                4
            } else {
                8
            };
            memory = memory.saturating_add(record.frames.saturating_mul(stride));
        }
        let referenced: std::collections::BTreeSet<_> = catalog
            .cues
            .iter()
            .flat_map(|cue| cue.files.iter().map(String::as_str))
            .collect();
        if !records.keys().copied().eq(referenced) {
            return Err("Audio provenance and installed catalog name different files".into());
        }
        if memory > MAX_DECODED_BYTES {
            return Err(format!(
                "Audio library exceeds {MAX_DECODED_BYTES}-byte sample budget"
            ));
        }
        for role in self.roles() {
            let cue = catalog
                .cues
                .iter()
                .find(|cue| cue.role == Some(role))
                .ok_or_else(|| format!("Missing selected audio role {}", role.id()))?;
            let mut loudest = None::<f64>;
            for file in &cue.files {
                let record = records
                    .get(file.as_str())
                    .ok_or_else(|| format!("Missing audio provenance for {file}"))?;
                record.validate(role)?;
                if let Some(rms) = visit(&root, cue, record)? {
                    loudest = Some(loudest.map_or(rms, |previous| previous.max(rms)));
                }
            }
            if let Some(rms) = loudest
                && cue
                    .rms_amplitude
                    .is_none_or(|saved| (rms - f64::from(saved)).abs() > 1.0e-6_f64)
            {
                return Err(format!("PCM RMS differs from catalog for {}", cue.id));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Role {
    QuietPool,
    QuietAir,
    QuietTransition,
    QuietWade,
    #[serde(rename = "pool_spa_01")]
    PoolSpa01,
}
const ROLES: [Role; 5] = [
    Role::QuietPool,
    Role::QuietAir,
    Role::QuietTransition,
    Role::QuietWade,
    Role::PoolSpa01,
];

impl Role {
    const fn id(self) -> &'static str {
        match self {
            Self::QuietPool => "quiet_pool",
            Self::QuietAir => "quiet_air",
            Self::QuietTransition => "quiet_transition",
            Self::QuietWade => "quiet_wade",
            Self::PoolSpa01 => "pool_spa_01",
        }
    }
    const fn paths(self) -> &'static [&'static str] {
        match self {
            Self::QuietPool => &["audio/quiet_pool/01.wav"],
            Self::QuietAir => &["audio/quiet_air/01.wav"],
            Self::QuietTransition => &["audio/quiet_transition/01.wav"],
            Self::QuietWade => &[
                "audio/quiet_wade/01.wav",
                "audio/quiet_wade/02.wav",
                "audio/quiet_wade/03.wav",
            ],
            Self::PoolSpa01 => &["audio/pool_spa_01/01.wav"],
        }
    }
    fn files(self) -> impl Iterator<Item = &'static str> {
        self.paths()
            .iter()
            .filter_map(|path| path.strip_prefix("audio/"))
    }

    pub(super) fn validate_cue(cue: &Cue) -> Result<(), String> {
        let valid = cue.role.map_or_else(
            || {
                !ROLES.iter().any(|role| {
                    cue.id == role.id()
                        || cue.files.iter().any(|file| {
                            role.files()
                                .any(|reserved| file.eq_ignore_ascii_case(reserved))
                        })
                })
            },
            |role| {
                cue.id == role.id()
                    && cue.files.iter().map(String::as_str).eq(role.files())
                    && cue.looping
                        == matches!(role, Self::QuietPool | Self::QuietAir | Self::PoolSpa01)
                    && cue.spatial
                        == matches!(
                            role,
                            Self::QuietPool | Self::QuietTransition | Self::QuietWade
                        )
                    && cue.rms_amplitude.is_some()
                    && cue.gain > 0.0
            },
        );
        if valid {
            Ok(())
        } else {
            Err(format!("Invalid reserved audio role for {}", cue.id))
        }
    }
}

#[derive(Deserialize)]
struct Provenance {
    format_version: u32,
    files: Vec<Record>,
}

#[derive(Deserialize)]
struct Record {
    file: String,
    sha256: String,
    frames: usize,
    sample_rate: u32,
    channels: u16,
    sample_bits: u16,
}

impl Record {
    fn validate(&self, role: Role) -> Result<(), String> {
        let music = role == Role::PoolSpa01;
        if self.sample_bits != 16
            || self.channels != if music { 2 } else { 1 }
            || !(8_000..=48_000).contains(&self.sample_rate)
            || (music && self.sample_rate != 48_000)
            || self.frames == 0
            || self.frames
                > usize::try_from(self.sample_rate.saturating_mul(120)).unwrap_or_default()
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(format!(
                "Invalid installed recording metadata for {}",
                self.file
            ));
        }
        Ok(())
    }

    fn check(
        &self,
        bytes: &[u8],
        cue: &Cue,
        digest: Option<&str>,
    ) -> Result<(WavInfo, f64), String> {
        let _work = crate::engine::perf::workload::span("audio_samples", bytes.len());
        if digest.map_or_else(
            || crate::engine::package::hash::sha256_hex(bytes) != self.sha256,
            |hash| hash != self.sha256,
        ) {
            return Err("installed recording SHA-256 mismatch".into());
        }
        let info = wav_info(bytes, cue.spatial)?;
        if info.sample_rate != self.sample_rate
            || info.channels != self.channels
            || info.frames != self.frames
        {
            return Err("PCM format or frame count differs from provenance".into());
        }
        let samples = bytes.get(info.pcm.clone()).ok_or("truncated PCM data")?;
        Ok((info, self.check_samples(samples, cue)?))
    }

    fn check_samples(&self, samples: &[u8], cue: &Cue) -> Result<f64, String> {
        let channels = usize::from(self.channels);
        let count = f64::from(u32::try_from(self.frames).map_err(|e| e.to_string())?);
        let mut total = 0.0_f64;
        for channel in 0..channels {
            let mut values = samples
                .as_chunks::<2>()
                .0
                .iter()
                .skip(channel)
                .step_by(channels)
                .copied()
                .map(i16::from_le_bytes);
            let first = values.next().ok_or("empty PCM track")?;
            let mut previous = first;
            let mut peak = first.unsigned_abs();
            let mut steps = 0.0_f64;
            total = f64::from(first).mul_add(f64::from(first), total);
            for (index, value) in values.enumerate() {
                if index.is_multiple_of(65_536) {
                    crate::engine::resources::checkpoint()?;
                }
                peak = peak.max(value.unsigned_abs());
                let delta = f64::from(value) - f64::from(previous);
                steps = delta.mul_add(delta, steps);
                total = f64::from(value).mul_add(f64::from(value), total);
                previous = value;
            }
            if !(100..=30_000).contains(&peak) {
                return Err("PCM peak outside installed signal limits".into());
            }
            let seam = f64::from(previous.abs_diff(first));
            let derivative = (steps / (count - 1.0).max(1.0)).sqrt();
            if cue.looping && seam > (8.0 * derivative).max(512.0) {
                return Err("PCM loop seam discontinuity".into());
            }
        }
        Ok((total / (count * f64::from(self.channels))).sqrt() / 32_768.0)
    }
}
