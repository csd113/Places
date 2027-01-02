//! Authored AI behaviour, role filters and validated movement and perception limits.

use super::{authoring, tasks};
use crate::engine::nav::NavBounds;
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// What an agent does when it is not reacting to anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiBehavior {
    /// Stands and looks around; reacts to perception.
    #[default]
    Idler,
    /// Picks navigable destinations around its post and walks to them.
    Wanderer,
    /// Wanders, retreats to an authored shelter, then returns after a hold.
    Skittish,
    /// Retreats from any agent tagged in `reacts_to`.
    Prey,
    /// Pursues and catches any agent tagged in `reacts_to`.
    Predator,
    /// Follows an agent tagged in `reacts_to` at a distance.
    Follower,
}

impl AiBehavior {
    /// The stable serialized name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idler => "idler",
            Self::Wanderer => "wanderer",
            Self::Skittish => "skittish",
            Self::Prey => "prey",
            Self::Predator => "predator",
            Self::Follower => "follower",
        }
    }
}

/// Authored world-space area containing an agent's entire roaming body.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AiHomeBounds {
    /// Minimum X.
    pub x: f32,
    /// Minimum Z.
    pub z: f32,
    /// X extent.
    pub width: f32,
    /// Z extent.
    pub depth: f32,
    /// Lowest permitted feet surface.
    pub min_y: f32,
    /// Highest permitted feet surface.
    pub max_y: f32,
}

impl AiHomeBounds {
    /// True when the rectangle and vertical band are finite and nonempty.
    #[must_use]
    pub fn is_valid(self) -> bool {
        [
            self.x, self.z, self.width, self.depth, self.min_y, self.max_y,
        ]
        .iter()
        .all(|value| value.is_finite())
            && self.width > 0.0
            && self.depth > 0.0
            && self.min_y <= self.max_y
            && (self.x + self.width).is_finite()
            && (self.z + self.depth).is_finite()
    }

    /// Navigation volume inset so the whole body remains in the rectangle.
    #[must_use]
    pub fn nav_bounds(self, radius: f32) -> NavBounds {
        NavBounds {
            min: Vec3::new(self.x + radius, self.min_y, self.z + radius),
            max: Vec3::new(
                self.x + self.width - radius,
                self.max_y,
                self.z + self.depth - radius,
            ),
        }
    }
}

/// The authored AI definition of one entity.
///
/// Every field has a default, so `{ "component": "ai" }` is a valid idler and
/// a map only authors what it means to change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiDef {
    /// The baseline behavior.
    #[serde(default)]
    pub behavior: AiBehavior,
    /// Shared authored startup tasks; priorities arbitrate with scoped Luau requests.
    #[serde(default)]
    pub tasks: Vec<authoring::TaskRequest>,
    /// Mapped sight/hearing responses evaluated on the shared perception clock.
    #[serde(default)]
    pub senses: Vec<authoring::SenseRule>,
    /// Receive bounded team alerts.
    #[serde(default)]
    pub receive_alerts: bool,
    /// Free-form tag this agent advertises to others.
    #[serde(default)]
    pub role: Option<String>,
    /// Role tags this agent reacts to (threat for prey, target for
    /// predator/follower).
    #[serde(default)]
    pub reacts_to: Vec<String>,
    /// Ordinary walking speed, in m/s.
    #[serde(default = "default_walk_speed")]
    pub walk_speed: f32,
    /// Flee/pursue speed, in m/s.
    #[serde(default = "default_run_speed")]
    pub run_speed: f32,
    /// Sight range in metres; `0` disables sight.
    #[serde(default = "default_sight_range")]
    pub sight_range: f32,
    /// Full horizontal field of view, in degrees.
    #[serde(default = "default_sight_fov")]
    pub sight_fov_degrees: f32,
    /// Hearing range in metres; `0` disables hearing.
    #[serde(default = "default_hearing_range")]
    pub hearing_range: f32,
    /// Preferred flee separation from a threat, in metres.
    #[serde(default = "default_flee_distance")]
    pub flee_distance: f32,
    /// Pursue only while the target is within this range, in metres.
    #[serde(default = "default_pursue_distance")]
    pub pursue_distance: f32,
    /// Seconds without a visual sighting before a predator searches elsewhere.
    #[serde(default = "default_search_after_seconds")]
    pub search_after_seconds: f32,
    /// Radius of each reachable outward search leg, constrained by home bounds.
    #[serde(default = "default_search_radius")]
    pub search_radius: f32,
    /// Reach radius for a catch, in metres.
    #[serde(default = "default_catch_radius")]
    pub catch_radius: f32,
    /// Largest vertical separation a catch accepts, in metres.
    #[serde(default = "default_catch_height")]
    pub catch_height: f32,
    /// Wander destinations are sampled within this radius, in metres.
    #[serde(default = "default_wander_radius")]
    pub wander_radius: f32,
    /// Seconds an idler or a wanderer holds still between destinations.
    #[serde(default = "default_idle_seconds")]
    pub idle_seconds: f32,
    /// True when the agent may open an unlocked door on its route.
    #[serde(default)]
    pub can_open_doors: bool,
    /// Optional world area and feet-height band applied to every route.
    #[serde(default)]
    pub home_bounds: Option<AiHomeBounds>,
    /// Reachable world-space shelters for skittish agents, at most sixteen.
    #[serde(default)]
    pub hide_anchors: Vec<[f32; 3]>,
    /// Hidden hold, in seconds, bounded to `0.1..=60`.
    #[serde(default = "default_hide_seconds")]
    pub hide_seconds: f32,
    /// Optional named looping clip while physically stopped.
    #[serde(default)]
    pub idle_clip: Option<String>,
    /// Optional named looping clip while physically moving.
    #[serde(default)]
    pub move_clip: Option<String>,
}

