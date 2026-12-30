//! Versioned, copy-on-apply map rules. Presets never become live dependencies.
use serde::{Deserialize, Serialize};
use std::ops::RangeInclusive;

use crate::engine::{level::LevelDef, package::hash, project::ProjectPath};

use super::{health::HealthSettings, tools::ToolSettings};

mod hunt;
pub(crate) use hunt::{
    CAPABILITY as PROP_HUNT_CAPABILITY, enabled as prop_hunt_enabled, validate_authoring,
    validate_hunt_seats, validate_playable, validate_starts,
};
pub use hunt::{PropHuntDef, PropHuntRules, prop_hunt};

pub const MAX_MODE_BYTES: u64 = 16 * 1024;

pub(crate) const PLAYER_WALK_SPEED_MPS: RangeInclusive<f32> = 1.0..=10.0;
const DEFAULT_KILL_POINTS: u16 = 100;

/// Small inline mode identity and optional rules; health/tools keep their
/// existing level fields so older source maps retain their exact behavior.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModeInfo {
    pub name: String,
    pub walk_speed: f32,
    /// An authored value opts this map into Zombie Horde rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zombie_horde: Option<ZombieHordeSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prop_hunt: Option<PropHuntRules>,
}

impl Default for ModeInfo {
    fn default() -> Self {
        Self {
            name: "Custom mode".into(),
            walk_speed: 3.75,
            zombie_horde: None,
            prop_hunt: None,
        }
    }
}

impl ModeInfo {
    /// # Errors
    /// Rejects invalid mode identity, movement speed or round rules.
    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty()
            || self.name.len() > 64
            || self.name.chars().any(char::is_control)
        {
            return Err("Mode name must contain 1–64 bytes and no control characters".into());
        }
        if !PLAYER_WALK_SPEED_MPS.contains(&self.walk_speed) {
            return Err("Walking speed must be between 1 and 10 metres per second".into());
        }
        if let Some(rules) = &self.prop_hunt {
            if self.zombie_horde.is_some() {
                return Err("Choose either Prop Hunt or Zombie Horde for this mode".into());
            }
            rules.validate()?;
        }
        if let Some(rules) = &self.zombie_horde {
            rules.validate()?;
        }
        Ok(())
    }
}

/// Reusable round rules. Map-specific spawns and window links are separate.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ZombieHordeSettings {
    /// Replace linear gains with alternating quarter-heart and count increases.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub alternating_waves: bool,
    /// Time from the final defeat to the next spawn attempt. Omitted modes
    /// retain the ordinary spawn interval and immediate round transition.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round_delay_seconds: Option<f32>,
    /// Total spawned during one round, independent of the number alive at once.
    pub zombies_per_round: u16,
    pub initial_speed_mps: f32,
    pub speed_increase_per_round_mps: f32,
    pub speed_cap_mps: f32,
    pub initial_health_hp: u16,
    pub health_increase_per_round_hp: u16,
    pub health_cap_hp: u16,
    #[serde(skip_serializing_if = "default_kill_points")]
    pub points_per_kill: u16,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde requires a reference predicate"
)]
const fn default_kill_points(points: &u16) -> bool {
    *points == DEFAULT_KILL_POINTS
}

impl Default for ZombieHordeSettings {
    fn default() -> Self {
        Self {
            alternating_waves: false,
            round_delay_seconds: None,
            zombies_per_round: 20,
            initial_speed_mps: 1.0,
            speed_increase_per_round_mps: 0.1,
            speed_cap_mps: 5.0,
            initial_health_hp: 3 * super::health::NORMAL_MAX_HP,
            health_increase_per_round_hp: 2,
            health_cap_hp: 54,
            points_per_kill: DEFAULT_KILL_POINTS,
        }
    }
}

impl ZombieHordeSettings {
    pub(crate) const MAX_ZOMBIES_PER_ROUND: u16 = 256;

    pub(crate) fn wave_count(self, round: u16) -> u16 {
        if !self.alternating_waves {
            return self.zombies_per_round;
        }
        self.zombies_per_round
            .saturating_add(round.saturating_sub(1) / 2)
            .min(Self::MAX_ZOMBIES_PER_ROUND)
    }

    pub(crate) fn wave_quarter_hearts(self, round: u16) -> u32 {
        let gains = round.saturating_sub(1);
        if self.alternating_waves {
            // Once the count reaches the admission limit, every gain goes to health.
            let added = self
                .wave_count(round)
                .saturating_sub(self.zombies_per_round);
            return u32::from(self.initial_health_hp)
                .saturating_mul(2)
                .saturating_add(u32::from(gains.saturating_sub(added)));
        }
        let growth = gains.saturating_mul(self.health_increase_per_round_hp);
        u32::from(
            self.initial_health_hp
                .saturating_add(growth)
                .min(self.health_cap_hp),
        )
        .saturating_mul(2)
    }

