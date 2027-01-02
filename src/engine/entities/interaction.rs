//! Build and synchronize interaction targets and route local and peer requests.

use super::components::Interactable as InteractableComponent;
use super::events::{EventKind, EventRecord};
use super::id::EntityHandle;
use super::{DispatchReport, EntityWorld, WorldCommand, electrical_panels, escalators, events};
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::interact::{
    DEFAULT_INTERACTION_REACH_M, Interactable, InteractableSync, Interactables, referenced_targets,
};
use crate::engine::level::{LevelDef, LevelSurfaces, PROP_FALLBACK_SIZE};
use crate::engine::spatial::rotated_half_extents;
use glam::Vec3;

impl EntityWorld {
    /// Builds the aiming table from the loaded level.
    pub(super) fn rebuild_interactables(&mut self, level: &LevelDef) {
        let referenced = referenced_targets(level);
        let ids = level.prop_instance_ids();
        let surfaces = LevelSurfaces::new(level);
        let mut items: Vec<Interactable> = Vec::new();
        for (index, prop) in level.props.iter().enumerate() {
            if prop.electrical_panel.is_some() {
                continue;
            }
            let Some(id) = ids.get(index).map(String::as_str) else {
                continue;
            };
            let Some(handle) = self.handle_of(id) else {
                continue;
            };
            let component = self.components.interactables.get(handle);
            let is_target = referenced.iter().any(|target| target == id);
            if component.is_none() && !is_target {
                continue;
            }
            let size = prop.resolved_size(PROP_FALLBACK_SIZE);
            if !size.iter().all(|value| value.is_finite() && *value > 0.0)
                || !prop.x.is_finite()
                || !prop.y.is_finite()
                || !prop.z.is_finite()
                || !prop.rotation_degrees.is_finite()
                || !prop.pitch_degrees.is_finite()
                || !prop.roll_degrees.is_finite()
            {
                continue;
            }
            let display_name = prop
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(prop.model.as_str())
                .to_string();
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
            let (bounds, aim_size) = escalators::interaction_geometry(prop, base_y, size);
            let own_box = prop.solid.then(|| {
                WallAabb::with_y(
                    bounds.min[0],
                    bounds.min[1],
                    bounds.min[2],
                    bounds.max[0] - bounds.min[0],
                    bounds.max[1] - bounds.min[1],
                    bounds.max[2] - bounds.min[2],
                )
            });
            let anchor = Vec3::new(bounds.centre()[0], bounds.max[1] + 0.28, bounds.centre()[2]);
            let (prompt, reach, enabled) = component.map_or_else(
                || (String::new(), DEFAULT_INTERACTION_REACH_M, false),
                |item| (item.prompt.clone(), item.reach, item.enabled),
            );
            items.push(Interactable {
                id: id.to_string(),
                display_name,
                prompt,
                reach,
                anchor,
                bounds,
                yaw_degrees: prop.rotation_degrees,
                size: aim_size,
                own_box,
                door_index: None,
                leaf_range: None,
                body_range: None,
                enabled,
            });
        }
        for (door_index, door) in self.doors.iter().enumerate() {
            let Some(handle) = self.handle_of(&door.def.id) else {
                continue;
            };
            let Some(component) = self.components.interactables.get(handle) else {
                continue;
            };
            let sync = InteractableSync::from_door_collider(&door.collider());
            items.push(Interactable {
                id: door.def.id.clone(),
                display_name: door.def.id.clone(),
                prompt: component.prompt.clone(),
                reach: component.reach,
                anchor: sync.anchor,
                bounds: sync.bounds,
                yaw_degrees: 0.0,
                size: [door.def.width, door.def.height, door.def.thickness],
                own_box: None,
                door_index: Some(door_index),
                leaf_range: None,
                body_range: None,
                enabled: component.enabled,
            });
        }
        self.interactables = Interactables::with_items(items);
        self.sync_elevator_controls();
        self.sync_leaf_ranges();
    }

