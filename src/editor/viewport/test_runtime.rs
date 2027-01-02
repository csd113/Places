//! Transient runtime ownership beside the existing renderer and preparation worker.
use std::time::Instant;

use super::{EditorPreview, Viewport};
use crate::editor::{playtest::prepare::PreparedTest, playtest::session::Session};
use crate::engine::{audio::AudioSystem, level::LevelDef};
use crate::game::session::spawn::Pose;

pub(in crate::editor) enum TestReturn {
    NotRunning,
    KeptEditorScene,
    RestoreEditorScene,
}

#[derive(Default)]
pub(super) struct Testing {
    pub(super) requested: Option<Instant>,
    pub(super) pose: Option<Pose>,
    pub(super) pending: Option<Box<(PreparedTest, LevelDef)>>,
    pub(super) session: Option<Box<Session>>,
    pub(super) failure: Option<String>,
    pub(super) metrics: serde_json::Value,
    editor_metrics: Option<serde_json::Value>,
    progress: String,
    trace: Option<String>,
}

impl Viewport {
    pub fn start_test(&mut self, level: LevelDef, pose: Option<Pose>) {
        self.cancel_navigation();
        super::clear_admission_error(&mut self.preview_metrics);
        self.worker.cancel();
        self.renderer.cancel_prepared_install();
        self.uploading = false;
        self.pending_preview = None;
        self.requested = None;
        if self.editor_preview == EditorPreview::Draft {
            self.play_mesh = None;
        }
        let editor_metrics = self
            .play_mesh
            .as_ref()
            .map(|_| self.preview_metrics.clone());
        self.testing = Testing {
            editor_metrics,
            requested: Some(Instant::now()),
            progress: "Preparing private gameplay snapshot".into(),
            pose,
            ..Testing::default()
        };
        self.worker.request(level, super::Preview::Test, None);
    }

