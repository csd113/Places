//! Runtime adapter for the resident member. The socket owns delivery, the
//! mode owns all clocks and decisions, and presentation uses only a projection.

mod authority;
mod hud;
mod presentation;

use super::{FrameLoop, Instant};
use crate::game::multiplayer::{
    Pose, Role,
    prop_hunt::{Snapshot, State, View},
};
use crate::game::prop_hunt::{Body, World};
use std::time::Duration;

fn pose(game: &crate::game::Game) -> Pose {
    Pose::from_game(
        game,
        crate::game::tools::EquippedTool::Holstered,
        false,
        crate::game::player_model::HandAction::default(),
    )
}

impl FrameLoop<'_> {
    pub(super) fn prop_hunt_active(&self) -> bool {
        self.current_level
            .as_ref()
            .is_some_and(|level| crate::engine::game_mode::prop_hunt(&level.level).is_some())
    }

    fn hunt_stalled(&self) -> bool {
        self.multiplayer
            .hunt
            .received
            .is_none_or(|when| when.elapsed() >= Duration::from_secs(2))
    }

    pub(super) fn prop_hunt_locked(&self) -> bool {
        self.prop_hunt_active()
            && (self.load_intent.is_some()
                || self.shared_role().is_none()
                || self.hunt_stalled()
                || !self.multiplayer.hunt.frame.can_move())
    }

    pub(super) fn prop_hunt_concealed(&self) -> bool {
        self.prop_hunt_active()
            && (self.load_intent.is_some()
                || self.shared_role().is_none()
                || self.hunt_stalled()
                || self.multiplayer.hunt.frame.concealed())
    }

    pub(super) fn prop_hunt_reset(&mut self) {
        let state = &mut self.multiplayer.hunt;
        if state.received.is_some() || state.local.is_some() {
            state.avatars.clear(self.renderer);
            state.humans.clear(self.renderer);
            self.game.clear_disguise();
            self.input_handler.clear_gameplay_inputs();
        }
        *state = State::default();
    }

    fn hunt_problem(&mut self, error: String) {
        if self.multiplayer.host.is_some() {
            self.stop_local_host();
            self.ui_state.set_status(error, true);
        } else {
            self.local_gameplay_error(error);
        }
    }

    pub(super) fn prop_hunt_tick(&mut self) {
        if !self.prop_hunt_active() || self.load_intent.is_some() {
            return;
        }
        let result = match self.shared_role() {
            Some(Role::Host) => self.advance_hunt_host(),
            Some(Role::Guest) => self.receive_hunt_state(),
            None => return,
        };
        if let Err(error) = result {
            self.hunt_problem(error);
        }
    }

    fn receive_hunt_state(&mut self) -> Result<(), String> {
        let Some(session) = &self.multiplayer.session else {
            return Ok(());
        };
        let Some((member, epoch, host_epoch, frame)) = session.take_hunt() else {
            if self
                .multiplayer
                .hunt
                .received
                .is_some_and(|last| last.elapsed() >= Duration::from_secs(10))
            {
                return Err("Prop Hunt stopped receiving the host's match clock".into());
            }
            return Ok(());
        };
        if self.shared_live_member() != Some(&member)
            || epoch != self.multiplayer.world.local_epoch
            || !session
                .peer_visit()
                .is_some_and(|visit| visit.matches(&member, host_epoch))
            || frame.serial <= self.multiplayer.hunt.frame.serial
            || frame.round < self.multiplayer.hunt.frame.round
        {
            return Ok(());
        }
        self.apply_hunt_state(frame)
    }

    fn apply_hunt_state(&mut self, frame: Snapshot) -> Result<(), String> {
        let loaded = self
            .current_level
            .as_ref()
            .ok_or("No Prop Hunt map is loaded")?;
        let forms = loaded
            .prop_hunt
            .as_deref()
            .ok_or("Prop Hunt models are unavailable")?;
        if frame
            .visible
            .into_iter()
            .flatten()
            .filter_map(|a| a.placement)
            .any(|id| forms.get(id).is_none())
        {
            return Err("Prop Hunt received a model outside the allowed map placements".into());
        }
        let state = &mut self.multiplayer.hunt;
        let previous = state.frame;
        let reset_inputs = frame.round != previous.round
            || frame.can_move() != previous.can_move()
            || state.received.is_none();
        if reset_inputs || frame.phase != previous.phase {
            if !reset_inputs && frame.can_move() {
                // A Prop can keep walking through the release. An edge
                // captured during setup cannot act on the new hunt token.
                self.input_handler.state_mut().clear_presses();
            } else {
                self.input_handler.clear_gameplay_inputs();
            }
            self.game.interact_pressed = false;
            self.game.interact_latched = true;
        }
        if let View::Player {
            team: _,
            body,
            pitch,
            correction,
        } = frame.view
        {
            let respawn = previous.round != frame.round || state.local.is_none();
            let corrected = !matches!(previous.view,View::Player { correction:old, body:_, pitch:_, team:_ } if old == correction);
            let changed = state.local.and_then(|actor| actor.disguise) != body.placement;
            if body
                .placement
                .is_some_and(|index| forms.get(index).is_none())
            {
                return Err("Prop Hunt assigned an unavailable model".into());
            }
            if respawn {
                self.game.clear_disguise();
                let [x, y, z] = body.feet;
                self.game.clear_run_state(
                    glam::Vec3::new(x, y + crate::game::EYE_HEIGHT, z),
                    body.yaw,
                    true,
                );
                self.game.reseed_trigger_inside();
            }
            if respawn || changed || corrected {
                let next = body.body(0, pitch);
                place(self.game, next);
                if respawn || changed {
                    self.game.apply_disguise(forms, body.placement)?;
                }
                state.local = Some(next);
            }
        } else if state.local.take().is_some() {
            self.game.clear_disguise();
            let _released = self.items.world.release_held_for_reset();
            state.avatars.clear(self.renderer);
            state.humans.clear(self.renderer);
        }
        state.frame = frame;
        state.received = Some(Instant::now());
        Ok(())
    }

    pub(super) fn prop_hunt_sync(&mut self) {
        if !self.prop_hunt_active() || self.load_intent.is_some() {
            return;
        }
        if let Err(error) = self.check_hunt_motion() {
            self.hunt_problem(error);
        }
    }

    fn check_hunt_motion(&mut self) -> Result<(), String> {
        let Some(role) = self.shared_role() else {
            return Ok(());
        };
        if !self.prop_hunt_locked()
            && let Some(previous) = self.multiplayer.hunt.local
        {
            let current = Body {
                slot: 0,
                feet: [
                    self.game.player_position.x,
                    self.game.feet_y(),
                    self.game.player_position.z,
                ],
                yaw: self.game.player_yaw.rem_euclid(std::f32::consts::TAU),
                pitch: self.game.player_pitch,
                disguise: previous.disguise,
            };
            let accepted = match role {
                Role::Host => self.accept_local_hunt_motion()?,
                Role::Guest => {
                    let Some(loaded) = self.current_level.as_ref() else {
                        return Ok(());
                    };
                    let forms = loaded
                        .prop_hunt
                        .as_deref()
                        .ok_or("Missing Prop Hunt models")?;
                    let bodies = self.multiplayer.hunt.visible_bodies();
                    let world = World {
                        game: self.game,
                        items: &self.items.world,
                        forms,
                        players: &bodies,
                    };
                    world.can_move(previous, current)
                }
            };
            if accepted {
                self.multiplayer.hunt.local = Some(current);
            } else {
                place(self.game, previous);
            }
        }
        if role == Role::Guest
            && let Some(loaded) = self.current_level.as_ref()
            && let Some(session) = &self.multiplayer.session
            && self.multiplayer.world.guest_can_play()
            && !self.multiplayer.join_waiting_for_world()
            && self.multiplayer.presence.peer.is_some()
        {
            let revision = self
                .checkpoints
                .live_revision
                .as_ref()
                .ok_or("Shared map revision unavailable")?;
            if !self
                .multiplayer
                .presence
                .matches_world(&loaded.entry.path, revision)
            {
                return Err("Prop Hunt ended because the shared package changed".into());
            }
            session.share_pose(
                &loaded.entry.id,
                pose(self.game),
                self.multiplayer.hunt.frame.token(),
            );
        }
        Ok(())
    }
}

fn place(game: &mut crate::game::Game, body: Body) {
    let [x, y, z] = body.feet;
    game.player_position.x = x;
    game.player_position.z = z;
    game.step_eye_lag = 0.0;
    game.set_feet_y(y);
    game.player_yaw = body.yaw;
    game.player_pitch = body.pitch;
    game.horizontal_velocity = glam::Vec2::ZERO;
    game.vertical_velocity = 0.0;
    game.last_command_velocity = glam::Vec3::ZERO;
    game.vertical_accumulator = 0.0;
    game.movement_accumulator = 0.0_f64;
    game.movement_input = crate::game::input::InputState::default();
    game.locomotion = crate::engine::scene::LocomotionSnapshot::default();
    game.refresh_ground_support();
    // Support probing may snap sub-millimetre floor contacts. Preserve
    // the exact accepted feet for a locked spawn acknowledgement.
    game.set_feet_y(y);
}