    /// Adds, drops and refreshes aiming entries after runtime spawns,
    /// despawns and enable/disable changes.
    pub(super) fn rebuild_interactables_from_tables(&mut self) {
        if self.interactables.is_empty() && self.components.interactables.is_empty() {
            return;
        }
        // Refresh enable flags and drop entries whose entity is gone.
        let mut items: Vec<Interactable> = self
            .interactables
            .items()
            .iter()
            .filter(|item| self.handle_of(&item.id).is_some())
            .cloned()
            .collect();
        for item in &mut items {
            if let Some(handle) = self.handle_of(&item.id)
                && let Some(component) = self.components.interactables.get(handle)
            {
                item.enabled = component.enabled
                    && !self
                        .components
                        .carries
                        .get(handle)
                        .is_some_and(|carry| carry.retired);
                item.prompt.clone_from(&component.prompt);
                item.reach = component.reach;
            }
        }
        // Append new entities (runtime spawns) that carry an interactable and
        // are not represented yet.
        let mut additions: Vec<(EntityHandle, InteractableComponent)> = Vec::new();
        for (handle, component) in self.components.interactables.iter() {
            let Some(id) = self.id_of(handle) else {
                continue;
            };
            if items.iter().any(|item| item.id == id) {
                continue;
            }
            additions.push((handle, component.clone()));
        }
        for (handle, component) in additions {
            let Some(id) = self.id_of(handle).map(str::to_string) else {
                continue;
            };
            if let Some(item) = self
                .lifecycle
                .actors
                .get(&handle)
                .and_then(|actor| actor.aim.as_ref())
            {
                items.push(item.clone());
                continue;
            }
            let position = self
                .components
                .transforms
                .get(handle)
                .map_or(Vec3::ZERO, |transform| transform.position);
            let size = self
                .components
                .colliders
                .get(handle)
                .map_or(PROP_FALLBACK_SIZE, |collider| collider.size);
            let yaw = self
                .components
                .transforms
                .get(handle)
                .map_or(0.0, |transform| transform.yaw_degrees);
            let (extent_x, extent_z) = rotated_half_extents(size[0] * 0.5, size[2] * 0.5, yaw);
            items.push(Interactable {
                id: id.clone(),
                display_name: id,
                prompt: component.prompt,
                reach: component.reach,
                anchor: Vec3::new(position.x, position.y + size[1] + 0.28, position.z),
                bounds: crate::engine::spatial::Aabb {
                    min: [position.x - extent_x, position.y, position.z - extent_z],
                    max: [
                        position.x + extent_x,
                        position.y + size[1],
                        position.z + extent_z,
                    ],
                },
                size,
                yaw_degrees: yaw,
                own_box: None,
                door_index: None,
                leaf_range: None,
                body_range: None,
                enabled: component.enabled,
            });
        }
        self.interactables = Interactables::with_items(items);
        self.sync_elevator_controls();
        self.sync_leaf_ranges();
        self.refresh_guest_colliders();
        self.sync_panel_controls();
    }

    pub(super) fn rebuild_door_colliders(&mut self) {
        self.door_colliders = self.doors.colliders();
        self.door_colliders.extend(
            self.fixed_mechanisms
                .animated_doors
                .iter()
                .flat_map(|door| door.colliders().iter().copied()),
        );
        for elevator in &self.elevators {
            elevator.visit_colliders(|collider| self.door_colliders.push(collider));
        }
        self.door_colliders.extend(
            self.fixed_mechanisms
                .electrical_panels
                .iter()
                .map(crate::engine::electrical_panel::Panel::leaf),
        );
        self.guest_collider_start = self.door_colliders.len();
        self.refresh_guest_colliders();
        self.sync_leaf_ranges();
        self.sync_panel_controls();
    }

    pub(super) fn refresh_guest_colliders(&mut self) {
        self.publish_guest_colliders(None);
    }

