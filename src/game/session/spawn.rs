//! Authored spawn, temporary launch poses and validated checkpoint placement.
use super::{EYE_HEIGHT, Game, MAX_PITCH};
use crate::engine::collision::{
    CONTACT_EPS, PLAYER_HEIGHT, PLAYER_RADIUS, PLAYER_STEP_HEIGHT, STEP_EPS,
};
use crate::engine::level::{LevelDef, LevelSurfaces, WalkableFloor};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub eye: Vec3,
    pub yaw: f32,
    pub pitch: f32,
}
impl Pose {
    pub fn new(eye: Vec3, yaw: f32, pitch: f32) -> Result<Self, String> {
        if !eye.is_finite() || !yaw.is_finite() || !pitch.is_finite() {
            return Err("Play here requires a finite position and direction".into());
        }
        Ok(Self {
            eye,
            yaw: yaw.rem_euclid(std::f32::consts::TAU),
            pitch: pitch.clamp(-MAX_PITCH, MAX_PITCH),
        })
    }
    pub fn parse(value: &str) -> Option<Self> {
        let values = value
            .split(',')
            .map(|part| part.trim().parse::<f32>().ok())
            .collect::<Option<Vec<_>>>()?;
        let [x, y, z, yaw, pitch] = values.as_slice() else {
            return None;
        };
        Self::new(Vec3::new(*x, *y, *z), yaw.to_radians(), pitch.to_radians()).ok()
    }
}
impl Game {
    pub(crate) fn standing_floor_supports(&self, feet: Vec3) -> bool {
        let area = crate::engine::level::FloorRect::around(
            Vec2::new(feet.x, feet.z),
            PLAYER_RADIUS - CONTACT_EPS,
        );
        self.floor.fully_supports(area, feet.y)
    }
    /// Requires the actual camera eye to be near standing height on this storey.
    /// Never substitutes a world plane or searches for a different horizontal point.
    pub(crate) fn validate_play_pose(&self, pose: Pose) -> Result<Pose, String> {
        let checked = Pose::new(pose.eye, pose.yaw, pose.pitch)?;
        let feet = Vec3::new(checked.eye.x, checked.eye.y - EYE_HEIGHT, checked.eye.z);
        let floor = self
            .floor
            .height_below(feet.x, feet.z, feet.y + STEP_EPS)
            .ok_or("Play here: no walkable floor under this position on this storey")?;
        if feet.y - floor > PLAYER_STEP_HEIGHT + STEP_EPS {
            return Err("Play here: move the camera to standing height, or choose a floor".into());
        }
        if !self.body_fits_for(feet, PLAYER_HEIGHT, PLAYER_RADIUS) {
            return Err(
                "Play here: a standing player overlaps a wall, ceiling, door or prop".into(),
            );
        }
        Ok(checked)
    }
    pub(crate) fn play_pose_on_floor(
        &self,
        floor: Vec3,
        yaw: f32,
        pitch: f32,
    ) -> Result<Pose, String> {
        if !floor.is_finite() {
            return Err("Play here: invalid floor hit".into());
        }
        let center = self
            .floor
            .height_below(floor.x, floor.z, floor.y + STEP_EPS)
            .filter(|height| (*height - floor.y).abs() <= STEP_EPS)
            .ok_or("Play here: click an actual walkable floor")?;
        let height = self
            .floor
            .hull_support(
                Vec2::new(floor.x, floor.z),
                PLAYER_RADIUS - CONTACT_EPS,
                center + PLAYER_STEP_HEIGHT + STEP_EPS,
            )
            .map_or(center, |support| support.0);
        self.validate_play_pose(Pose::new(
            Vec3::new(floor.x, height + EYE_HEIGHT, floor.z),
            yaw,
            pitch,
        )?)
    }
    pub(crate) fn apply_play_pose(&mut self, pose: Pose) -> Result<(), String> {
        let checked = self.validate_play_pose(pose)?;
        self.reset_spawn_point(checked.eye, checked.yaw);
        self.player_pitch = checked.pitch;
        Ok(())
    }
}

/// Eye position for a level's authored spawn.
///
/// The spawn is resolved against the *actual* walkable floor under it — a room
/// base elevation plus any floor region — so a player is never left beneath an
/// elevated floor, embedded in one, or floating above a recessed region. A
/// spawn outside every room falls back to the global ground plane at `0.0`.
#[must_use]
pub fn spawn_position(level: &LevelDef) -> Vec3 {
    spawn_above(
        level,
        LevelSurfaces::new(level).floor_y_at(level.spawn.x, level.spawn.z),
    )
}

