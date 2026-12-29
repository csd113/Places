//! Test the unsaved scene in the editor. Temporary poses never enter the document.
use super::{
    App,
    ui::{self, Action, Hit, Paint},
};
use crate::game::{CollisionWorld, Game, play_spawn::Pose};

pub(super) const TEST_STOPPED_PREFIX: &str = "Test stopped: ";

impl App {
    fn play_world(&self) -> Result<Game, String> {
        let mut level = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .level()
            .clone();
        crate::map_compiler::prepare_level(&mut level, &self.catalog, None);
        // Before native item preparation, conservatively reserve authored movable props' bounds.
        for prop in &mut level.props {
            if prop.is_physics_movable() {
                prop.physics = None;
                prop.solid = true;
            }
        }
        Ok(Game::new(
            crate::game::spawn_position(&level),
            level.spawn.yaw_degrees.to_radians(),
            CollisionWorld::from_level(&level),
        ))
    }
    pub(super) fn play_camera(&mut self) -> Result<(), String> {
        self.play_floor_pick = false;
        let pose = self
            .play_world()?
            .validate_play_pose(self.viewport.play_camera()?)?;
        self.start_play(Some(pose))
    }
    pub(super) fn play_floor_click(&mut self, point: [f32; 2]) -> Result<(), String> {
        let floor = self.viewport.play_floor(point)?;
        let camera = self.viewport.play_camera()?;
        let pose = self
            .play_world()?
            .play_pose_on_floor(floor, camera.yaw, camera.pitch)?;
        self.play_floor_pick = false;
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
        self.play_floor_pick = false;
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
    pub(super) fn runtime_status(&self) -> Option<&str> {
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