    pub(super) fn publish_guest_colliders(&mut self, prey_bodies: Option<&[Option<DoorCollider>]>) {
        self.door_colliders.truncate(self.guest_collider_start);
        for guest in &self.guests {
            let start = self.door_colliders.len();
            if self.physics_actors.contains_key(&guest.state.id) {
                self.interactables
                    .sync_body_range(&guest.state.id, start, start);
                continue;
            }
            self.door_colliders
                .extend_from_slice(guest.posed_colliders());
            self.interactables
                .sync_body_range(&guest.state.id, start, self.door_colliders.len());
            if let Some(index) = self.interactables.index_of(&guest.state.id) {
                let _updated = self.interactables.set_live_pose(
                    index,
                    guest.state.position,
                    guest.state.yaw.to_degrees(),
                );
            }
        }
        for (index, feltling) in self.feltlings.iter().enumerate() {
            let start = self.door_colliders.len();
            let body = if self.physics_actors.contains_key(&feltling.state.id) {
                None
            } else {
                prey_bodies
                    .and_then(|bodies| bodies.get(index))
                    .map_or_else(|| feltling.collider(), |body| *body)
            };
            self.door_colliders.extend(body);
            self.interactables.sync_body_range(
                &feltling.state.id,
                start,
                self.door_colliders.len(),
            );
        }
    }

    fn sync_leaf_ranges(&mut self) {
        // Authored indices remain stable for purchases and checkpoints.
        // Aim against the compact live list, with an empty range for a
        // purchased leaf. Rebind subsequent doors on reset as well.
        let mut start = 0_usize;
        let mut priced = false;
        for door in &self.doors {
            priced |= door.def.horde_price.is_some();
            let end = start.saturating_add(usize::from(door.has_leaf()));
            if priced {
                self.interactables
                    .sync_leaves(&door.def.id, start, end, &self.door_colliders);
            }
            start = end;
        }
        for door in &self.fixed_mechanisms.animated_doors {
            let end = start.saturating_add(door.colliders().len());
            self.interactables
                .sync_leaves(&door.id, start, end, &self.door_colliders);
            start = end;
        }
    }

    pub(super) fn sync_door_interactables(&mut self) {
        if self.doors.is_empty() {
            return;
        }
        let mut leaves = self.door_colliders.iter();
        for (index, door) in self.doors.iter().enumerate() {
            if !door.has_leaf() {
                continue;
            }
            let Some(collider) = leaves.next() else {
                continue;
            };
            let phase = door.phase();
            let id = door.def.id.clone();
            let prompt = self
                .components
                .interactables
                .get(
                    self.handle_of(&id)
                        .unwrap_or(EntityHandle::from_parts(0, 0)),
                )
                .map_or_default(|component| component.prompt.clone());
            let _sync_door_status =
                self.interactables
                    .sync_door(index, collider, phase, Some(&prompt));
        }
    }

    // ---- accessors -----------------------------------------------------

    /// Runs the interaction on the aimed-at instance, if any.
    pub fn dispatch_interaction(&mut self, target: Option<usize>) -> Option<DispatchReport> {
        self.dispatch_interaction_from(target, None)
    }

    /// Shared interaction dispatch with the interacting occupant's world
    /// position. The action owner remains the aimed entity.
    pub fn dispatch_interaction_from(
        &mut self,
        target: Option<usize>,
        origin: Option<Vec3>,
    ) -> Option<DispatchReport> {
        self.dispatch_interaction_inner(target, origin, None)
    }

