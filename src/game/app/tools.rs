//! Native input and physics adapters over the shared map tool state.
use super::{AppState, FrameLoop};
use crate::game::{
    input::Control, multiplayer::horde::Action as HordeAction, session::audio::Handling,
};
use crate::{
    engine::rules::pistol::Trigger,
    game::session::pistol::{self, Cue, ToolInput},
};

impl FrameLoop<'_> {
    pub(super) fn try_death_retry(&mut self) -> bool {
        if !self.gameplay_active()
            || !self.game.can_retry_after_death()
            || !self.input_handler.state().was_pressed(Control::Interact)
        {
            return false;
        }
        self.input_handler.clear_gameplay_inputs();
        self.items.input.invalidate();
        self.items.target = None;
        if self.game.is_horde_guest() {
            self.send_local_horde_action(HordeAction::Retry);
            return true;
        }
        let horde = self.game.entities().has_horde();
        if horde && self.game.entities().living_horde_guests() {
            return true;
        }
        match self.game.retry_after_death() {
            Err(problem) => self.console.write(problem),
            Ok(true) if horde => {
                self.reconcile_gameplay_reset_with_layout(true);
                if self.game.is_running() && self.load_intent.is_none() {
                    self.trace_world("horde_retried");
                }
            }
            Ok(_) => self.reconcile_gameplay_reset(),
        }
        true
    }

    pub(super) fn publish_tool_view(&mut self) {
        if let Err(problem) = self
            .console_runtime
            .player_model
            .publish_tool(self.renderer)
        {
            crate::engine::logging::warn_once("tool-view", format!("Tool view: {problem}"));
        }
    }
    pub(super) fn handle_tool_key(&mut self, event: &sdl3::event::Event) -> bool {
        if !self.window_focused || self.console.is_open() {
            return false;
        }
        let Some(key) = crate::game::input::pressed_key(event) else {
            return false;
        };
        if let Some(action) = pistol::tool_key(self.game, key) {
            self.items.input.push_tool_key(action);
            return true;
        }
        let toggled = key == sdl3::keyboard::Keycode::_1 && self.game.toggle_tool();
        if toggled {
            self.game.cancel_hand_gesture();
            Handling::Tool.play(&mut self.audio.system, None);
        }
        toggled
    }

    pub(super) fn dispatch_tool_click(&mut self, allowed: bool) {
        let mut crowbar_claimed = false;
        while let Some(action) = self.items.input.take_tool_action(allowed) {
            match action {
                ToolInput::ToggleCrowbar | ToolInput::TogglePistol => {
                    let toggled = if action == ToolInput::ToggleCrowbar {
                        self.game.toggle_tool()
                    } else {
                        self.game.toggle_pistol()
                    };
                    if toggled {
                        self.game.cancel_hand_gesture();
                        Handling::Tool.play(&mut self.audio.system, None);
                        if self.game.is_horde_guest() {
                            self.send_local_horde_action(HordeAction::CancelReload);
                        }
                    }
                }
                ToolInput::Reload => {
                    if self.items.world.held().is_none() && self.game.begin_pistol_reload() {
                        self.game.cancel_hand_gesture();
                        if self.game.is_horde_guest() {
                            self.send_local_horde_action(HordeAction::Reload);
                        }
                        self.pistol_sound(Cue::MagazineOut, None);
                    }
                }
                ToolInput::Click { held: _ }
                    if self.game.pistol_equipped() && self.items.world.held().is_none() =>
                {
                    self.dispatch_pistol_click();
                }
                ToolInput::Click { held: _ } if self.game.tool_equipped() => {
                    if !crowbar_claimed {
                        crowbar_claimed = true;
                        self.dispatch_crowbar_click();
                    }
                }
                ToolInput::Click { held } => self.items.input.record_world_click(held),
            }
        }
    }

    fn dispatch_pistol_click(&mut self) {
        let authored = &self.items.authored;
        let runtime = &self.console_runtime;
        let shot = pistol::player_click(self.game, &mut self.items.world, self.renderer, |key| {
            authored
                .iter()
                .find(|(item, _, _)| *item == key)
                .map(|(_, id, _)| id.clone())
                .or_else(|| runtime.given_identity(key).map(|(id, _)| id.to_string()))
        });
        match shot.trigger {
            Trigger::Ignored => (),
            Trigger::Empty => self.pistol_sound(Cue::Empty, None),
            Trigger::Fired => {
                if self.game.is_horde_guest() {
                    self.send_local_horde_action(HordeAction::Pistol);
                }
                self.pistol_sound(Cue::Fire, None);
                if let Some(impact) = &shot.impact {
                    self.pistol_sound(Cue::Impact, Some(impact.position));
                }
            }
        }
        if self.trace.will_record("pistol_click") {
            self.trace.record(
                "pistol_click",
                self.load_generation,
                &serde_json::json!({
                    "trigger": format!("{:?}", shot.trigger),
                    "ammo": self.game.pistol_ammo(),
                    "casing": shot.casing_key,
                    "impact": shot.impact.as_ref().map(|hit| hit.position.to_array()),
                    "entity": shot.impact.as_ref().and_then(|hit| hit.character.as_deref()),
                    "marks": self.renderer.pistol_mark_count(),
                })
                .to_string(),
            );
        }
    }

    fn dispatch_crowbar_click(&mut self) {
        self.synchronize_physical_player();
        let carrying = self.items.world.held().is_some();
        match crate::game::tools::begin_swing(self.game, &mut self.items.world) {
            Ok(true) => {
                self.game.cancel_hand_gesture();
                if carrying {
                    Handling::Release.play(&mut self.audio.system, None);
                }
                self.trace_world("tool_swing");
            }
            Ok(false) => {}
            Err(problem) => {
                self.console.write(problem);
                self.trace_world("tool_drop_blocked");
            }
        }
    }

    pub(super) fn pistol_sound(&mut self, cue: Cue, position: Option<glam::Vec3>) {
        let played = self.audio.play_pistol(cue, position);
        if self.bench.enabled() {
            self.trace.record(
                "pistol_sound",
                self.load_generation,
                &serde_json::json!({ "cue":cue.id(), "played":played }).to_string(),
            );
        }
    }

    pub(super) fn advance_pistol(&mut self) {
        if !self.gameplay_active() || self.gameplay_controls_blocked() {
            return;
        }
        let cues = self.game.advance_pistol();
        if cues.inserted {
            self.pistol_sound(Cue::MagazineIn, None);
        }
        if cues.slide_released {
            self.pistol_sound(Cue::Slide, None);
        }
    }

    pub(super) fn advance_tool_strike(&mut self) {
        if self.game.app_state() != AppState::Playing
            || !self.window_focused
            || self.gameplay_controls_blocked()
            || self.console.is_open()
            || self.load_intent.is_some()
        {
            self.game.cancel_tool_swing();
            return;
        }
        if !self.game.advance_tool_frame() {
            return;
        }
        Handling::Swing.play(&mut self.audio.system, None);
        if self.game.is_horde_guest() {
            self.send_local_horde_action(HordeAction::Crowbar);
            return;
        }
        let authored = &self.items.authored;
        let runtime = &self.console_runtime;
        let result =
            crate::game::tools::strike(self.game, &mut self.items.world, self.renderer, |key| {
                authored
                    .iter()
                    .find(|(item, _, _)| *item == key)
                    .map(|(_, id, _)| id.clone())
                    .or_else(|| runtime.given_identity(key).map(|(id, _)| id.to_string()))
            });
        Handling::play_strike(&mut self.audio.system, result.contact);
        self.trace
            .record("tool_contact", self.load_generation, &result.message);
    }
}
