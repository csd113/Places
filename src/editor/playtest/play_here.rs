//! Player Start and Play Here share support and clearance checks. Only the
//! explicit Start command writes authored coordinates.
use crate::editor::{
    App,
    ui::{self, Action, Hit, Paint},
};
use crate::game::{CollisionWorld, Game};

use crate::engine::{assets::AssetCatalog, collision::STEP_EPS, level::LevelDef};
use glam::Vec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum FloorTarget {
    Test,
    Start,
}

fn standing_world(mut level: LevelDef, catalog: &AssetCatalog) -> (Game, Vec3) {
    crate::map_compiler::prepare_level(&mut level, catalog, None);
    // Before native item preparation, conservatively reserve authored movable bounds.
    for prop in &mut level.props {
        if prop.is_physics_movable() {
            prop.physics = None;
            prop.solid = true;
        }
    }
    let eye = crate::game::spawn_position(&level);
    (
        Game::new(
            eye,
            level.spawn.yaw_degrees.to_radians(),
            CollisionWorld::from_level(&level),
        ),
        eye,
    )
}

impl crate::editor::Document {
    pub(in crate::editor) fn apply_player_start(
        &mut self,
        raw: serde_json::Value,
        catalog: &AssetCatalog,
        picked: Option<Vec3>,
    ) -> Result<(), String> {
        let edit = self.prepare_candidate(raw)?;
        let level = edit.level();
        let (world, eye) = standing_world(level.clone(), catalog);
        let feet = Vec3::new(eye.x, eye.y - crate::game::EYE_HEIGHT, eye.z);
        if picked.is_some_and(|hit| (feet.y - hit.y).abs() > STEP_EPS) {
            return Err(
                "This X and Z resolve to another floor. Pick a clear point on the resolved storey."
                    .into(),
            );
        }
        let pose = world
            .play_pose_on_floor(feet, level.spawn.yaw_degrees.to_radians(), 0.0)
            .map_err(|problem| problem.replace("Play here:", "Player Start:"))?;
        if (pose.eye.y - eye.y).abs() > STEP_EPS || !world.standing_floor_supports(feet) {
            return Err("Player Start needs level support under the entire standing body.".into());
        }
        self.commit_candidate(edit)
    }
}

impl App {
    fn play_world(&self) -> Result<Game, String> {
        let level = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .level()
            .clone();
        Ok(standing_world(level, &self.catalog).0)
    }

    pub(in crate::editor) fn aim_player_start(&mut self) -> Result<(), String> {
        let camera = self.viewport.play_camera()?;
        self.set_player_start(None, camera.yaw)
    }

    fn set_player_start(&mut self, picked: Option<Vec3>, yaw: f32) -> Result<(), String> {
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let mut raw = doc.raw().clone();
        let spawn = raw
            .get_mut("spawn")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("This level has no player start.")?;
        if let Some(hit) = picked {
            drop(spawn.insert("x".into(), hit.x.into()));
            drop(spawn.insert("z".into(), hit.z.into()));
        }
        let degrees = yaw.to_degrees().rem_euclid(360.0);
        drop(spawn.insert("yaw_degrees".into(), degrees.into()));
        doc.apply_player_start(raw, &self.catalog, picked)?;
        self.play_floor_pick = None;
        self.changed();
        self.status =
            format!("Player Start  /  clear, facing {degrees:.1} deg. Use Test Map to try it.");
        Ok(())
    }

    pub(in crate::editor) fn play_camera(&mut self) -> Result<(), String> {
        self.play_floor_pick = None;
        let pose = self
            .play_world()?
            .validate_play_pose(self.viewport.play_camera()?)?;
        self.start_play(Some(pose))
    }
    pub(in crate::editor) fn play_floor_click(&mut self, point: [f32; 2]) -> Result<(), String> {
        let camera = self.viewport.play_camera()?;
        if self.play_floor_pick == Some(FloorTarget::Start) {
            let mut floor = self
                .viewport
                .pick_walkable_floor(point)
                .map_err(|reason| format!("Player Start: {reason}"))?;
            if self.view.snap {
                floor.x = (floor.x / self.step).round() * self.step;
                floor.z = (floor.z / self.step).round() * self.step;
                let level = self
                    .document
                    .as_ref()
                    .ok_or("Open a project first.")?
                    .level();
                let surfaces = crate::engine::level::LevelSurfaces::new(level);
                let snapped = surfaces.floor_near(floor.x, floor.z, floor.y).ok_or(
                    "The snapped start is unsupported. Move into the room or turn Snap off.",
                )?;
                if (snapped - floor.y).abs() > crate::engine::collision::PLAYER_STEP_HEIGHT {
                    return Err(
                        "The snap point is on another storey. Move inward or turn Snap off.".into(),
                    );
                }
                floor.y = snapped;
            }
            return self.set_player_start(Some(floor), camera.yaw);
        }
        let floor = self.viewport.play_floor(point)?;
        let pose = self
            .play_world()?
            .play_pose_on_floor(floor, camera.yaw, camera.pitch)?;
        self.play_floor_pick = None;
        self.start_play(Some(pose))
    }
}
pub(in crate::editor) const PANEL: [f32; 4] = [120.0, 71.0, 240.0, 130.0];

pub(in crate::editor) fn draw(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let [left, top, width, _] = PANEL;
    let x = left + 10.0;
    let inner = width - 20.0;
    ui::text_px(v, "Play Here", x, top + 10.0, ui::ACCENT, inner);
    ui::text_px(
        v,
        "This test won't change your map's start point.",
        x,
        top + 25.0,
        ui::INK,
        inner,
    );
    ui::popup_button(
        v,
        hits,
        [x, top + 41.0, inner, 15.0],
        "From camera    Cmd/Ctrl Shift P",
        Action::PlayCamera,
    );
    ui::popup_button(
        v,
        hits,
        [x, top + 62.0, inner, 15.0],
        "Choose a floor in the scene",
        Action::PlayFloor,
    );
    ui::text_px(
        v,
        "The camera needs standing height and room to move.",
        x,
        top + 85.0,
        ui::MUTED,
        inner,
    );
    ui::popup_button(
        v,
        hits,
        [x, top + 107.0, 80.0, 13.0],
        "Cancel / Esc",
        Action::ClosePopup,
    );
}