    fn dispatch_interaction_inner(
        &mut self,
        target: Option<usize>,
        origin: Option<Vec3>,
        peer: Option<std::sync::mpsc::SyncSender<events::PeerGuidance>>,
    ) -> Option<DispatchReport> {
        let local = peer.is_none();
        let index = target?;
        let item = self.interactables.get(index)?;
        let id = item.id.clone();
        let centre = Vec3::from_array(item.bounds.centre());
        if let Some(report) = self.dispatch_elevator(&id, origin) {
            return Some(report);
        }
        if local && self.events.interaction_backlog_full() {
            crate::engine::logging::warn("[interact] too many pending interactions");
            return Some(DispatchReport {
                interaction_refused: true,
                ..DispatchReport::default()
            });
        }
        let panel_power = match self.begin_panel_use(&id) {
            electrical_panels::PanelUse::Other => None,
            electrical_panels::PanelUse::Unavailable => return None,
            electrical_panels::PanelUse::Door => {
                return Some(DispatchReport {
                    actions_run: 1,
                    ..DispatchReport::default()
                });
            }
            electrical_panels::PanelUse::Lever(power) => Some(power),
        };
        let handle = self.handle_of(&id)?;
        let position = self
            .components
            .transforms
            .get(handle)
            .map_or(Vec3::ZERO, |transform| transform.position);
        self.note_stimulus(position, 8.0, "interact", Some(handle));
        let powered = self.interact_circuit_power(handle, panel_power);
        let event = EventRecord {
            generation: self.generation,
            kind: EventKind::Interact,
            subject: handle,
            key: panel_power
                .map_or("", |on| if on { "on" } else { "off" })
                .into(),
            actor: Some(crate::engine::ai::PLAYER_TARGET_HANDLE),
            origin: origin.filter(|point| point.is_finite()),
            depth: 0,
            trigger_visit: None,
        };
        let source = std::sync::Arc::new(events::Interaction::new(centre, peer));
        if powered {
            source.click(&mut self.switch_clicks);
        }
        self.events.push_interaction(event, source.clone(), local);
        let mut report = self.dispatch_interaction_events(source);
        if powered {
            report.actions_run = report.actions_run.saturating_add(1);
            report.lights_toggled = report.lights_toggled.saturating_add(1);
        }
        Some(report)
    }

    pub(crate) fn dispatch_peer_interaction(
        &mut self,
        target: usize,
        origin: Vec3,
        peer: std::sync::mpsc::SyncSender<events::PeerGuidance>,
    ) -> Option<DispatchReport> {
        self.dispatch_interaction_inner(Some(target), Some(origin), Some(peer))
    }

    /// Republishes AI, spawned and sequence-controlled aim poses from transforms.
    pub(super) fn sync_transformed_interactables(&mut self) {
        for index in 0..self.interactables.len() {
            let Some(item) = self.interactables.get(index) else {
                continue;
            };
            if item.door_index.is_some()
                || self.physics_actors.contains_key(&item.id)
                || self.fixed_mechanisms.escalator_slots.contains_key(&item.id)
                || self
                    .electrical_panels()
                    .iter()
                    .any(|panel| panel.id == item.id)
            {
                continue;
            }
            let Some(transform) = self
                .handle_of(&item.id)
                .and_then(|handle| self.components.transforms.get(handle))
                .copied()
            else {
                continue;
            };
            let _live_pose_changed =
                self.interactables
                    .set_live_pose(index, transform.position, transform.yaw_degrees);
        }
    }

    /// Republishes every routed interactable's live pose.
    pub fn sync_routed_interactables(&mut self) {
        for (route_index, route) in self.routes.routes().iter().enumerate() {
            if self.physics_actors.contains_key(&route.instance_id) {
                continue;
            }
            let Some(state) = self.route_states.get(route_index) else {
                continue;
            };
            if let Some(handle) = self.names.get(&route.instance_id)
                && let Some(transform) = self.components.transforms.get_mut(handle)
            {
                transform.position = state.position;
                transform.yaw_degrees = state.yaw.to_degrees();
                if let Some(entity) = self.dynamic_key(handle) {
                    self.commands.push(WorldCommand::SetDynamicTransform {
                        entity,
                        position: state.position,
                        yaw_degrees: state.yaw.to_degrees(),
                    });
                }
            }
            let Some(item_index) = self.interactables.index_of(&route.instance_id) else {
                continue;
            };
            let _live_pose_changed = self.interactables.set_live_pose(
                item_index,
                state.position,
                state.yaw.to_degrees(),
            );
        }
    }
}
