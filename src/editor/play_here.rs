//! Player Start and Play Here share support and clearance checks. Only the
//! explicit Start command writes authored coordinates.
use super::{
    App,
    ui::{self, Action, Hit, Paint},
};
use crate::game::{CollisionWorld, Game, play_spawn::Pose};

pub(super) const TEST_STOPPED_PREFIX: &str = "Test stopped: ";

use crate::engine::{assets::AssetCatalog, collision::STEP_EPS, level::LevelDef};
use glam::Vec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FloorTarget {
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

impl super::Document {
    pub(super) fn apply_player_start(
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

    pub(super) fn aim_player_start(&mut self) -> Result<(), String> {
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

    pub(super) fn play_camera(&mut self) -> Result<(), String> {
        self.play_floor_pick = None;
        let pose = self
            .play_world()?
            .validate_play_pose(self.viewport.play_camera()?)?;
        self.start_play(Some(pose))
    }
    pub(super) fn play_floor_click(&mut self, point: [f32; 2]) -> Result<(), String> {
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
    pub(super) fn start_play(&mut self, pose: Option<Pose>) -> Result<(), String> {
        if self.compile.is_some() || self.runtime_active() || self.runtime_preparing() {
            return Err("A build or test is already running".into());
        }
        if self.navigation.is_baking() || self.safety_job.is_some() {
            return Err("Finish the current navigation or safety check before testing.".into());
        }
        let document = self.document.as_ref().ok_or("Open a project first")?;
        let level = document.level_with_scripts()?;
        self.retire_construction();
        self.translation = None;
        self.play_floor_pick = None;
        self.preview_audio.clear_world();
        self.sound_preview_until = None;
        self.viewport.start_test(level, pose);
        self.popup = None;
        self.ui_focus = None;
        self.status = "Preparing first-person test in this editor".into();
        Ok(())
    }
}
pub(super) const PANEL: [f32; 4] = [120.0, 71.0, 240.0, 130.0];

pub(super) fn draw(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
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

impl App {
    pub(super) const fn runtime_active(&self) -> bool {
        self.viewport.runtime_active()
    }
    pub(super) const fn runtime_preparing(&self) -> bool {
        self.viewport.runtime_preparing()
    }
    pub(super) fn runtime_message(&self) -> Option<super::test_session::MessageView<'_>> {
        self.viewport.runtime_message()
    }
    pub(super) fn runtime_warning(&self) -> Option<&str> {
        self.viewport.runtime_warning()
    }
    pub(super) fn runtime_dead(&self) -> bool {
        self.viewport
            .runtime_health()
            .is_some_and(|(health, settings)| settings.enabled && health.is_dead())
    }
    pub(super) fn runtime_status(&self) -> Option<&str> {
        if self.runtime_active() {
            if self.runtime_dead() {
                return Some("Health depleted. Press Esc to return to editing.");
            }
            if self.viewport.runtime_cinematic() {
                return Some("Cinematic playing. Movement paused.");
            }
            return Some(
                self.viewport
                    .runtime_status()
                    .filter(|status| !status.is_empty())
                    .unwrap_or("Test Map active. F1 for a hint. Esc to return."),
            );
        }
        self.viewport.runtime_status()
    }
    pub(super) fn stop_runtime(&mut self) {
        match self.viewport.stop_test(&mut self.preview_audio) {
            super::viewport::TestReturn::NotRunning => return,
            super::viewport::TestReturn::KeptEditorScene => {}
            super::viewport::TestReturn::RestoreEditorScene => {
                if let Some(document) = &self.document {
                    self.viewport.rebuild(document.level());
                }
            }
        }
        self.ui_focus = None;
        self.status = "Returned to editing. Test changes discarded; unsaved edits retained.".into();
    }
    pub(super) fn poll_runtime(&mut self) {
        if let Some(error) = self.viewport.take_runtime_failure().or_else(|| {
            (self.runtime_preparing() || self.runtime_active())
                .then(|| self.viewport.status().map(str::to_owned))
                .flatten()
        }) {
            self.stop_runtime();
            self.status = format!("{TEST_STOPPED_PREFIX}{error}");
            self.script_feedback.clone_from(&self.status);
            self.script_status = super::scripting::CheckStatus::Error;
        }
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only Escape, focus loss and visible test controls have editor meaning during a runtime session."
    )]
    pub(super) fn runtime_event(
        &mut self,
        event: &sdl3::event::Event,
        window: &sdl3::video::Window,
        hits: &[Hit],
    ) -> bool {
        use sdl3::{
            event::{Event, WindowEvent},
            keyboard::Keycode,
            mouse::MouseButton,
        };
        if !self.runtime_active() && !self.runtime_preparing() {
            return false;
        }
        match event {
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                ..
            } => {
                if !self.viewport.runtime_close_cinematic() {
                    self.stop_runtime();
                }
            }
            Event::Window {
                win_event: WindowEvent::FocusLost | WindowEvent::Hidden | WindowEvent::Minimized,
                ..
            } => self.stop_runtime(),
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if let Some(point) = super::input::ui_point(window, [*x, *y])
                    && hits.iter().any(|hit| {
                        hit.contains(point) && matches!(hit.action, Action::Stop | Action::Cancel)
                    })
                {
                    self.stop_runtime();
                } else {
                    self.viewport.runtime_event(event, &mut self.preview_audio);
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::F12),
                repeat: false,
                ..
            } => self.request_capture(),
            _ => self.viewport.runtime_event(event, &mut self.preview_audio),
        }
        true
    }
}
