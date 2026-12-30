//! Draft one team pose at a time. A click or a field change prepares a single
//! candidate. Motion does not compile collision or change authored coordinates.
use super::{App, Edit};
use crate::editor::document::PreparedEdit;
use crate::engine::{
    collision::{PLAYER_HEIGHT, PLAYER_RADIUS, STEP_EPS},
    game_mode,
    level::{LevelDef, SpawnDef, WalkableFloor},
    spatial::Aabb,
};
use glam::Vec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Team {
    Hunter,
    Prop,
}

impl Team {
    pub(in crate::editor) const fn key(self) -> &'static str {
        match self {
            Self::Hunter => "hunters",
            Self::Prop => "props",
        }
    }

    pub(in crate::editor) const fn label(self) -> &'static str {
        match self {
            Self::Hunter => "Hunter",
            Self::Prop => "Prop",
        }
    }

    pub(in crate::editor) fn poses(self, level: &LevelDef) -> &[SpawnDef] {
        level.prop_hunt.as_ref().map_or(&[], |starts| match self {
            Self::Hunter => starts.hunters.as_slice(),
            Self::Prop => starts.props.as_slice(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct Slot {
    pub team: Team,
    pub index: usize,
}

impl Slot {
    pub(super) fn target(self) -> String {
        format!("prop_hunt.{}.{}", self.team.key(), self.index)
    }

    pub(in crate::editor) fn pose(self, level: &LevelDef) -> Option<&SpawnDef> {
        self.team.poses(level).get(self.index)
    }

    pub(in crate::editor) fn label(self) -> String {
        format!("{} {}", self.team.label(), self.index.saturating_add(1))
    }
}

pub(in crate::editor) struct Start {
    pub slot: Slot,
    pub pose: SpawnDef,
    pub picking: bool,
    pub error: Option<String>,
    picked: Option<Vec3>,
    feet: Option<Vec3>,
    pub framed: bool,
    edit: Option<PreparedEdit>,
}

impl Start {
    pub(super) fn open(app: &mut App, slot: Slot) -> Result<Self, String> {
        let level = app.document.as_ref().ok_or("Open a map.")?.level();
        let previous = slot.pose(level);
        let [x, _, z] = app.viewport.target();
        let pose = previous.cloned().unwrap_or(SpawnDef {
            x,
            z,
            yaw_degrees: 0.0,
        });
        let mut start = Self {
            feet: None,
            framed: false,
            slot,
            pose,
            picking: previous.is_none(),
            picked: None,
            edit: None,
            error: None,
        };
        let frame = previous.is_some();
        start.preview(app);
        if frame {
            start.frame(app);
        }
        Ok(start)
    }

    fn candidate(&mut self, app: &App) -> Result<PreparedEdit, String> {
        let doc = app.document.as_ref().ok_or("Open a map.")?;
        let edit = doc.hunt_candidate(Edit::Start(self.slot, Some(&self.pose)))?;
        app.check_focused_edit(edit.raw())?;
        let mut level = edit.level().clone();
        crate::map_compiler::prepare_level(&mut level, &app.catalog, None);
        let y = WalkableFloor::from_level(&level)
            .placement_height_at(self.pose.x, self.pose.z)
            .ok_or("Choose a walkable floor under this start.")?;
        if self
            .picked
            .is_some_and(|point| (y - point.y).abs() > STEP_EPS)
        {
            return Err(
                "These X/Z coordinates resolve to another floor. Pick an unobstructed floor."
                    .into(),
            );
        }
        self.feet = Some(Vec3::new(self.pose.x, y, self.pose.z));
        game_mode::validate_starts(&level)?;
        Ok(edit)
    }

    pub(super) fn preview(&mut self, app: &mut App) {
        self.edit = None;
        self.feet = self.picked;
        self.error = match self.candidate(app) {
            Ok(edit) => {
                self.edit = Some(edit);
                None
            }
            Err(message) => Some(message),
        };
        self.guide(app);
    }

    pub(super) fn move_to(&mut self, app: &mut App, point: Option<Vec3>) {
        self.picked = point;
        if let Some(hit) = point {
            self.pose.x = hit.x;
            self.pose.z = hit.z;
        }
        self.picking = false;
        self.preview(app);
    }

    pub(super) fn turn(&mut self, app: &mut App, right: bool) {
        self.pose.yaw_degrees =
            (self.pose.yaw_degrees + if right { 15.0 } else { -15.0 }).rem_euclid(360.0);
        self.preview(app);
    }

    fn bounds(feet: Vec3) -> Aabb {
        Aabb {
            min: [feet.x - PLAYER_RADIUS, feet.y, feet.z - PLAYER_RADIUS],
            max: [
                feet.x + PLAYER_RADIUS,
                feet.y + PLAYER_HEIGHT,
                feet.z + PLAYER_RADIUS,
            ],
        }
    }

    pub(in crate::editor) const fn can_frame(&self) -> bool {
        self.framed || self.feet.is_some()
    }

    pub(super) fn frame(&mut self, app: &mut App) {
        if self.framed {
            app.viewport.end_room_preview(true);
            self.framed = false;
        } else if let Some(feet) = self.feet {
            app.viewport.begin_room_preview(Self::bounds(feet));
            self.framed = true;
        }
        self.guide(app);
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "The direction triangle uses finite world-space player and heading offsets."
    )]
    fn guide(&self, app: &mut App) {
        let Some(feet) = self.feet else {
            app.viewport.highlight(None, &[]);
            return;
        };
        let yaw = self.pose.yaw_degrees.to_radians();
        let forward = Vec3::new(yaw.sin(), 0.0, -yaw.cos());
        let side = forward.cross(Vec3::Y) * 0.22;
        let base = feet + Vec3::Y * 0.04;
        let arrow = [[
            (base + side).to_array(),
            (base - side).to_array(),
            (base + forward * 1.05).to_array(),
        ]];
        if self.error.is_none() {
            app.viewport
                .highlight_placement(Some(feet), Some(Self::bounds(feet)), &arrow);
        } else {
            app.viewport.highlight(Some(Self::bounds(feet)), &arrow);
        }
    }

    pub(super) fn apply(&mut self, app: &mut App) -> Result<(), String> {
        let edit = self
            .edit
            .take()
            .ok_or("Resolve the start warning before applying.")?;
        let result = app.commit_hunt(edit);
        if result.is_err() {
            self.preview(app);
        }
        result
    }
}

impl App {
    pub(in crate::editor) fn clear_prop_hunt_preview(&mut self) {
        self.viewport.end_room_preview(true);
        self.viewport.highlight(None, &[]);
    }
}
