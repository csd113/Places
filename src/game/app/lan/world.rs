//! Native item/fixture adapters for the host's per-member LAN state.

use super::super::{FrameLoop, LoadIntent, PendingCommit};
use crate::engine::entities::{EntityWorld, SharedLight, SharedLighting};
use crate::engine::level::LevelDef;
use crate::engine::physics::{ItemWorld, SharedBody};
use crate::game::Game;
use crate::game::multiplayer::{
    Command, MemberPreparation, MemberSight, Role, Session,
    scene::{LevelScene, RemoteActor, RemoteScene},
    shared_world::{Aim, Intent, MemberWorld, PendingSwitch, SharedItem, SharedWorld, WorldFrame},
};
use crate::game::session::audio::Handling;
use glam::Vec3;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

impl PendingCommit {
    /// Other players can settle or move items in the destination during upload.
    /// Only refresh the private snapshot, never the live ledger, before commit.
    pub(in crate::game::app) fn refresh_shared_layout(
        &mut self,
        shared: &mut SharedWorld,
    ) -> Result<(), String> {
        if let Some((id, Role::Host, layout)) = &mut shared.pending_layout
            && *id == self.id
            && let Some(previous) = shared.members.get(&self.loaded.entry.id)
            && (layout.items != previous.items
                || layout.light_version != previous.light_version
                || !layout.lights.states().eq(previous.lights.states()))
        {
            let entities = self
                .resumed
                .as_deref_mut()
                .map_or_else(|| self.collision.entities_mut(), Game::entities_mut);
            let items = self
                .physical
                .as_mut()
                .ok_or("Missing shared physical world")?;
            layout.restore_resident(previous, entities, &mut items.world)?;
        }
        Ok(())
    }
}