    pub(crate) fn wave_speed(self, round: u16) -> f32 {
        if self.alternating_waves {
            let steps = (round / 2).min(25);
            return self.initial_speed_mps * (1.0 + f32::from(steps) / 25.0);
        }
        self.speed_increase_per_round_mps
            .mul_add(f32::from(round.saturating_sub(1)), self.initial_speed_mps)
            .min(self.speed_cap_mps)
    }

    fn validate(&self) -> Result<(), String> {
        if self
            .round_delay_seconds
            .is_some_and(|delay| !(0.0..=3600.0).contains(&delay))
        {
            return Err(
                "Zombie Horde time between rounds must be between 0 and 3600 seconds".into(),
            );
        }
        if !(1..=Self::MAX_ZOMBIES_PER_ROUND).contains(&self.zombies_per_round) {
            return Err(format!(
                "Zombie Horde zombies per round must be between 1 and {}",
                Self::MAX_ZOMBIES_PER_ROUND
            ));
        }
        let speed = 0.1..=10.0;
        if !speed.contains(&self.initial_speed_mps) || !speed.contains(&self.speed_cap_mps) {
            return Err(
                "Zombie Horde starting speed and cap must be between 0.1 and 10 m/s".into(),
            );
        }
        if self.initial_speed_mps > self.speed_cap_mps {
            return Err("Zombie Horde starting speed cannot exceed its cap".into());
        }
        if !(0.0..=10.0).contains(&self.speed_increase_per_round_mps) {
            return Err(
                "Zombie Horde speed increase must be between 0 and 10 m/s per round".into(),
            );
        }
        let health = 1..=1_000;
        if !health.contains(&self.initial_health_hp) || !health.contains(&self.health_cap_hp) {
            return Err(
                "Zombie Horde starting health and cap must be between 1 and 1000 HP".into(),
            );
        }
        if self.initial_health_hp > self.health_cap_hp {
            return Err("Zombie Horde starting health cannot exceed its cap".into());
        }
        if self.health_increase_per_round_hp > 1_000 {
            return Err(
                "Zombie Horde health increase must be between 0 and 1000 HP per round".into(),
            );
        }
        if !(1..=1_000).contains(&self.points_per_kill) {
            return Err("Horde points per kill must be between 1 and 1000".into());
        }
        Ok(())
    }
}

/// The same portable value is used for a library preset and the map's own copy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameMode {
    pub schema: String,
    pub format_version: u32,
    pub mode: ModeInfo,
    pub health: HealthSettings,
    pub tools: ToolSettings,
}

impl GameMode {
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        Self {
            schema: "places-game-mode".into(),
            format_version: 1,
            mode: level.game_mode.clone().unwrap_or_default(),
            health: level.health,
            tools: level.tools,
        }
    }

    /// # Errors
    /// Rejects incompatible formats and invalid gameplay values.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema != "places-game-mode" || self.format_version != 1 {
            return Err("Expected places-game-mode format version 1".into());
        }
        self.mode.validate()?;
        self.health.validate().map_err(|error| error.to_string())?;
        self.tools.validate()
    }

    /// # Errors
    /// Rejects oversized, malformed or unsupported preset data.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_MODE_BYTES {
            return Err("Game mode exceeds 16 KiB".into());
        }
        crate::engine::project::check_editable_source(bytes)?;
        let mode: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        mode.validate()?;
        Ok(mode)
    }

    /// # Errors
    /// Rejects invalid values before serializing a stable map-owned copy.
    pub fn bytes(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let mut bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Immutable content-addressed copies make save publication crash-safe:
    /// publish the complete copy first, then atomically replace the level source.
    /// # Errors
    /// Rejects invalid mode values.
    pub fn project_path(&self) -> Result<ProjectPath, String> {
        ProjectPath::new(format!(
            "game_modes/{}.json",
            hash::sha256_hex(&self.bytes()?)
        ))
    }

    /// # Errors
    /// Refuses a missing or changed map-owned source rather than silently using
    /// a global preset or disagreeing inline runtime rules.
    pub fn verify_copy(&self, bytes: &[u8]) -> Result<(), String> {
        if Self::from_bytes(bytes)? != *self {
            return Err("Map game-mode copy disagrees with its saved level rules".into());
        }
        Ok(())
    }
}
