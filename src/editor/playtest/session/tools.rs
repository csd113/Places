//! Embedded testing shares inventory, swing timing and contact resolution.
use super::Session;
use crate::engine::{
    audio::AudioSystem, render::Renderer, rules::pistol::Trigger, scene::GestureKind,
};
use crate::game::session::audio::Handling;
use crate::game::session::pistol::{self, Cue, ToolInput};
use sdl3::{event::Event, keyboard::Keycode, mouse::MouseButton};

impl Session {
    pub(super) fn dispatch_mouse_actions(
        &mut self,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
    ) {
        if self.gameplay_controls_blocked() {
            self.tool_actions.clear();
            return;
        }
        if self.pistol_reset != self.game.reset_count() {
            self.pistol_reset = self.game.reset_count();
            self.pistol.reset(renderer, &mut self.physics.world);
        }
        let world_audio = &mut self.audio;
        self.pistol.collect(&mut self.game, renderer, |position| {
            let _played = world_audio.play_pistol(audio, Cue::Pickup, Some(position));
        });
        let mut ordinary_click = false;
        while let Some(action) = self.tool_actions.pop_front() {
            match action {
                ToolInput::ToggleCrowbar | ToolInput::TogglePistol => {
                    let toggled = if action == ToolInput::ToggleCrowbar {
                        self.game.toggle_tool()
                    } else {
                        self.game.toggle_pistol()
                    };
                    if toggled {
                        self.game.cancel_hand_gesture();
                        Handling::Tool.play(audio, None);
                    }
                }
                ToolInput::Reload => {
                    if self.physics.world.held().is_none() && self.game.begin_pistol_reload() {
                        self.game.cancel_hand_gesture();
                        let _played = self.audio.play_pistol(audio, Cue::MagazineOut, None);
                    }
                }
                ToolInput::Click { held: _ }
                    if self.game.pistol_equipped() && self.physics.world.held().is_none() =>
                {
                    self.dispatch_pistol_mouse(renderer, audio);
                }
                ToolInput::Click { held: _ } if !ordinary_click => {
                    ordinary_click = true;
                    self.dispatch_ordinary_mouse(audio);
                }
                ToolInput::Click { held: _ } => (),
            }
        }
        let cues = self.game.advance_pistol();
        if cues.inserted {
            let _played = self.audio.play_pistol(audio, Cue::MagazineIn, None);
        }
        if cues.slide_released {
            let _played = self.audio.play_pistol(audio, Cue::Slide, None);
        }
    }

    fn dispatch_pistol_mouse(&mut self, renderer: &mut Renderer, audio: &mut AudioSystem) {
        let authored = &self.physics.authored;
        let shot = pistol::player_click(&mut self.game, &mut self.physics.world, renderer, |key| {
            authored
                .iter()
                .find(|(item, _, _)| *item == key)
                .map(|(_, id, _)| id.clone())
        });
        match shot.trigger {
            Trigger::Ignored => (),
            Trigger::Empty => {
                let _played = self.audio.play_pistol(audio, Cue::Empty, None);
            }
            Trigger::Fired => {
                let _played = self.audio.play_pistol(audio, Cue::Fire, None);
            }
        }
        if let Some(impact) = shot.impact {
            let _played = self
                .audio
                .play_pistol(audio, Cue::Impact, Some(impact.position));
        }
    }

    fn dispatch_ordinary_mouse(&mut self, audio: &mut AudioSystem) {
        if self.game.tool_equipped() {
            self.dispatch_tool_mouse(audio);
        } else if self.physics.world.held().is_some() {
            self.status = if self.game.throw_carried_item(&mut self.physics.world) {
                self.game.release_gesture(GestureKind::Throw);
                Handling::Throw.play(audio, None);
                "Threw held item".into()
            } else {
                "Throw blocked: move the item clear".into()
            };
        }
    }
    pub(super) fn observe_tool_event(&mut self, event: &Event, audio: &mut AudioSystem) -> bool {
        if matches!(
            event,
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                timestamp: _,
                window_id: _,
                which: _,
                clicks: _,
                x: _,
                y: _
            }
        ) {
            self.attack_down = false;
        }
        if self.gameplay_controls_blocked() {
            return false;
        }
        let Some(key) = crate::game::input::pressed_key(event) else {
            return false;
        };
        if let Some(action) = pistol::tool_key(&self.game, key) {
            self.tool_actions.push_back(action);
            return true;
        }
        let toggled = key == Keycode::_1 && self.game.toggle_tool();
        if toggled {
            self.game.cancel_hand_gesture();
            Handling::Tool.play(audio, None);
        }
        toggled
    }

    fn dispatch_tool_mouse(&mut self, audio: &mut AudioSystem) {
        let carrying = self.physics.world.held().is_some();
        match crate::game::tools::begin_swing(&mut self.game, &mut self.physics.world) {
            Ok(true) => {
                self.game.cancel_hand_gesture();
                if carrying {
                    Handling::Release.play(audio, None);
                }
                self.status = "Crowbar swing".into();
            }
            Ok(false) => {}
            Err(problem) => self.status = problem,
        }
    }

    pub(super) fn advance_tool_strike(&mut self, renderer: &Renderer, audio: &mut AudioSystem) {
        if self.gameplay_controls_blocked() {
            self.game.cancel_tool_swing();
            return;
        }
        if !self.game.advance_tool_frame() {
            return;
        }
        let authored = &self.physics.authored;
        Handling::Swing.play(audio, None);
        let result =
            crate::game::tools::strike(&mut self.game, &mut self.physics.world, renderer, |key| {
                authored
                    .iter()
                    .find(|(body, _, _)| *body == key)
                    .map(|(_, id, _)| id.clone())
            });
        Handling::play_strike(audio, result.contact);
        self.status = result.message;
    }
}
