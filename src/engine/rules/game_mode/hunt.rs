//! Portable Prop Hunt policy and level-owned deployment. Drafts can be saved
//! between adding the first team, placing scenery and selecting allowed models.
use super::LevelDef;
use crate::engine::level::SpawnDef;
use serde::{Deserialize, Serialize};

mod starts;
pub use starts::validate_starts;

pub const CAPABILITY: &str = "prop-hunt-v1";
const MAX_MODELS: usize = 64;
const MAX_TEAM: usize = 2;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PropHuntRules {
    pub setup_seconds: u16,
    pub hunt_seconds: u16,
    pub models: Vec<String>,
}

impl Default for PropHuntRules {
    fn default() -> Self {
        Self {
            setup_seconds: 30,
            hunt_seconds: 180,
            models: Vec::new(),
        }
    }
}

impl PropHuntRules {
    pub(super) fn validate(&self) -> Result<(), String> {
        if !(5..=300).contains(&self.setup_seconds) {
            return Err("Prop Hunt setup must last 5 to 300 seconds".into());
        }
        if !(10..=1800).contains(&self.hunt_seconds) {
            return Err("Prop Hunt must last 10 to 1800 seconds after setup".into());
        }
        if self.models.len() > MAX_MODELS {
            return Err(format!(
                "Prop Hunt supports up to {MAX_MODELS} allowed models"
            ));
        }
        if !self.models.is_sorted_by(|a, b| a < b) {
            return Err("Choose each allowed Prop Hunt model once, in catalog ID order".into());
        }
        if let Some(id) = self.models.iter().find(|id| {
            id.is_empty()
                || id.len() > 128
                || id.starts_with("pack:")
                || id
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\'))
        }) {
            return Err(format!(
                "Invalid Prop Hunt model ID {id:?}. Choose an installed catalog model"
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PropHuntDef {
    pub hunters: Vec<SpawnDef>,
    pub props: Vec<SpawnDef>,
}

impl PropHuntDef {
    /// Only advertise seats that can rotate without reusing a start.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.hunters
            .len()
            .min(self.props.len())
            .min(MAX_TEAM)
            .saturating_mul(2)
    }

    fn starts(&self) -> impl Iterator<Item = (&'static str, usize, &SpawnDef)> {
        [("Hunter", &self.hunters), ("Prop", &self.props)]
            .into_iter()
            .flat_map(|(role, poses)| {
                poses
                    .iter()
                    .enumerate()
                    .map(move |(i, pose)| (role, i.saturating_add(1), pose))
            })
    }
}

fn rules(level: &LevelDef) -> Option<&PropHuntRules> {
    level.game_mode.as_ref()?.prop_hunt.as_ref()
}

pub fn enabled(level: &LevelDef) -> bool {
    rules(level).is_some()
}

#[must_use]
pub fn prop_hunt(level: &LevelDef) -> Option<(&PropHuntRules, &PropHuntDef)> {
    Some((rules(level)?, level.prop_hunt.as_ref()?))
}

pub fn validate_authoring(level: &LevelDef) -> Result<(), String> {
    let Some(teams) = &level.prop_hunt else {
        return Ok(());
    };
    for (role, number, pose) in teams.starts() {
        if number > MAX_TEAM {
            return Err(format!(
                "Prop Hunt supports at most {MAX_TEAM} {role} starts"
            ));
        }
        if ![pose.x, pose.z, pose.yaw_degrees]
            .into_iter()
            .all(f32::is_finite)
        {
            return Err(format!(
                "{role} start {number} needs a finite position and facing"
            ));
        }
    }
    Ok(())
}

/// Reserve enough character slots to render every other participant at
/// the start of setup, before any of them chooses a disguise.
pub fn validate_hunt_seats(level: &LevelDef, placed: usize) -> Result<(), String> {
    if let Some((_, starts)) = prop_hunt(level) {
        let visitors = starts.capacity().saturating_sub(1);
        if placed.saturating_add(visitors) > crate::engine::render::MAX_CHARACTERS {
            return Err(format!(
                "Prop Hunt needs {visitors} free character slots for visitors. Reduce animated placements"
            ));
        }
    }
    Ok(())
}

/// Checks the prepared world. Exact catalog membership and measured form
/// availability are verified when the installed model set is resolved.
pub fn validate_playable(level: &LevelDef) -> Result<(), String> {
    let Some(rules) = rules(level) else {
        return Ok(());
    };
    if level.health.enabled {
        return Err("Prop Hunt uses tags. Turn off player health in Game Modes".into());
    }
    if level.tools.crowbar || level.tools.pistol {
        return Err("Prop Hunt uses the Use action. Turn off starter weapons in Game Modes".into());
    }
    if level.saving {
        return Err("Turn off gameplay saves for Prop Hunt. Rounds reset in the lobby".into());
    }
    if level.encounter.is_some() {
        return Err("Remove the active encounter before playing Prop Hunt".into());
    }
    if !level.transitions.is_empty() {
        return Err("Remove outgoing level transitions. A Prop Hunt round stays on one map".into());
    }
    let Some(teams) = &level.prop_hunt else {
        return Err("Open Prop Hunt and place a Hunter start and a Prop start".into());
    };
    if teams.hunters.is_empty() || teams.props.is_empty() {
        let role = if teams.hunters.is_empty() {
            "Hunter"
        } else {
            "Prop"
        };
        return Err(format!("Open Prop Hunt and place a {role} start"));
    }
    if rules.models.is_empty() {
        return Err("Place a suitable object and allow its model in the Prop Hunt panel".into());
    }
    for model in &rules.models {
        if !level.props.iter().any(|prop| prop.model == *model) {
            return Err(format!(
                "Prop Hunt needs an instance of {model}. Place that model or remove it from the allowed list"
            ));
        }
    }
    validate_starts(level)
}
