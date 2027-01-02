//! Native hooks for the LAN Horde projection and host simulation clock.

use super::super::{AppState, FrameLoop, Instant, item_runtime::InteractionTarget};
use crate::engine::entities::horde::{Offer, PurchaseNotice};
use crate::engine::{health::DamageTiming, rules::pistol};
use crate::game::multiplayer::{
    Command, PeerPose, Role,
    horde::{Action, Intent, PendingDoor, Scene},
    shared_world::Aim,
};
use crate::game::session::audio::Handling;
use crate::game::ui::horde;
use std::num::NonZeroU64;

impl FrameLoop<'_> {
    pub(in crate::game::app) fn local_horde_diagnostic(&self) -> serde_json::Value {
        if let Some(scene) = &self.multiplayer.horde_scene {
            return scene.diagnostic();
        }
        let mut diagnostic = self.game.entities().horde_snapshot();
        if let Some(fields) = diagnostic.as_object_mut() {
            drop(fields.insert(
                "peer".into(),
                serde_json::json!(self.game.entities().horde_peer_status()),
            ));
            let boards: Vec<_> = self.game.barricades.board_keys().map(|key| {
                serde_json::json!({"key": key, "loose": self.items.world.loose_mount_pose(key)})
            }).collect();
            drop(fields.insert("boards".into(), serde_json::json!(boards)));
        }
        diagnostic
    }

    pub(in crate::game::app) fn append_local_horde_hud(&mut self) {
        let (status, message) = if let Some(scene) = &self.multiplayer.horde_scene {
            (
                Some(horde::round_label(
                    scene.state.round_status(),
                    scene.peer.points,
                )),
                scene.peer.notice.map(PurchaseNotice::message),
            )
        } else {
            (
                self.game.horde_status_label(),
                self.game.horde_purchase_message(),
            )
        };
        horde::append_hud(self.ui_scratch, status.as_deref(), message);
    }

    pub(in crate::game::app) fn local_horde_role(&self) -> Option<Role> {
        if !self.game.entities().has_horde() {
            return None;
        }
        match self.shared_role()? {
            Role::Guest => Some(Role::Guest),
            Role::Host
                if self.shared_live_member().is_some_and(|member| {
                    self.multiplayer.world.delivery.guest.as_deref() == Some(member)
                }) =>
            {
                Some(Role::Host)
            }
            Role::Host => None,
        }
    }

    pub(in crate::game::app) fn hosted_horde_clock_active(&self) -> bool {
        self.local_horde_role() == Some(Role::Host)
            && self.load_intent.is_none()
            && self.outcome.is_none()
            && self.message.is_none()
            && matches!(
                self.game.app_state(),
                AppState::Playing | AppState::Paused | AppState::PauseSettings
            )
    }

    pub(in crate::game::app) fn reserved_horde_slots(&self) -> usize {
        if self.multiplayer.host.is_none() || !self.game.entities().has_horde() {
            return 0;
        }
        std::iter::once(&self.multiplayer.presence)
            .chain(self.multiplayer.others.iter().map(|link| &link.presence))
            .filter(|presence| !presence.has_avatar())
            .count()
    }

    pub(in crate::game::app) fn local_horde_has_headroom(&self) -> bool {
        !self.game.entities().has_horde()
            || crate::game::zombie_horde::admits_horde_character(
                self.renderer,
                usize::from(!self.console_runtime.player_model.is_spawned()),
            )
    }

    pub(in crate::game::app) fn update_local_horde_role(&mut self) {
        let role = self.local_horde_role();
        self.game.set_local_horde_role(role);
        if self.game.entities().has_horde() {
            self.for_each_link(Self::update_link_role);
        }
    }

    fn update_link_role(&mut self) {
        let hosting = self.local_horde_role() == Some(Role::Host);
        let feet = self
            .multiplayer
            .session
            .as_ref()
            .zip(self.shared_live_member())
            .filter(|_| hosting)
            .and_then(|(session, member)| session.peer_pose(member))
            .filter(|pose| pose.received.elapsed() < std::time::Duration::from_secs(1))
            .map(|pose| pose.pose.feet());
        let host_alive = !self.game.player_is_dead();
        self.game
            .entities_mut()
            .set_horde_peer(hosting, feet, host_alive);
    }

    pub(in crate::game::app) fn publish_local_horde(&mut self) {
        if self.shared_role() != Some(Role::Host) {
            return;
        }
        let now = Instant::now();
        let mut sent = false;
        self.for_each_link(|app| match app.share_local_horde(now) {
            Ok(shared) => sent |= shared,
            Err(error) => app.local_gameplay_error(error),
        });
        if sent {
            self.multiplayer.world.horde_state_sent(now);
        }
    }

    fn share_local_horde(&mut self, now: Instant) -> Result<bool, String> {
        let Some(session) = self
            .multiplayer
            .session
            .as_ref()
            .filter(|session| session.role() == Role::Host && !session.stopping())
        else {
            return Ok(false);
        };
        let Some((round, peer)) = self
            .game
            .entities()
            .horde_round()
            .zip(self.game.entities().horde_peer_status())
        else {
            return Ok(false);
        };
        let Some(member) = self.shared_live_member().map(str::to_owned) else {
            return Ok(false);
        };

        if let Some((epoch, state)) = self.multiplayer.world.outgoing_horde(
            &member,
            self.game.world_reset_count(),
            round,
            now,
        )? && session.share_horde(
            member.clone(),
            epoch,
            Scene::sample(
                state,
                peer,
                self.game,
                &self.items.world,
                self.renderer,
                &self.multiplayer.others,
                &member,
            ),
        ) {
            return Ok(true);
        }
        Ok(false)
    }

    pub(in crate::game::app) fn poll_local_horde(&mut self) {
        let update = self
            .multiplayer
            .session
            .as_ref()
            .filter(|session| session.role() == Role::Guest && !session.stopping())
            .and_then(crate::game::multiplayer::Session::take_peer_horde);
        let Some((member, epoch, scene)) = update else {
            return;
        };
        if self.shared_live_member() != Some(member.as_str())
            || self.multiplayer.world.local_epoch != epoch
        {
            return;
        }
        if let Err(error) = self.apply_local_horde_scene(scene) {
            self.local_gameplay_error(error);
        }
    }

    fn apply_local_horde_scene(&mut self, mut scene: Scene) -> Result<(), String> {
        if self.game.entities().horde_wave_count(scene.state.round) != Some(scene.state.total) {
            return Err("The host sent Zombie Horde state for a different map".into());
        }
        if scene.peer.health.max_hp() != self.game.health_settings().player_max_hp {
            return Err("The host sent Zombie Horde health for different map rules".into());
        }
        if let Some(previous) = &self.multiplayer.horde_scene {
            if scene.state.run() < previous.state.run() {
                return Ok(());
            }
            if scene.state.run() > previous.state.run() {
                self.game.reset_to_spawn();
                self.reconcile_gameplay_reset();
                self.multiplayer.horde_pending_ammo = 0;
                self.multiplayer.horde_pending_door = None;
            }
        }
        if let Err(error) = scene.apply(
            self.multiplayer.horde_scene.as_ref(),
            self.game,
            &mut self.items.world,
            self.renderer,
        ) {
            scene.clear_visuals(self.renderer);
            return Err(error);
        }
        self.game.set_local_horde_health(scene.peer.health);
        if let Some(door) = self
            .multiplayer
            .horde_pending_door
            .take_if(|door| scene.peer.request >= door.request.get())
            && scene.peer.notice == Some(PurchaseNotice::DoorOpened)
            && door.sent.elapsed() < std::time::Duration::from_secs(1)
        {
            self.game.purchased_door_gesture(door.slot, door.point);
        }
        if scene.peer.request >= self.multiplayer.horde_pending_ammo {
            self.game.reconcile_horde_peer_ammo(scene.peer.ammo);
        }
        self.multiplayer.horde_scene_visit = self
            .shared_live_member()
            .map(|member| (member.to_owned(), self.multiplayer.world.local_epoch));
        self.multiplayer.horde_scene = Some(scene);
        if self.multiplayer.world.guest_can_play() {
            self.shared_guest_ready();
        }
        Ok(())
    }

    pub(in crate::game::app) fn clear_local_horde_replica(&mut self) {
        self.multiplayer.horde_pending_ammo = 0;
        self.multiplayer.horde_pending_door = None;
        self.multiplayer.horde_scene_visit = None;
        if let Some(scene) = self.multiplayer.horde_scene.take() {
            scene.clear_visuals(self.renderer);
        }
    }

    pub(in crate::game::app) fn send_local_horde_action(&mut self, action: Action) {
        let Some((scene, member)) = self
            .multiplayer
            .horde_scene
            .as_ref()
            .zip(self.shared_live_member())
        else {
            return;
        };
        let Some(sequence) = self
            .multiplayer
            .horde_intent_sequence
            .checked_add(1)
            .and_then(NonZeroU64::new)
        else {
            self.local_gameplay_error("Zombie Horde action sequence exhausted".into());
            return;
        };
        let intent = Intent {
            run: scene.state.run(),
            sequence,
            action,
            aim: Aim::new(self.game.view_position(), self.game.view_direction()),
        };
        if let Err(error) = self.session_request(Command::HordeIntent {
            member: member.into(),
            intent,
        }) {
            self.local_gameplay_error(error);
        } else {
            self.multiplayer.horde_intent_sequence = sequence.get();
            if action == Action::Purchase {
                if let Some(InteractionTarget::World { index, distance }) = self.items.target {
                    if let Some(Offer::Door(slot)) = self.game.entities().horde_reward_at(index) {
                        self.multiplayer.horde_pending_door = Some(PendingDoor {
                            request: sequence,
                            sent: Instant::now(),
                            slot,
                            point: intent
                                .aim
                                .direction()
                                .mul_add(glam::Vec3::splat(distance), intent.aim.eye()),
                        });
                    } else {
                        self.game.reward_gesture(index, distance);
                        Handling::reward_switch(&mut self.audio.system, self.game, index);
                    }
                }
                self.multiplayer.world.show_request("Purchase requested");
            }
            if matches!(
                action,
                Action::Pistol | Action::Reload | Action::CancelReload | Action::Purchase
            ) {
                self.multiplayer.horde_pending_ammo = sequence.get();
            }
        }
    }

    pub(in crate::game::app) fn dispatch_remote_horde_actions(&mut self) {
        self.for_each_link(Self::dispatch_link_actions);
    }

    fn dispatch_link_actions(&mut self) {
        // Stage purchases after the simulation has rolled back any earlier
        // unconfirmed spawn. The renderer can then admit this frame's robot.
        while let Some((member, epoch, intent)) = self.multiplayer.horde_actions.pop_front() {
            if self.multiplayer.world.guest_epoch() == Some(epoch) {
                self.apply_local_horde_intent(&member, epoch, intent);
            }
        }
    }

    fn apply_local_horde_intent(&mut self, member: &str, epoch: u32, intent: Intent) {
        if self.local_horde_role() != Some(Role::Host)
            || self.shared_live_member() != Some(member)
            || !self
                .multiplayer
                .world
                .current_horde_run(self.game.world_reset_count(), intent)
            || !self.game.health_settings().enabled
            || !self
                .game
                .entities_mut()
                .acknowledge_horde_request(intent.sequence.get())
        {
            return;
        }
        self.multiplayer.publish_action();
        let Some(health) = self.game.entities().horde_peer_health() else {
            return;
        };
        if health.is_dead() {
            if intent.action == Action::Retry
                && self.game.player_is_dead()
                && !self.game.entities().living_horde_guests()
            {
                self.game.reset_to_spawn();
                self.reconcile_gameplay_reset_with_layout(true);
                self.trace_world("horde_peer_retried");
            }
            return;
        }
        let Some(pose) = self
            .multiplayer
            .session
            .as_ref()
            .and_then(|session| session.peer_pose_for_action(member, epoch, intent.aim))
        else {
            return;
        };
        match intent.action {
            Action::Pistol | Action::Crowbar => {
                self.apply_local_horde_attack(intent.action, intent.aim);
            }
            Action::Reload => self.game.entities_mut().horde_peer_reload(),
            Action::CancelReload => self.game.entities_mut().horde_peer_cancel_reload(),
            Action::Purchase => self.apply_local_horde_purchase(&pose, intent.aim),
            Action::Retry => {}
        }
    }

    fn apply_local_horde_attack(&mut self, action: Action, aim: Aim) {
        let tools = self.game.entities().tool_settings();
        let eye = aim.eye();
        let direction = aim.direction();
        let (target, hp, timing) = match action {
            Action::Pistol if self.game.entities_mut().horde_peer_shoot() => {
                let shot = crate::game::session::pistol::trace_player_shot(
                    &mut self.items.world,
                    self.renderer,
                    eye,
                    direction,
                    self.multiplayer.presence.model(),
                );
                self.pistol_sound(crate::game::session::pistol::Cue::Fire, Some(eye));
                let target = shot.and_then(|hit| {
                    self.pistol_sound(
                        crate::game::session::pistol::Cue::Impact,
                        Some(hit.position),
                    );
                    self.game
                        .entities()
                        .horde_zombie_handle(hit.character.as_deref()?)
                });
                (target, pistol::DAMAGE_HP, DamageTiming::Immediate)
            }
            Action::Crowbar if self.game.entities_mut().horde_peer_strike() => {
                Handling::Swing.play(&mut self.audio.system, Some(eye));
                let target = crate::game::tools::horde_crowbar_target(
                    self.game,
                    &mut self.items.world,
                    self.renderer,
                    eye,
                    direction,
                )
                .map(|(handle, point)| {
                    Handling::SoftStrike.play(&mut self.audio.system, Some(point));
                    handle
                });
                (target, tools.damage_hp, DamageTiming::AuthoredCooldown)
            }
            Action::Pistol
            | Action::Crowbar
            | Action::Reload
            | Action::CancelReload
            | Action::Purchase
            | Action::Retry => return,
        };
        if let Some(handle) = target {
            let _damage = self
                .game
                .entities_mut()
                .apply_horde_peer_hit(handle, hp, timing);
            self.trace_world("horde_peer_hit");
        }
    }

    fn apply_local_horde_purchase(&mut self, pose: &PeerPose, aim: Aim) {
        let eye = aim.eye();
        let view = aim.direction();
        let Some((index, distance)) = self.game.interaction_target_from(eye, view) else {
            return;
        };
        let Some(switch) = self.game.entities().horde_reward_at(index) else {
            return;
        };
        if self
            .items
            .world
            .first_body_hit(eye, view, distance)
            .is_some_and(|(_, hit)| hit < distance)
        {
            return;
        }
        if matches!(switch, crate::engine::entities::horde::Offer::Switch(_))
            && let Some(button) = self.game.interactables().get(index)
        {
            Handling::Switch.play(&mut self.audio.system, Some(button.anchor));
        }
        self.game
            .try_horde_peer_purchase(switch, pose.pose.feet(), pose.pose.yaw());
        self.trace_world("horde_peer_purchase");
    }
}