pub fn installed_spawn(level: &LevelDef, floor: &WalkableFloor) -> Vec3 {
    spawn_above(
        level,
        floor.placement_height_at(level.spawn.x, level.spawn.z),
    )
}

fn spawn_above(level: &LevelDef, support: Option<f32>) -> Vec3 {
    let floor_y = support
        .or_else(|| {
            level.elevators.iter().find_map(|def| {
                let lift = crate::engine::elevator::Elevator::new(def);
                lift.contains(Vec3::new(level.spawn.x, lift.y, level.spawn.z), 0.0)
                    .then_some(lift.y)
            })
        })
        .unwrap_or(0.0);
    Vec3::new(level.spawn.x, floor_y + EYE_HEIGHT, level.spawn.z)
}

/// Eye Y for a world position: the walkable floor under it plus the standard
/// eye height, falling back to the global ground plane at `0.0` outside
/// every room.
#[must_use]
pub fn spawn_eye_y(floor: &WalkableFloor, x: f32, z: f32) -> f32 {
    floor.height_at(x, z).unwrap_or(0.0) + EYE_HEIGHT
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct CheckpointPlayer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    health_rules: Option<crate::engine::health::HealthSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    health: Option<crate::engine::health::HealthState>,
    feet: [f32; 3],
    yaw: f32,
    pitch: f32,
    crouched: bool,
}

impl Game {
    pub(in crate::game) fn checkpoint_player(&self) -> Result<CheckpointPlayer, String> {
        if !self.grounded
            || self.swimming
            || self.climbing.is_some()
            || self.water_exit.is_some()
            || self.noclip.is_some()
            || self.form_model.is_some()
            || (self.world_time_scale - 1.0).abs() > f32::EPSILON
        {
            return Err("Checkpoint needs a grounded human player outside swimming, climbing or developer modes".into());
        }
        for value in self.player_position.to_array() {
            crate::engine::entities::checkpoint::number(value, 100_000.0)?;
        }
        crate::engine::entities::checkpoint::number(self.player_yaw, super::TWO_PI)?;
        crate::engine::entities::checkpoint::number(self.player_pitch, super::MAX_PITCH)?;
        let current_feet =
            glam::Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
        if !self.body_fits_for(current_feet, self.stance.height(), super::PLAYER_RADIUS)
            || self.player_is_out_of_map()
        {
            return Err("Checkpoint needs a clear supported player pose".into());
        }
        Ok(CheckpointPlayer {
            health_rules: Some(*self.health_settings()),
            health: self.health_settings().enabled.then_some(self.player_health),
            feet: [self.player_position.x, self.feet_y, self.player_position.z],
            yaw: self.player_yaw,
            pitch: self.player_pitch,
            crouched: self.stance == super::Stance::Crouched,
        })
    }
    /// # Errors
    /// Called on the candidate world before GPU admission; rejects unsafe poses.
    pub(in crate::game) fn restore_checkpoint_player(
        &mut self,
        player: &CheckpointPlayer,
    ) -> Result<(), String> {
        if let Some(rules) = player.health_rules {
            self.set_health_settings(rules)?;
        }
        for value in player.feet {
            crate::engine::entities::checkpoint::number(value, 100_000.0)?;
        }
        crate::engine::entities::checkpoint::number(player.yaw, super::TWO_PI)?;
        crate::engine::entities::checkpoint::number(player.pitch, super::MAX_PITCH)?;
        self.stance = if player.crouched {
            super::Stance::Crouched
        } else {
            super::Stance::Standing
        };
        self.eye_offset_current = self.stance.eye_offset();
        self.feet_y = player.feet.get(1).copied().ok_or("Invalid player feet")?;
        self.player_position = {
            let [x, _, z] = player.feet;
            glam::Vec3::new(x, self.feet_y + self.eye_offset_current, z)
        };
        self.player_yaw = player.yaw;
        self.player_pitch = player.pitch;
        self.horizontal_velocity = glam::Vec2::ZERO;
        self.vertical_velocity = 0.0;
        self.grounded = true;
        self.player_floor_y = self.feet_y;
        self.duck_fraction = if player.crouched { 1.0 } else { 0.0 };
        let feet = glam::Vec3::from_array(player.feet);
        if !self.body_fits_for(feet, self.stance.height(), super::PLAYER_RADIUS)
            || self.player_is_out_of_map()
        {
            return Err("Checkpoint player pose is obstructed or outside this level. Start new to play from the beginning.".into());
        }
        self.player_health = player
            .health
            .unwrap_or_else(|| super::health::initial_player_health(self.world.health_settings()));
        self.reseed_trigger_inside();
        Ok(())
    }
}
