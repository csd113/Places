//! Test Map entry, runtime controls and return to the editable document.

pub(super) mod play_here;
pub(super) mod prepare;
pub(super) mod session;

use super::{
    App,
    ui::{Action, Hit},
};
use crate::game::session::spawn::Pose;

pub(super) const TEST_STOPPED_PREFIX: &str = "Test stopped: ";

impl App {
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
    pub(super) const fn runtime_active(&self) -> bool {
        self.viewport.runtime_active()
    }
    pub(super) const fn runtime_preparing(&self) -> bool {
        self.viewport.runtime_preparing()
    }
    pub(super) fn runtime_message(&self) -> Option<super::playtest::session::MessageView<'_>> {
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
            self.script_status = super::tools::scripting::CheckStatus::Error;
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
