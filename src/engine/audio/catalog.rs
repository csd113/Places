use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use super::{MAX_AUDIO_FILE_BYTES, installed::Role};

const MAX_CATALOG_BYTES: usize = 262_144;
const MAX_CUES: usize = 256;
pub(super) const MAX_FILES: usize = 512;

/// Validated authored cue metadata. Loading it performs no audio-device work.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioCatalog {
    format_version: u32,
    pub(super) cues: Vec<Cue>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cue {
    pub id: String,
    /// Dedicated profile and music recordings are never generic emitter choices.
    #[serde(default)]
    pub role: Option<Role>,
    pub files: Vec<String>,
    #[serde(default = "unit_gain")]
    pub gain: f32,
    /// Measured maximum per-variant RMS; legacy catalogs use nominal0.1.
    #[serde(default)]
    pub rms_amplitude: Option<f32>,
    /// Stable masking reference when an author loops a remastered one-shot.
    #[serde(default)]
    pub hearing_rms: Option<f32>,
    #[serde(default)]
    pub looping: bool,
    #[serde(default = "spatial_default")]
    pub spatial: bool,
    #[serde(default = "unit_gain")]
    pub min_distance: f32,
    #[serde(default = "max_distance_default")]
    pub max_distance: f32,
}

const fn unit_gain() -> f32 {
    1.0
}
const fn spatial_default() -> bool {
    true
}
const fn max_distance_default() -> f32 {
    30.0
}

impl AudioCatalog {
    fn ordinary(&self) -> impl Iterator<Item = &Cue> {
        self.cues.iter().filter(|cue| cue.role.is_none())
    }

    /// Installed cue identities for authoring pickers; no audio device needed.
    pub fn cue_ids(&self) -> impl Iterator<Item = &str> {
        self.ordinary().map(|cue| cue.id.as_str())
    }
    /// Device-independent authored gain, attenuation and spatial metadata.
    #[must_use]
    pub fn hearing_profile(&self, id: &str) -> Option<(f32, [f32; 2], bool)> {
        self.ordinary().find(|cue| cue.id == id).map(|cue| {
            (
                cue.gain
                    .mul_add(cue.hearing_rms.or(cue.rms_amplitude).unwrap_or(0.1), 0.0),
                [cue.min_distance, cue.max_distance],
                cue.spatial,
            )
        })
    }

    /// Reads and validates `asset_root/audio/catalog.json` within fixed limits.
    ///
    /// # Errors
    /// Returns malformed metadata, unsafe paths, duplicate IDs or exceeded bounds.
    pub fn load(asset_root: &Path) -> Result<Self, String> {
        let root = audio_root(asset_root)?;
        let bytes = read(&root, "catalog.json", MAX_CATALOG_BYTES)?;
        let catalog = Self::from_json(&bytes)?;
        catalog.check_files(&root)?;
        Ok(catalog)
    }

    /// Checks every declared file exists and is a bounded regular file confined
    /// to `asset_root/audio`, including after resolving symbolic links.
    ///
    /// # Errors
    /// Returns a missing/nonregular file, escaped path or file-size violation.
    pub fn validate_files(&self, asset_root: &Path) -> Result<(), String> {
        self.check_files(&audio_root(asset_root)?)
    }

    fn check_files(&self, root: &Path) -> Result<(), String> {
        let mut roles = std::collections::BTreeMap::new();
        for cue in &self.cues {
            for file in &cue.files {
                let path = confined(root, file)?;
                let metadata = fs::metadata(&path).map_err(|error| format!("{file}: {error}"))?;
                if !metadata.is_file()
                    || metadata.len() == 0
                    || metadata.len() > MAX_AUDIO_FILE_BYTES
                {
                    return Err(format!(
                        "audio file must be a nonempty regular WAV of at most 32 MiB: {file}"
                    ));
                }
                // The existing ordinary aliases are intentional. A symbolic
                // link must never turn a reserved recording into an emitter.
                if roles
                    .insert(path, cue.role)
                    .is_some_and(|old| old != cue.role)
                {
                    return Err(format!("audio file has conflicting playback roles: {file}"));
                }
            }
        }
        Ok(())
    }

    /// Validates catalog JSON without opening files or initializing SDL.
    ///
    /// # Errors
    /// Returns invalid JSON, fields, IDs, paths or catalog resource bounds.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_CATALOG_BYTES {
            return Err("audio catalog exceeds 256 KiB".to_owned());
        }
        let catalog: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if catalog.format_version != 1 || catalog.cues.len() > MAX_CUES {
            return Err(format!(
                "audio catalog requires format_version 1 and at most {MAX_CUES} cues"
            ));
        }
        let mut files = 0_usize;
        for (index, cue) in catalog.cues.iter().enumerate() {
            Role::validate_cue(cue)?;
            if cue.id.is_empty()
                || cue.id.len() > 96
                || !cue
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
            {
                return Err(format!("invalid audio cue id `{}`", cue.id));
            }
            if catalog
                .cues
                .iter()
                .take(index)
                .any(|previous| previous.id == cue.id)
            {
                return Err(format!("duplicate audio cue `{}`", cue.id));
            }
            if cue.files.is_empty()
                || cue.files.len() > 8
                || !valid_gain(cue.gain)
                || cue.rms_amplitude.is_some_and(|value| !valid_gain(value))
                || cue.hearing_rms.is_some_and(|value| !valid_gain(value))
                || !cue.min_distance.is_finite()
                || !cue.max_distance.is_finite()
                || cue.min_distance < 0.01
                || cue.max_distance <= cue.min_distance
                || cue.max_distance > 1000.0
            {
                return Err(format!("invalid audio cue bounds for `{}`", cue.id));
            }
            for file in &cue.files {
                let path = Path::new(file);
                if file.len() > 192
                    || file.contains('\\')
                    || file.split('/').any(|part| matches!(part, "" | "." | ".."))
                    || !path
                        .components()
                        .all(|part| matches!(part, Component::Normal(_)))
                    || !path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"))
                {
                    return Err(format!("unsafe/non-WAV audio path `{file}`"));
                }
            }
            files = files.saturating_add(cue.files.len());
            if files > MAX_FILES {
                return Err(format!("audio catalog exceeds {MAX_FILES} file references"));
            }
        }
        Ok(catalog)
    }

    /// True when the manifest declares this exact logical cue ID.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.ordinary().any(|cue| cue.id == id)
    }
}

pub(super) fn audio_root(asset_root: &Path) -> Result<PathBuf, String> {
    let assets = asset_root.canonicalize().map_err(|e| e.to_string())?;
    let root = assets
        .join("audio")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    if !root.starts_with(assets) {
        return Err("audio directory escapes asset root".into());
    }
    Ok(root)
}

pub(super) fn confined(root: &Path, name: &str) -> Result<PathBuf, String> {
    let path = root
        .join(name)
        .canonicalize()
        .map_err(|e| format!("{name}: {e}"))?;
    if !path.starts_with(root) {
        return Err(format!("audio file escapes asset root: {name}"));
    }
    Ok(path)
}

pub(super) fn read(root: &Path, name: &str, limit: usize) -> Result<Vec<u8>, String> {
    // Source validation also runs before the compiler enumerates dependencies.
    // Recheck these live bytes on publication, independently of the snapshot.
    crate::engine::assets::read_live_asset_bytes(&confined(root, name)?, limit)
        .map_err(|error| format!("{name}: {error}"))
}

pub(super) fn valid_gain(gain: f32) -> bool {
    gain.is_finite() && (0.0..=1.0).contains(&gain)
}