    pub const fn runtime_active(&self) -> bool {
        self.testing.session.is_some()
    }
    pub fn runtime_cinematic(&self) -> bool {
        self.testing
            .session
            .as_deref()
            .is_some_and(crate::editor::playtest::session::Session::cinematic_controls_blocked)
    }
    pub const fn runtime_preparing(&self) -> bool {
        self.testing.requested.is_some() && self.testing.session.is_none()
    }
    pub fn runtime_encounter_prompt(&self) -> Option<String> {
        self.testing
            .session
            .as_ref()
            .and_then(|session| session.encounter_prompt())
    }
    pub(in crate::editor) fn runtime_logic(&self) -> Option<(usize, Vec<String>)> {
        self.testing.session.as_ref()?.logic_page()
    }
    pub(in crate::editor) fn runtime_horde_status(&self) -> Option<String> {
        self.testing
            .session
            .as_ref()
            .and_then(|session| session.horde_status())
    }
    pub(in crate::editor) fn runtime_horde_reward_prompt(&self) -> Option<&str> {
        self.testing.session.as_ref()?.reward_prompt()
    }
    pub(in crate::editor) fn runtime_horde_purchase_message(&self) -> Option<&'static str> {
        self.testing.session.as_ref()?.horde_purchase_message()
    }
    pub fn runtime_health(
        &self,
    ) -> Option<(
        crate::engine::health::HealthState,
        crate::engine::health::HealthSettings,
    )> {
        self.testing
            .session
            .as_ref()
            .map(|session| session.player_health())
    }
    pub fn runtime_flashlight_status(&self) -> Option<&'static str> {
        self.testing
            .session
            .as_ref()
            .and_then(|session| session.flashlight_status())
    }
    pub fn runtime_pistol_ammo(&self) -> Option<crate::engine::rules::pistol::AmmoReadout> {
        self.testing
            .session
            .as_ref()
            .and_then(|session| session.pistol_ammo())
    }
    pub fn runtime_status(&self) -> Option<&str> {
        self.testing
            .failure
            .as_deref()
            .or_else(|| {
                self.testing
                    .session
                    .as_ref()
                    .map(|session| session.status())
            })
            .or_else(|| {
                self.runtime_preparing()
                    .then_some(self.testing.progress.as_str())
            })
    }
    pub fn runtime_message(&self) -> Option<crate::editor::playtest::session::MessageView<'_>> {
        self.testing
            .session
            .as_ref()
            .and_then(|session| session.message_view())
    }
    pub fn runtime_close_cinematic(&mut self) -> bool {
        self.testing
            .session
            .as_mut()
            .is_some_and(|session| session.close_cinematic())
    }
    pub fn runtime_subtitles(&self) -> Option<(&str, &[String])> {
        self.testing
            .session
            .as_ref()
            .and_then(|session| session.subtitles())
    }
    pub fn runtime_warning(&self) -> Option<&str> {
        self.testing
            .session
            .as_ref()
            .map(|session| session.warning())
            .or_else(|| {
                self.testing
                    .pending
                    .as_ref()
                    .map(|pending| pending.0.warning.as_str())
            })
    }
    pub fn runtime_trace(&self) -> Option<&str> {
        self.testing.trace.as_deref()
    }
    pub fn runtime_snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "active":self.runtime_active(), "preparing":self.runtime_preparing(),
            "status":self.runtime_status(), "metrics":self.testing.metrics,
            "progress":self.worker.progress.label(),
            "session":self.testing.session.as_ref().map(|session|session.snapshot()),
            "policy":"private unsaved snapshot; same editor window; no package or profile"
        })
    }
    pub(in crate::editor) fn verification_respawn_speech(
        &mut self,
        modal: bool,
    ) -> Result<(), String> {
        self.testing
            .session
            .as_mut()
            .ok_or("Respawn speech verification needs an active Quick Test")?
            .verification_respawn_speech(modal)
    }
    pub fn runtime_event(&mut self, event: &sdl3::event::Event, audio: &mut AudioSystem) {
        if self.testing.failure.is_none()
            && let Some(session) = &mut self.testing.session
        {
            session.event(event, audio);
        }
    }
    pub const fn take_runtime_failure(&mut self) -> Option<String> {
        self.testing.failure.take()
    }

    pub(super) fn advance_test(&mut self, delta: f32, audio: &mut AudioSystem) {
        if self.testing.failure.is_some() {
            return;
        }
        if self.runtime_preparing() {
            self.testing.progress = self.worker.progress.label();
            if let Some(error) = self.worker.error() {
                self.testing.failure = Some(error.into());
                return;
            }
            if !self.uploading
                && let Some(pending) = self.testing.pending.take()
            {
                let (prepared, level) = *pending;
                match Session::new(
                    prepared,
                    &level,
                    self.testing.pose.take(),
                    &mut self.renderer,
                    audio,
                ) {
                    Ok(session) => {
                        let startup_ms = self
                            .testing
                            .requested
                            .take()
                            .map(|time| time.elapsed().as_secs_f64() * 1_000.0_f64);
                        self.testing.metrics = serde_json::json!({"startup_ms":startup_ms});
                        self.testing.session = Some(Box::new(session));
                    }
                    Err(error) => self.testing.failure = Some(error),
                }
            }
        }
        if let Some(session) = &mut self.testing.session
            && let Err(error) = session.update(delta, &mut self.renderer, audio)
        {
            self.testing.failure = Some(error);
        }
    }

    pub fn stop_test(&mut self, audio: &mut AudioSystem) -> TestReturn {
        if !self.runtime_active() && !self.runtime_preparing() {
            return TestReturn::NotRunning;
        }
        let started = Instant::now();
        let snapshot = self.testing.session.take().map(|mut session| {
            self.testing.trace = Some(session.trace());
            session.retire_player_model(&mut self.renderer);
            session.stop(audio);
            session.snapshot()
        });
        audio.clear_world();
        self.testing.pending = None;
        self.testing.requested = None;
        self.testing.pose = None;
        self.testing.failure = None;
        self.worker.cancel();
        // Quick Test borrows the shared editor renderer. Restore the editor's
        // own Standard/High baseline; no player preference was written.
        self.renderer.set_visual_style(0.0, 0.0);
        self.renderer.set_texture_filtering("high");
        self.renderer.abort_graphics_request();
        self.uploading = false;
        self.pending_preview = None;
        let outcome = if self.play_mesh.is_some() {
            if let Some(metrics) = self.testing.editor_metrics.take() {
                self.preview_metrics = metrics;
            }
            TestReturn::KeptEditorScene
        } else {
            // A cancelled Test can still have the last Draft's stamp.
            // Restore must install geometry after this unload.
            self.published = None;
            self.renderer.unload_level();
            let _cleared = self.renderer.set_flashlight(None);
            self.renderer.set_editor_ui();
            self.testing.editor_metrics = None;
            TestReturn::RestoreEditorScene
        };
        self.cancel_navigation();
        let startup = self.testing.metrics.get("startup_ms").cloned();
        self.testing.metrics = serde_json::json!({"startup_ms":startup,"stop_handler_ms":started.elapsed().as_secs_f64()*1_000.0_f64,"last_session":snapshot});
        outcome
    }
}