impl FrameLoop<'_> {
    pub(in crate::game::app) fn shared_role(&self) -> Option<Role> {
        if self.multiplayer.host.is_some() {
            return Some(Role::Host);
        }
        self.multiplayer
            .session
            .as_ref()
            .filter(|session| session.role() == Role::Guest && !session.stopping())
            .map(|_| Role::Guest)
    }

    fn shared_member(&self) -> Option<&str> {
        self.current_level
            .as_ref()
            .map(|loaded| loaded.entry.id.as_str())
    }

    pub(in crate::game::app) fn shared_live_member(&self) -> Option<&str> {
        if self.multiplayer.presence.travel.is_some()
            || matches!(self.load_intent, None | Some(LoadIntent::Graphics))
        {
            self.shared_member()
        } else {
            None
        }
    }

    pub(in crate::game::app) fn shared_host_layout(
        &self,
        level: &LevelDef,
    ) -> Result<MemberWorld, String> {
        crate::game::multiplayer::horde::validate_horde_host(
            level,
            self.renderer.placed_character_count(),
        )?;
        if !self.local_horde_has_headroom() {
            return Err(
                "Zombie Horde needs another live character slot before a LAN player can join"
                    .into(),
            );
        }
        let mut layout = MemberWorld::new(
            level,
            SharedLighting::from_world(self.game.entities(), level),
        )?;
        Self::seed_shared_props(&self.items.world, &mut layout)?;
        Ok(layout)
    }

    fn seed_shared_props(items: &ItemWorld, layout: &mut MemberWorld) -> Result<(), String> {
        let held = items.held();
        let mut initial_holder = None;
        for item in layout.items.values_mut() {
            if let Some(body) = items.sample_shared_body(item.native_key) {
                item.body = body;
            }
            if held == Some(item.native_key) {
                initial_holder = Some((item.slot, item.version));
            }
        }
        if let Some((slot, version)) = initial_holder {
            let _claim = layout
                .claim(Role::Host, slot, version)
                .ok_or("Could not keep the held multiplayer prop")?;
        }
        Ok(())
    }

    pub(in crate::game::app) fn check_shared_admission(
        &mut self,
        id: u64,
        level: &LevelDef,
        placed_characters: usize,
        entities: &mut EntityWorld,
        items: &mut ItemWorld,
    ) -> Result<(), String> {
        self.multiplayer.world.pending_layout = None;
        if let Some(role) = self.shared_role() {
            let direct_host = role == Role::Host
                && self
                    .multiplayer
                    .lobby
                    .as_ref()
                    .is_some_and(|room| room.loading == Some(id));
            let direct_join =
                direct_host
                    || role == Role::Guest
                        && self.multiplayer.pending_join.as_ref().is_some_and(
                            |(request, package)| {
                                *request == id && package.source.entry.id == level.id
                            },
                        );
            if crate::engine::game_mode::prop_hunt(level).is_some() && !direct_join {
                return Err("Join the Prop Hunt lobby directly. Linked travel into a running match is unavailable.".into());
            }
            if crate::engine::level::zombie_horde::enabled(level) && !direct_join {
                return Err("Join the host directly on the Zombie Horde map. Linked travel into LAN Horde is unavailable.".into());
            }
            if direct_host {
                crate::game::multiplayer::horde::validate_horde_host(level, placed_characters)?;
            } else {
                crate::game::multiplayer::horde::validate_lan_character_capacity(
                    level,
                    placed_characters,
                )?;
            }
            let mut layout = MemberWorld::new(level, SharedLighting::from_world(entities, level))?;
            if role == Role::Host {
                if let Some(previous) = self.multiplayer.world.members.get(&level.id) {
                    layout.restore_resident(previous, entities, items)?;
                } else {
                    Self::seed_shared_props(items, &mut layout)?;
                }
            }
            self.multiplayer.world.pending_layout = Some((id, role, layout));
        }
        Ok(())
    }

    pub(in crate::game::app) fn install_shared_layout(&mut self, generation: u64, member_id: &str) {
        let Some((prepared, role, initial)) = self.multiplayer.world.pending_layout.take() else {
            return;
        };
        if prepared != generation || self.shared_role() != Some(role) {
            return;
        }
        self.game
            .set_replica_mechanisms(role == Role::Guest && !self.game.entities().has_horde());
        match role {
            Role::Host => {
                if let Some(member) = self.multiplayer.world.members.get_mut(member_id) {
                    member.bind_resident(initial);
                    // A peer may have moved since we built the mesh plan. Publish
                    // those poses through the same keyed transform path as a tick.
                    self.items.world.for_each_pose(|key, pose| {
                        self.renderer.publish_physics_prop_pose(
                            key,
                            pose.position.to_array(),
                            pose.rotation.to_array(),
                        );
                    });
                } else {
                    let _previous = self
                        .multiplayer
                        .world
                        .members
                        .insert(member_id.to_owned(), initial);
                }
                self.multiplayer.world.replace_host_horde_world();
            }
            Role::Guest => {
                self.clear_local_horde_replica();
                self.multiplayer.world.replica = Some(initial);
                self.multiplayer.world.reset_baseline();
            }
        }
    }

    pub(in crate::game::app) fn shared_departed_guest(&mut self) {
        let Some(member) = self.multiplayer.world.delivery.guest.clone() else {
            self.clear_remote_scene();
            return;
        };
        let Some(epoch) = self.multiplayer.world.guest_epoch() else {
            self.clear_remote_scene();
            return;
        };
        self.shared_departed_guest_visit(&member, epoch);
    }

    pub(in crate::game::app) fn shared_departed_guest_visit(&mut self, member: &str, epoch: u32) {
        if self.multiplayer.world.delivery.guest.as_deref() != Some(member)
            || self.multiplayer.world.guest_epoch() != Some(epoch)
        {
            return;
        }
        self.clear_remote_scene();
        self.multiplayer.horde_actions.clear();
        self.game.entities_mut().set_horde_peer(false, None, true);
        let was_resident = self.shared_member() == Some(member);
        let restored = self.multiplayer.world.departed(member, epoch);
        if was_resident {
            for item in restored {
                self.put_shared_body(item, Role::Host);
            }
        }
    }

    fn current_guest_visit(&self, member: &str, epoch: u32) -> bool {
        self.shared_role() == Some(Role::Host)
            && self
                .multiplayer
                .session
                .as_ref()
                .filter(|session| !session.stopping())
                .and_then(Session::peer_visit)
                .is_some_and(|visit| visit.matches(member, epoch))
    }

    pub(in crate::game::app) fn cancel_member_preparation(&mut self) {
        self.multiplayer.pending_member = None;
        if let Some(job) = &self.multiplayer.member_preparation {
            job.cancelled
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub(in crate::game::app) fn shared_member_entered(&mut self, member: String, epoch: u32) {
        if self.current_guest_visit(&member, epoch) {
            self.multiplayer.pending_member = Some((member, epoch));
        }
    }

    pub(in crate::game::app) fn poll_shared_member(&mut self) -> Result<(), String> {
        if let Some(job) = self.multiplayer.member_preparation.take() {
            let same_session = self
                .multiplayer
                .session
                .as_ref()
                .is_some_and(|session| Arc::ptr_eq(&session.identity(), &job.session));
            let current = same_session && self.current_guest_visit(&job.member, job.epoch);
            if !current {
                job.cancelled
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            let ready = match job.result.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.multiplayer.member_preparation = Some(job);
                    return Ok(());
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("Shared map preparation stopped".into())
                }
            };
            let same_request = self
                .multiplayer
                .pending_member
                .as_ref()
                .is_some_and(|(member, epoch)| member == &job.member && *epoch == job.epoch);
            if same_request
                && current
                && self
                    .multiplayer
                    .presence
                    .source()
                    .is_some_and(|source| source.revision == job.revision)
            {
                self.multiplayer.pending_member = None;
                let (sight, layout) = ready?;
                if self.multiplayer.member_sights.len() >= 2 {
                    drop(self.multiplayer.member_sights.pop_front());
                }
                self.multiplayer.member_sights.push_back((
                    job.member.clone(),
                    job.revision,
                    Arc::clone(&sight),
                ));
                return self.install_shared_member(job.member, job.epoch, sight, Some(layout));
            }
        }

        let Some((member, epoch)) = self.multiplayer.pending_member.clone() else {
            return Ok(());
        };
        if !self.current_guest_visit(&member, epoch) {
            self.multiplayer.pending_member = None;
            return Ok(());
        }
        let source = self
            .multiplayer
            .presence
            .source()
            .cloned()
            .ok_or("The shared package is unavailable")?;
        let cached = self
            .multiplayer
            .member_sights
            .iter()
            .find(|(name, revision, _)| name == &member && revision == &source.revision)
            .map(|(_, _, sight)| Arc::clone(sight));
        if let Some(sight) = cached
            && self.multiplayer.world.members.contains_key(&member)
        {
            self.multiplayer.pending_member = None;
            return self.install_shared_member(member, epoch, sight, None);
        }

        let session = self
            .multiplayer
            .session
            .as_ref()
            .ok_or("The local session has ended")?
            .identity();
        self.multiplayer.member_preparation =
            Some(MemberPreparation::start(source, member, epoch, session)?);
        Ok(())
    }

    fn install_shared_member(
        &mut self,
        member: String,
        epoch: u32,
        sight: Arc<MemberSight>,
        layout: Option<MemberWorld>,
    ) -> Result<(), String> {
        let new_layout = layout.filter(|_| !self.multiplayer.world.members.contains_key(&member));
        self.multiplayer.world.arrival(member, epoch, new_layout)?;
        self.multiplayer.world.delivery.guest_sight = Some(sight);
        Ok(())
    }

    pub(in crate::game::app) fn clear_shared_guest_world(&mut self) {
        self.game.set_replica_mechanisms(false);
        self.clear_local_horde_replica();
        if let Some(replica) = self.multiplayer.world.replica.take() {
            let _released = self.items.world.release_held_for_reset();
            for item in replica.items.into_values() {
                if item.driver != Role::Guest {
                    let _applied = self.items.world.apply_shared_body(
                        item.native_key,
                        item.body.at_rest(),
                        false,
                    );
                }
            }
        }
        self.multiplayer.world.reset_baseline();
    }

    pub(in crate::game::app) fn reset_physical_group(
        &mut self,
        group: &str,
    ) -> Result<crate::engine::physics::ResetReport, String> {
        let (report, keys) = self.items.world.reset_group_with_keys(group)?;
        if self.multiplayer.host.is_some()
            && let Some(loaded) = &self.current_level
            && let Some(member) = self.multiplayer.world.members.get_mut(&loaded.entry.id)
            && let Err(error) =
                member.reset_items(&keys, |key| self.items.world.sample_shared_body(key))
        {
            // Physics already committed. Never keep serving the old leases.
            self.stop_local_host();
            self.ui_state.set_status(error, true);
        }
        Ok(report)
    }

    pub(in crate::game::app) fn shared_pickup(&mut self, body_key: u64) -> bool {
        let Some(role) = self.shared_role() else {
            return false;
        };
        let Some(member) = self.shared_member().map(str::to_owned) else {
            return false;
        };
        let found = match role {
            Role::Host => self.multiplayer.world.members.get(&member),
            Role::Guest => self.multiplayer.world.replica.as_ref(),
        }
        .and_then(|world| {
            world
                .items
                .values()
                .find(|item| item.native_key == body_key)
        })
        .copied();
        let Some(item) = found else {
            return false;
        };
        if item.holder.is_some() {
            return true;
        }
        let aim = self.local_aim();
        match role {
            Role::Host => {
                let hand_free = self
                    .multiplayer
                    .world
                    .members
                    .get(&member)
                    .is_some_and(|world| {
                        world
                            .items
                            .values()
                            .all(|record| record.holder != Some(Role::Host))
                    });
                if hand_free
                    && self.items.world.pickup(
                        body_key,
                        aim.eye(),
                        aim.direction(),
                        self.game.player_yaw,
                    )
                    && let Some(world) = self.multiplayer.world.members.get_mut(&member)
                    && world.claim(Role::Host, item.slot, item.version).is_some()
                {
                    self.multiplayer.world.picked_up(body_key);
                    self.game.cancel_hand_gesture();
                    self.play_item_sound(body_key);
                    self.trace_world("shared_item_picked_up");
                }
            }
            Role::Guest
                if self.multiplayer.world.ready
                    && self.multiplayer.world.pending_pickup.is_none() =>
            {
                let ticket = self.multiplayer.world.next_ticket.saturating_add(1);
                let intent = Intent::PickUp {
                    slot: item.slot,
                    version: item.version,
                    ticket,
                    aim,
                };
                if self
                    .session_request(Command::WorldIntent { member, intent })
                    .is_ok()
                {
                    self.multiplayer.world.next_ticket = ticket;
                    self.multiplayer.world.pending_pickup = Some((ticket, item.slot));
                    self.multiplayer.world.show_request("Pickup requested");
                } else {
                    self.multiplayer
                        .world
                        .show_request("Could not request pickup");
                }
            }
            Role::Guest => {}
        }
        true
    }

    pub(in crate::game::app) fn shared_switch(&mut self, index: usize) -> bool {
        let Some(role) = self.shared_role() else {
            return false;
        };
        let Some(member) = self.shared_member().map(str::to_owned) else {
            return false;
        };
        let Some(target) = self.game.interactables().get(index) else {
            return false;
        };
        let schema = match role {
            Role::Host => self.multiplayer.world.members.get(&member),
            Role::Guest => self.multiplayer.world.replica.as_ref(),
        };
        let Some((slot, version)) = schema.and_then(|world| {
            world
                .lights
                .switch_slot(&target.id)
                .map(|slot| (slot, world.light_version))
        }) else {
            return false;
        };
        match role {
            Role::Host => self.host_switch(&member, slot, None),
            Role::Guest if self.multiplayer.world.ready => {
                let intent = Intent::Switch {
                    slot,
                    version,
                    aim: self.local_aim(),
                };
                self.request_shared_interaction(member, intent, None);
            }
            Role::Guest => {}
        }
        true
    }

    fn local_aim(&self) -> Aim {
        Aim::new(self.game.player_position, self.game.view_direction())
    }

    /// Sends a guest's aimed authored interaction to the host. Returns true
    /// whenever this client is a guest, including while the shared baseline is
    /// still arriving, so a local replica can never act twice.
    pub(in crate::game::app) fn shared_guest_interaction(&mut self, index: usize) -> bool {
        if self.shared_role() != Some(Role::Guest) {
            return false;
        }
        let Some(member) = self.shared_member().map(str::to_owned) else {
            return true;
        };
        if !self
            .multiplayer
            .session
            .as_ref()
            .and_then(Session::peer_visit)
            .is_some_and(|visit| visit.is_here(&member))
        {
            return false;
        }
        let Some(target) = self
            .game
            .interactables()
            .get(index)
            .map(|item| item.id.clone())
        else {
            return true;
        };
        if self
            .game
            .entities()
            .linked_elevator_destination(&target)
            .is_some()
        {
            return false;
        }
        if !self.multiplayer.world.ready {
            return true;
        }
        let intent = Intent::Interact {
            target,
            aim: self.local_aim(),
        };
        self.request_shared_interaction(member, intent, Some(index));
        true
    }

    fn request_shared_interaction(
        &mut self,
        member: String,
        intent: Intent,
        target: Option<usize>,
    ) {
        let control = if let Intent::Switch { slot, version, aim } = &intent {
            version.checked_add(1).map(|next| PendingSwitch {
                slot: *slot,
                version: next,
                sent: Instant::now(),
                aim: *aim,
            })
        } else {
            None
        };
        let message = if self
            .session_request(Command::WorldIntent { member, intent })
            .is_ok()
        {
            if control.is_some() {
                self.multiplayer.world.pending_switch = control;
            } else if let Some(index) = target {
                self.game.guest_interaction_gesture(index);
                Handling::guest_press(&mut self.audio.system, self.game, index);
            }
            "Interaction requested"
        } else {
            "Could not request interaction"
        };
        self.multiplayer.world.show_request(message);
    }

    fn host_guest_interaction(&mut self, member: &str, epoch: u32, target: &str, aim: Aim) {
        if self.shared_live_member() != Some(member) {
            return;
        }
        if self
            .multiplayer
            .session
            .as_ref()
            .and_then(|session| session.peer_pose_for_action(member, epoch, aim))
            .is_none()
        {
            return;
        }
        let interactables = self.game.interactables();
        let Some((index, distance)) = crate::engine::interact::nearest_target_hit_indexed(
            aim.eye(),
            aim.direction(),
            interactables.items(),
            self.game.collision_index(),
            self.game.walls(),
            self.game.door_colliders(),
        )
        .filter(|(selected, _)| {
            interactables
                .get(*selected)
                .is_some_and(|item| item.id == target)
        }) else {
            return;
        };
        let carried = self
            .multiplayer
            .world
            .members
            .get(member)
            .and_then(|layout| {
                layout
                    .items
                    .values()
                    .find(|prop| prop.holder == Some(Role::Guest))
            })
            .map(|prop| prop.native_key);
        if self
            .items
            .world
            .first_body_hit_excluding(aim.eye(), aim.direction(), distance, carried)
            .is_some_and(|(_, hit)| hit < distance)
        {
            return;
        }
        let Some(sender) = self.multiplayer.world.guidance_sender() else {
            return;
        };
        let Some(report) =
            self.game
                .entities_mut()
                .dispatch_peer_interaction(index, aim.eye(), sender)
        else {
            return;
        };
        Handling::authored_switch(&mut self.audio.system, self.game, index, &report);
        if report.actions_run > 0 {
            self.multiplayer.publish_action();
        }
        self.trace_world("shared_guest_interaction");
    }

    /// Samples and sends the host's live level projection when the guest is
    /// resident in the same authored level.
    pub(in crate::game::app) fn sync_local_level_scene(&mut self) {
        if self.shared_role() != Some(Role::Host)
            || self.game.entities().has_horde()
            || (self.prop_hunt_active() && !self.multiplayer.hunt.awaiting_initial_scene)
        {
            return;
        }
        if self
            .multiplayer
            .last_scene
            .is_some_and(|last| last.elapsed() < Duration::from_millis(50))
        {
            return;
        }
        let Some(member) = self.shared_live_member().map(str::to_owned) else {
            return;
        };
        let recipients = std::iter::once(&self.multiplayer.world.delivery)
            .chain(self.multiplayer.others.iter().map(|link| &link.delivery))
            .filter(|delivery| delivery.here(&member).is_some())
            .count();
        if recipients == 0 {
            return;
        }
        if self.multiplayer.last_scene.is_none()
            && let Some(world) = self.multiplayer.world.members.get_mut(&member)
        {
            world.observe_lights(self.game.entities());
        }
        let scene =
            match LevelScene::sample(self.game, self.renderer, self.items.carry.display_grips()) {
                Ok(scene) => scene,
                Err(error) => {
                    self.local_gameplay_error(error);
                    return;
                }
            };
        self.multiplayer.last_scene = Some(Instant::now());
        let relay = self.multiplayer.group_host && !self.prop_hunt_active();
        // The shared projection is sampled once. Each guest sees only the
        // other connections settled in this member.
        let mut views = std::iter::repeat_n(scene, recipients);
        self.for_each_link(|app| {
            let Some(epoch) = app.multiplayer.world.delivery.here(&member) else {
                return;
            };
            let Some(session) = &app.multiplayer.session else {
                return;
            };
            let Some(mut view) = views.next() else { return };
            if relay {
                view.companions = Some(crate::game::multiplayer::Companions::sample(
                    &app.multiplayer.others,
                    &member,
                ));
            }
            session.share_scene(member.clone(), epoch, view);
        });
    }

    /// Applies a host scene only to the guest's matching level and visit. Any
    /// older member or epoch is ignored before it can mutate the current map.
    pub(in crate::game::app) fn apply_local_level_scene(
        &mut self,
        member: &str,
        epoch: u32,
        host_epoch: u32,
        scene: &LevelScene,
    ) {
        let peer_here = self
            .multiplayer
            .session
            .as_ref()
            .and_then(Session::peer_visit)
            .is_some_and(|visit| visit.matches(member, host_epoch));
        if self.shared_role() != Some(Role::Guest)
            || self.game.entities().has_horde()
            || self.shared_live_member() != Some(member)
            || self.multiplayer.world.local_epoch != epoch
            || !peer_here
        {
            return;
        }
        if !self.game.entities().accepts_latches(scene.latches()) {
            self.local_gameplay_error("The host sent latch state for a different map".into());
            return;
        }
        let local_travel_lift = self.game.guest_travel_lift().map(str::to_owned);
        if let Err(error) = self.game.entities_mut().restore_remote_mechanisms(
            scene.doors(),
            scene.animated_doors(),
            scene.elevators(),
            local_travel_lift.as_deref(),
        ) {
            self.local_gameplay_error(error);
            return;
        }

        self.game
            .entities_mut()
            .restore_replica_latches(scene.latches());
        let previous = self.multiplayer.remote_scene.take();
        let (mut spawned, mut descriptors) = if let Some(mut old) = previous {
            if old.member == member && old.epoch == epoch {
                (old.spawned, old.descriptors)
            } else {
                let restore_local = self.shared_live_member() == Some(old.member.as_str())
                    && self.multiplayer.world.local_epoch == old.epoch;
                for id in std::mem::take(&mut old.spawned) {
                    if !restore_local || !self.restore_local_runtime_actor(&id) {
                        let _removed = self.renderer.despawn_runtime_character(&id);
                    }
                }
                (BTreeSet::new(), BTreeMap::new())
            }
        } else {
            (BTreeSet::new(), BTreeMap::new())
        };
        let mut live = BTreeSet::new();
        for (id, model, texture, scale) in scene.dynamic_actors() {
            let _inserted = live.insert(id.to_owned());
            let descriptor = RemoteActor {
                model: model.into(),
                texture: texture.map(str::to_owned),
                scale,
            };
            self.reconcile_remote_actor(id, &descriptor, scene, &mut spawned, &mut descriptors);
        }
        for id in spawned.difference(&live) {
            if !self.restore_local_runtime_actor(id) {
                let _removed = self.renderer.despawn_runtime_character(id);
            }
        }
        spawned.retain(|id| live.contains(id));
        descriptors.retain(|id, _| spawned.contains(id));
        let frames = self.authoritative_actor_frames(scene);
        self.multiplayer.remote_scene = Some(RemoteScene {
            companions: scene.companions.clone(),
            received: Instant::now(),
            member: member.into(),
            epoch,
            host_epoch,
            frames,
            tools: scene.tools(),
            spawned,
            descriptors,
        });
        self.shared_guest_ready();
    }

    fn authoritative_actor_frames(
        &self,
        scene: &LevelScene,
    ) -> Vec<crate::engine::entity::EntityFrame> {
        let mut frames = scene.frames();
        let present: BTreeSet<_> = frames
            .iter()
            .map(|frame| frame.instance_id.as_str())
            .collect();
        let suppressed: Vec<_> = self
            .game
            .entity_frames()
            .iter()
            .filter(|frame| {
                !present.contains(frame.instance_id.as_str())
                    && self
                        .game
                        .entities()
                        .render_identity(&frame.instance_id)
                        .is_some_and(|(_, _, _, dynamic)| dynamic)
            })
            .map(|frame| crate::engine::entity::EntityFrame {
                instance_id: frame.instance_id.clone(),
                transform: None,
                rigid_transform: None,
                cue: None,
                head_target: None,
                opacity: 0.0,
                shadow_only: false,
                glow: None,
                balloon: None,
            })
            .collect();
        frames.extend(suppressed);
        frames
    }

    fn reconcile_remote_actor(
        &mut self,
        id: &str,
        descriptor: &RemoteActor,
        scene: &LevelScene,
        spawned: &mut BTreeSet<String>,
        descriptors: &mut BTreeMap<String, RemoteActor>,
    ) {
        let network_owned = spawned.contains(id);
        if network_owned {
            if self.renderer.has_runtime_character(id) && descriptors.get(id) == Some(descriptor) {
                return;
            }
            if !self
                .renderer
                .admits_runtime_character_asset(&descriptor.model)
            {
                crate::engine::logging::warn_once(
                    format!("multiplayer-scene-asset:{id}"),
                    format!(
                        "The LAN scene named an unavailable remote actor asset: {}",
                        descriptor.model
                    ),
                );
                if !self.restore_local_runtime_actor(id) {
                    let _removed = self.renderer.despawn_runtime_character(id);
                }
                let _spawned = spawned.remove(id);
                let _described = descriptors.remove(id);
                return;
            }
        } else if self.renderer.has_runtime_character(id) {
            let local_matches = self.game.entities().render_identity(id).is_some_and(
                |(local_model, local_texture, local_scale, dynamic)| {
                    dynamic
                        && local_model == descriptor.model
                        && local_texture == descriptor.texture.as_deref()
                        && local_scale.to_bits() == descriptor.scale.to_bits()
                },
            );
            if local_matches {
                return;
            }
            if !self
                .renderer
                .admits_runtime_character_asset(&descriptor.model)
            {
                crate::engine::logging::warn_once(
                    format!("multiplayer-scene-asset:{id}"),
                    format!(
                        "The LAN scene named an unavailable remote actor asset: {}",
                        descriptor.model
                    ),
                );
                return;
            }
        } else if !self
            .renderer
            .admits_runtime_character_asset(&descriptor.model)
        {
            crate::engine::logging::warn_once(
                format!("multiplayer-scene-asset:{id}"),
                format!(
                    "The LAN scene named an unavailable remote actor asset: {}",
                    descriptor.model
                ),
            );
            return;
        }
        let initial = scene.actor_pose(id).unwrap_or((Vec3::ZERO, 0.0));
        if let Err(error) = self.renderer.spawn_runtime_character(
            id,
            &descriptor.model,
            initial.0.to_array(),
            initial.1.to_degrees(),
            descriptor.scale,
        ) {
            crate::engine::logging::warn_once(
                format!("multiplayer-scene-spawn:{id}"),
                format!("The LAN scene could not spawn a remote actor: {error}"),
            );
            return;
        }
        let _spawned = spawned.insert(id.to_owned());
        let _described = descriptors.insert(id.to_owned(), descriptor.clone());
        if let Err(error) = self
            .renderer
            .set_runtime_character_texture(id, descriptor.texture.as_deref())
        {
            crate::engine::logging::warn_once(
                format!("multiplayer-scene-texture:{id}"),
                format!("The LAN scene could not texture a remote actor: {error}"),
            );
        }
    }

    pub(in crate::game::app) fn clear_remote_scene_visit(
        &mut self,
        member: &str,
        epoch: u32,
    ) -> bool {
        if self
            .multiplayer
            .remote_scene
            .as_ref()
            .is_some_and(|remote| remote.member == member && remote.host_epoch == epoch)
        {
            self.clear_remote_scene();
            return true;
        }
        false
    }

    pub(in crate::game::app) fn clear_remote_scene(&mut self) {
        self.multiplayer.last_scene = None;
        if let Some(mut remote) = self.multiplayer.remote_scene.take() {
            if remote.companions.is_some() {
                for link in &mut self.multiplayer.others {
                    link.presence.clear(self.renderer);
                }
            }
            // A replica-created actor belongs to the exact member and visit
            // that spawned it. A stale scene must not hand it back to a newer
            // world that happens to reuse the same runtime id.
            let restore_local = self.shared_member() == Some(remote.member.as_str())
                && self.multiplayer.world.local_epoch == remote.epoch;
            for id in std::mem::take(&mut remote.spawned) {
                if !restore_local || !self.restore_local_runtime_actor(&id) {
                    let _removed = self.renderer.despawn_runtime_character(&id);
                }
            }
        }
    }

    fn restore_local_runtime_actor(&mut self, id: &str) -> bool {
        let Some((model, texture, scale)) = self.game.entities().render_identity(id).and_then(
            |(model, texture, scale, dynamic)| {
                dynamic.then(|| (model.to_owned(), texture.map(str::to_owned), scale))
            },
        ) else {
            return false;
        };
        let Some((position, yaw)) = self
            .game
            .entity_frames()
            .iter()
            .find(|frame| frame.instance_id == id)
            .and_then(|frame| frame.transform)
        else {
            return false;
        };
        if self
            .renderer
            .spawn_runtime_character(id, &model, position.to_array(), yaw.to_degrees(), scale)
            .is_err()
        {
            return false;
        }
        if let Err(error) = self
            .renderer
            .set_runtime_character_texture(id, texture.as_deref())
        {
            crate::engine::logging::warn_once(
                format!("multiplayer-scene-texture:{id}"),
                format!("The LAN scene could not restore a local actor texture: {error}"),
            );
        }
        true
    }

    pub(in crate::game::app) fn apply_shared_intent(
        &mut self,
        member: &str,
        epoch: u32,
        intent: Intent,
    ) {
        if self.prop_hunt_active() {
            return;
        }
        if self.multiplayer.world.delivery.guest.as_deref() != Some(member)
            || self.multiplayer.world.guest_epoch() != Some(epoch)
        {
            return;
        }
        match intent {
            Intent::PickUp {
                slot,
                version,
                ticket,
                aim,
            } => {
                let item = self.grant_shared_pickup(member, epoch, slot, version, aim);
                if let Err(error) = self.multiplayer.world.pickup_reply(ticket, item) {
                    self.local_gameplay_error(error);
                }
            }
            Intent::Switch { slot, version, aim } => {
                if self.guest_can_use_switch(member, epoch, slot, aim) {
                    self.host_switch(member, slot, Some(version));
                }
            }
            Intent::Interact { target, aim } => {
                self.host_guest_interaction(member, epoch, &target, aim);
            }
            Intent::Motion {
                slot,
                version,
                body,
                released,
            } => self.accept_guest_motion(member, slot, version, body, released),
            Intent::Abandon { slot, version } => {
                let item = self
                    .multiplayer
                    .world
                    .members
                    .get_mut(member)
                    .filter(|world| {
                        world.owned_by(slot, self.multiplayer.world.delivery.connection)
                    })
                    .and_then(|world| world.reclaimed(Role::Guest, slot, version));
                if self.shared_member() == Some(member)
                    && let Some(record) = item
                {
                    self.put_shared_body(record, Role::Host);
                }
            }
        }
    }

    fn grant_shared_pickup(
        &mut self,
        member: &str,
        epoch: u32,
        slot: u64,
        version: u32,
        aim: Aim,
    ) -> Option<SharedItem> {
        let peer = self
            .multiplayer
            .session
            .as_ref()?
            .peer_pose_for_action(member, epoch, aim)?;
        let current = self
            .multiplayer
            .world
            .members
            .get(member)?
            .items
            .get(&slot)?;
        if !aim.matches(&peer)
            || aim
                .eye()
                .distance_squared(Vec3::from_array(current.body.position))
                > 12.25
        {
            return None;
        }
        let native_key = current.native_key;
        let resident = self.shared_live_member() == Some(member);
        if resident {
            self.synchronize_physical_player();
            if self.items.world.pickup_at_ray(aim.eye(), aim.direction()) != Some(native_key) {
                return None;
            }
        } else {
            let layout = self.multiplayer.world.members.get(member)?;
            let sight = self.multiplayer.world.delivery.guest_sight.as_ref()?;
            if !sight.pickup_visible(aim, slot, layout.items.values().copied()) {
                return None;
            }
        }
        let record = self.multiplayer.world.members.get_mut(member)?.claim_for(
            Role::Guest,
            slot,
            version,
            self.multiplayer.world.delivery.connection,
        )?;
        if resident {
            self.put_shared_body(record, Role::Host);
        }
        Some(record)
    }

    fn guest_can_use_switch(&self, member: &str, epoch: u32, slot: u64, aim: Aim) -> bool {
        let Some(peer) = self
            .multiplayer
            .session
            .as_ref()
            .and_then(|session| session.peer_pose_for_action(member, epoch, aim))
        else {
            return false;
        };
        let Some(layout) = self.multiplayer.world.members.get(member) else {
            return false;
        };
        let Some(target) = layout.lights.switch_target(slot) else {
            return false;
        };
        if !aim.matches(&peer) {
            return false;
        }
        if self.shared_live_member() != Some(member) {
            return self
                .multiplayer
                .world
                .delivery
                .guest_sight
                .as_ref()
                .is_some_and(|sight| {
                    sight.switch_visible(aim, slot, layout.items.values().copied())
                });
        }
        crate::engine::interact::nearest_target_hit_indexed(
            aim.eye(),
            aim.direction(),
            self.game.interactables().items(),
            self.game.collision_index(),
            self.game.walls(),
            self.game.door_colliders(),
        )
        .filter(|(index, _)| {
            self.game
                .interactables()
                .get(*index)
                .is_some_and(|item| item.id == target.id)
        })
        .is_some_and(|(_, reach)| {
            self.items
                .world
                .first_body_hit(aim.eye(), aim.direction(), reach)
                .is_none()
        })
    }

    fn host_switch(&mut self, member: &str, slot: u64, expected: Option<u32>) {
        let resident = self.shared_live_member() == Some(member);
        let Some(world) = self.multiplayer.world.members.get_mut(member) else {
            return;
        };
        if resident {
            world.observe_lights(self.game.entities());
        }
        let changed = world.switch(slot, expected.unwrap_or(world.light_version));
        if resident {
            if !changed.is_empty()
                && let Some(control) = world.lights.switch_target(slot)
            {
                if expected.is_none() {
                    self.game.shared_switch_gesture(
                        control,
                        self.game.player_position,
                        self.game.view_direction(),
                    );
                }
                Handling::Switch.play(&mut self.audio.system, Some(control.anchor));
            }
            for state in changed {
                let _applied = world.lights.apply(self.game.entities_mut(), state);
            }
        }
    }

    fn accept_guest_motion(
        &mut self,
        member: &str,
        slot: u64,
        version: u32,
        body: SharedBody,
        released: bool,
    ) {
        let Some(layout) = self.multiplayer.world.members.get(member) else {
            return;
        };
        let Some(current) = layout
            .items
            .get(&slot)
            .copied()
            .filter(|item| item.driver == Role::Guest && item.version == version)
        else {
            return;
        };
        let position = Vec3::from_array(body.position);
        if !layout.owned_by(slot, self.multiplayer.world.delivery.connection) {
            return;
        }
        let in_range = layout.motion_allowed(slot, version, body)
            && (current.holder.is_none()
                || self
                    .multiplayer
                    .session
                    .as_ref()
                    .and_then(|session| session.peer_pose(member))
                    .is_some_and(|peer| {
                        peer.received.elapsed() < Duration::from_secs(1)
                            && position.distance_squared(peer.pose.feet()) < 16.0
                    }));
        let resident = self.shared_live_member() == Some(member);
        let clear = in_range
            && if resident {
                self.items
                    .world
                    .shared_motion_clear(current.native_key, current.body, body)
            } else {
                self.multiplayer
                    .world
                    .delivery
                    .guest_sight
                    .as_ref()
                    .is_some_and(|sight| {
                        sight.motion_clear(slot, current.body, body, layout.items.values().copied())
                    })
            };
        let accepted = if clear {
            body
        } else if released && current.holder == Some(Role::Guest) {
            current.body.at_rest()
        } else {
            if in_range
                && !resident
                && let Some(world) = self.multiplayer.world.members.get_mut(member)
            {
                let _reclaimed = world.reclaimed(Role::Guest, slot, version);
            }
            return;
        };
        let can_continue = resident
            && self
                .items
                .world
                .shared_body_clear(current.native_key, accepted);
        let Some(world) = self.multiplayer.world.members.get_mut(member) else {
            return;
        };
        let Some(changed) = world.motion(Role::Guest, slot, version, accepted, released) else {
            return;
        };
        let state = if changed.holder.is_none() && (can_continue || (!resident && accepted.resting))
        {
            world.finish_remote_drop(slot, !resident).unwrap_or(changed)
        } else {
            changed
        };
        if resident {
            self.put_shared_body(state, Role::Host);
        }
    }

    pub(in crate::game::app) fn apply_shared_frame(
        &mut self,
        member: String,
        epoch: u32,
        frame: WorldFrame,
    ) {
        if self.shared_live_member() != Some(&member) || self.multiplayer.world.local_epoch != epoch
        {
            return;
        }
        match frame {
            WorldFrame::Records {
                items,
                lights,
                light_version,
                ready,
            } => {
                if !self
                    .multiplayer
                    .world
                    .validate_frame(&items, &lights, ready)
                {
                    self.local_gameplay_error(
                        "The host sent an incomplete or invalid shared map state".into(),
                    );
                    return;
                }
                for item in items {
                    let _applied = self.store_guest_item(item);
                }
                self.apply_guest_lights(lights, light_version);
                self.multiplayer.world.ready |= ready;
                if ready
                    && self.multiplayer.world.guest_can_play()
                    && (!self.game.entities().has_horde() || self.multiplayer.horde_scene.is_some())
                {
                    self.shared_guest_ready();
                }
            }
            WorldFrame::Pickup { ticket, item } => self.accept_pickup_reply(ticket, item, member),
            WorldFrame::Guidance { title, lines } => self.show_authored_message(title, lines),
        }
    }

    fn apply_guest_lights(&mut self, lights: Vec<SharedLight>, version: u32) {
        if let Some(world) = self
            .multiplayer
            .world
            .replica
            .as_mut()
            .filter(|world| version >= world.light_version)
        {
            let pending = &mut self.multiplayer.world.pending_switch;
            for light in lights {
                if world.lights.apply(self.game.entities_mut(), light)
                    && let Some(request) = *pending
                    && version == request.version
                    && request.sent.elapsed() < Duration::from_secs(1)
                    && world.lights.switch_controls(request.slot, light.group)
                    && let Some(control) = world.lights.switch_target(request.slot)
                {
                    self.game.shared_switch_gesture(
                        control,
                        request.aim.eye(),
                        request.aim.direction(),
                    );
                    Handling::Switch.play(&mut self.audio.system, Some(control.anchor));
                    *pending = None;
                }
            }
            world.light_version = version;
        }
    }

    pub(in crate::game::app) fn reconcile_guest_shared_lights(&mut self) {
        if self.shared_role() == Some(Role::Guest)
            && self.shared_live_member().is_some()
            && self.multiplayer.world.ready
            && let Some(replica) = &self.multiplayer.world.replica
        {
            replica.lights.reconcile_replica(self.game.entities_mut());
        }
    }

    fn accept_pickup_reply(&mut self, ticket: u32, item: Option<SharedItem>, member: String) {
        let Some((pending, slot)) = self.multiplayer.world.pending_pickup else {
            return;
        };
        if pending != ticket {
            return;
        }
        self.multiplayer.world.pending_pickup = None;
        if let Some(record) =
            item.filter(|record| record.slot == slot && record.holder == Some(Role::Guest))
            && let Some(native_key) = self.store_guest_item(record)
        {
            self.synchronize_physical_player();
            let aim = self.local_aim();
            if self
                .items
                .world
                .pickup(native_key, aim.eye(), aim.direction(), self.game.player_yaw)
            {
                self.multiplayer.world.picked_up(native_key);
                self.game.cancel_hand_gesture();
                self.play_item_sound(native_key);
                self.trace_world("shared_item_picked_up");
            } else {
                self.multiplayer.world.show_request("Pickup unavailable");
                let intent = Intent::Abandon {
                    slot,
                    version: record.version,
                };
                if let Err(error) = self.session_request(Command::WorldIntent { member, intent }) {
                    self.local_gameplay_error(error);
                }
            }
        } else {
            self.multiplayer.world.show_request("Pickup unavailable");
        }
    }

    fn store_guest_item(&mut self, mut item: SharedItem) -> Option<u64> {
        let previous = self
            .multiplayer
            .world
            .replica
            .as_mut()
            .and_then(|world| world.items.get_mut(&item.slot))?;
        if item.version < previous.version {
            return None;
        }
        let apply = item.driver != Role::Guest || previous.driver != Role::Guest;
        if previous.version != item.version {
            let _removed = self
                .multiplayer
                .world
                .released
                .remove(&(item.slot, previous.version));
        }
        item.native_key = previous.native_key;
        let revoked = previous.holder == Some(Role::Guest) && item.holder != Some(Role::Guest);
        *previous = item;
        if revoked && self.items.world.held() == Some(item.native_key) {
            let _released = self.items.world.release_held_for_reset();
        }
        if apply {
            self.put_shared_body(item, Role::Guest);
        }
        Some(item.native_key)
    }

    fn put_shared_body(&mut self, item: SharedItem, role: Role) {
        if item.driver == role && item.holder.is_none() {
            let _applied = self
                .items
                .world
                .restore_shared_release(item.native_key, item.body);
            return;
        }
        let _applied =
            self.items
                .world
                .apply_shared_body(item.native_key, item.body, item.driver != role);
    }

    pub(in crate::game::app) fn sync_shared_world(&mut self) {
        let Some(role) = self.shared_role() else {
            return;
        };
        if !self.prop_hunt_active() && self.multiplayer.world.motion_due(self.items.world.held()) {
            if self.shared_live_member().is_some() {
                self.sample_shared_world(role);
            }
            if role == Role::Host {
                self.finish_expired_remote_drops();
            }
        }
        if role != Role::Host {
            return;
        }
        self.sync_local_level_scene();
        self.multiplayer
            .world
            .distribute_changes(&mut self.multiplayer.others);
        self.for_each_link(Self::send_world_update);
    }

    fn send_world_update(&mut self) {
        if let Some((member, epoch, frame)) = self.multiplayer.world.outgoing()
            && self
                .session_request(Command::WorldState {
                    member,
                    epoch,
                    frame: frame.clone(),
                })
                .is_err()
        {
            self.multiplayer.world.retry(frame);
        }
    }

    fn finish_expired_remote_drops(&mut self) {
        let Some(member) = self.multiplayer.world.delivery.guest.clone() else {
            return;
        };
        let resident = self.shared_live_member() == Some(&member);
        let Some(world) = self.multiplayer.world.members.get_mut(&member) else {
            return;
        };
        let finished: Vec<_> = world.expired_motion().map(|item| item.slot).collect();
        for slot in finished {
            if let Some(item) = world.finish_remote_drop(slot, true)
                && resident
            {
                let _applied = self
                    .items
                    .world
                    .restore_shared_release(item.native_key, item.body);
            }
        }
    }

    fn sample_shared_world(&mut self, role: Role) {
        let Some(member) = self.shared_member().map(str::to_owned) else {
            return;
        };
        if role == Role::Host
            && let Some(world) = self.multiplayer.world.members.get_mut(&member)
        {
            world.observe_lights(self.game.entities());
        }
        let selected_world = match role {
            Role::Host => self.multiplayer.world.members.get(&member),
            Role::Guest => self
                .multiplayer
                .world
                .replica
                .as_ref()
                .filter(|_| self.multiplayer.world.ready),
        };
        let Some(world) = selected_world else {
            return;
        };
        let held = self.items.world.held();
        let samples: Vec<_> = world
            .items
            .values()
            .filter(|item| item.driver == role)
            .filter_map(|item| {
                let sample = self.items.world.sample_shared_body(item.native_key)?;
                let released = item.holder == Some(role) && held != Some(item.native_key);
                (sample != item.body || released).then_some((*item, sample, released))
            })
            .collect();
        for (item, sample, released) in samples {
            match role {
                Role::Host => {
                    if let Some(local) = self.multiplayer.world.members.get_mut(&member) {
                        let _committed =
                            local.motion(role, item.slot, item.version, sample, released);
                    }
                }
                Role::Guest => self.send_guest_motion(&member, item, sample, released),
            }
        }
    }

    fn send_guest_motion(
        &mut self,
        member: &str,
        item: SharedItem,
        body: SharedBody,
        released: bool,
    ) {
        if self
            .multiplayer
            .world
            .released
            .contains(&(item.slot, item.version))
        {
            return;
        }
        let intent = Intent::Motion {
            slot: item.slot,
            version: item.version,
            body,
            released,
        };
        if self
            .session_request(Command::WorldIntent {
                member: member.into(),
                intent,
            })
            .is_ok()
            && released
        {
            let _inserted = self
                .multiplayer
                .world
                .released
                .insert((item.slot, item.version));
        }
    }

    pub(in crate::game::app) fn shared_before_departure(&mut self) {
        let Some(role) = self.shared_role() else {
            return;
        };
        if let Some(held) = self.items.world.held()
            && let Some(level) = self.current_level.as_ref()
            && level.level.props.iter().enumerate().any(|(index, prop)| {
                crate::game::multiplayer::shared_world::shareable(prop)
                    && crate::engine::physics::prop_fracture::authored_item_key(index) == held
            })
        {
            let _released = self.items.world.release_held_for_reset();
        }
        self.sample_shared_world(role);
    }
}