impl Default for AiDef {
    fn default() -> Self {
        Self {
            behavior: AiBehavior::Idler,
            tasks: Vec::new(),
            senses: Vec::new(),
            receive_alerts: false,
            role: None,
            reacts_to: Vec::new(),
            walk_speed: default_walk_speed(),
            run_speed: default_run_speed(),
            sight_range: default_sight_range(),
            sight_fov_degrees: default_sight_fov(),
            hearing_range: default_hearing_range(),
            flee_distance: default_flee_distance(),
            pursue_distance: default_pursue_distance(),
            search_after_seconds: default_search_after_seconds(),
            search_radius: default_search_radius(),
            catch_radius: default_catch_radius(),
            catch_height: default_catch_height(),
            wander_radius: default_wander_radius(),
            idle_seconds: default_idle_seconds(),
            can_open_doors: false,
            home_bounds: None,
            hide_anchors: Vec::new(),
            hide_seconds: default_hide_seconds(),
            idle_clip: None,
            move_clip: None,
        }
    }
}

impl AiDef {
    /// True when every numeric field is finite and inside its usable range.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let speeds = self.walk_speed.is_finite()
            && self.walk_speed > 0.0
            && self.run_speed.is_finite()
            && self.run_speed > 0.0
            && self.sight_range.is_finite()
            && self.sight_range >= 0.0
            && self.sight_fov_degrees.is_finite()
            && self.sight_fov_degrees >= 0.0
            && self.sight_fov_degrees <= 360.0
            && self.hearing_range.is_finite()
            && self.hearing_range >= 0.0;
        let reactions = self.flee_distance.is_finite()
            && self.flee_distance >= 0.0
            && self.pursue_distance.is_finite()
            && self.pursue_distance >= 0.0
            && self.search_after_seconds.is_finite()
            && (0.25..=120.0).contains(&self.search_after_seconds)
            && self.search_radius.is_finite()
            && (2.0..=128.0).contains(&self.search_radius)
            && self.catch_radius.is_finite()
            && self.catch_radius > 0.0
            && self.catch_height.is_finite()
            && self.catch_height > 0.0
            && self.wander_radius.is_finite()
            && self.wander_radius >= 0.0
            && self.idle_seconds.is_finite()
            && self.idle_seconds >= 0.0;
        let tags = self
            .reacts_to
            .iter()
            .all(|tag| !tag.trim().is_empty() && tag.len() <= 64)
            && self
                .role
                .as_deref()
                .is_none_or(|role| !role.trim().is_empty() && role.len() <= 64);
        let shelter = self.home_bounds.is_none_or(AiHomeBounds::is_valid)
            && self.hide_anchors.len() <= 16
            && self
                .hide_anchors
                .iter()
                .flatten()
                .all(|value| value.is_finite())
            && self.home_bounds.is_none_or(|area| {
                self.hide_anchors
                    .iter()
                    .all(|anchor| area.nav_bounds(0.0).contains(Vec3::from_array(*anchor)))
            })
            && (self.behavior != AiBehavior::Skittish || !self.hide_anchors.is_empty())
            && self.hide_seconds.is_finite()
            && (0.1..=60.0).contains(&self.hide_seconds);
        let clips = [&self.idle_clip, &self.move_clip].iter().all(|clip| {
            clip.as_deref()
                .is_none_or(|name| !name.trim().is_empty() && name.len() <= 128)
        });
        speeds
            && reactions
            && tags
            && shelter
            && clips
            && self.tasks.len() <= tasks::MAX_TASKS
            && self.tasks.iter().all(authoring::TaskRequest::is_valid)
            && self.senses.len() <= 16
            && self.senses.iter().all(authoring::SenseRule::is_valid)
    }

    /// True when `role` is one this agent reacts to.
    #[must_use]
    pub fn reacts_to_role(&self, role: Option<&str>) -> bool {
        let Some(authored_role) = role else {
            return false;
        };
        self.reacts_to.iter().any(|tag| tag == authored_role)
    }
}

const fn default_walk_speed() -> f32 {
    1.0
}
const fn default_run_speed() -> f32 {
    2.0
}
const fn default_sight_range() -> f32 {
    8.0
}
const fn default_sight_fov() -> f32 {
    200.0
}
const fn default_hearing_range() -> f32 {
    6.0
}
const fn default_flee_distance() -> f32 {
    5.0
}
const fn default_pursue_distance() -> f32 {
    12.0
}
const fn default_search_after_seconds() -> f32 {
    8.0
}
const fn default_search_radius() -> f32 {
    12.0
}
const fn default_catch_radius() -> f32 {
    0.45
}
const fn default_catch_height() -> f32 {
    0.8
}
const fn default_wander_radius() -> f32 {
    4.0
}
const fn default_idle_seconds() -> f32 {
    2.5
}
const fn default_hide_seconds() -> f32 {
    8.0
}
