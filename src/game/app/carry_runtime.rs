//! Atomic physical ownership and posed-node presentation for authored NPCs.
//! The item remains the original rendered resource: no clone or replacement.

use std::collections::BTreeMap;

use glam::{EulerRot, Mat4, Quat, Vec2, Vec3};

use super::FrameLoop;
use crate::engine::entities::carry::{
    GRIP_ALIGNMENT_SECONDS, floor_bell_grip_target, grip_alignment_weight,
};
use crate::engine::{
    collision::WallAabb,
    level::LevelDef,
    materials::MaterialTable,
    physics::{ItemPose, ItemWorld},
    render::Renderer,
    scene::{AuthoredGrip, GestureKind, ReplicaPose},
    spatial::Aabb,
};
use crate::game::multiplayer::scene::{CarryDisplay, SocketGrip};

struct Attachment {
    key: u64,
    item: String,
    socket: String,
    rotation_degrees: [f32; 3],
    local: Mat4,
    alignment: Option<GripAlignment>,
    retirement_requested: bool,
    retired: bool,
    bounds: Option<Aabb>,
    character_bounds: Option<Aabb>,
    item_bounds: Option<Aabb>,
    hidden: bool,
    reset: OwnedItemReset,
    operation: Option<crate::engine::ai::controller::OperationToken>,
}

/// Contact retains the loose item's exact pose, then continuously seats it in
/// the authored grip during the lift. A contact offset must not become a
/// permanent gap between the fingers and the held item.
pub struct GripAlignment {
    start: Mat4,
    pub(crate) target: Mat4,
    elapsed: f32,
    first_sample: bool,
}

impl GripAlignment {
    pub(crate) const fn new(start: Mat4, target: Mat4) -> Self {
        Self {
            start,
            target,
            elapsed: 0.0,
            first_sample: true,
        }
    }

    pub(crate) fn for_bells(start: Mat4, target: Mat4) -> Self {
        // Match the strap direction selected by the reach. Preserve it during
        // the lift instead of turning the bells end over end into the grip.
        let aligned = if start.x_axis.dot(target.x_axis) < 0.0 {
            target.mul_mat4(&Mat4::from_rotation_y(std::f32::consts::PI))
        } else {
            target
        };
        Self::new(start, aligned)
    }

    pub(crate) fn advance(&mut self, delta: f32) -> Mat4 {
        if self.first_sample {
            self.first_sample = false;
            return self.start;
        }
        self.elapsed = delta
            .max(0.0)
            .mul_add(1.0, self.elapsed)
            .min(GRIP_ALIGNMENT_SECONDS);
        if self.elapsed >= GRIP_ALIGNMENT_SECONDS {
            return self.target;
        }
        let eased = grip_alignment_weight(self.elapsed);
        let (_, start_rotation, start_position) = self.start.to_scale_rotation_translation();
        let (_, target_rotation, target_position) = self.target.to_scale_rotation_translation();
        Mat4::from_rotation_translation(
            start_rotation.slerp(target_rotation, eased),
            start_position.lerp(target_position, eased),
        )
    }
}

/// Original authored body contract captured before physical ownership leaves.
pub struct OwnedItemReset {
    pub(crate) definition: crate::engine::physics::PhysicsDef,
    pub(crate) bounds: (Vec3, Vec3),
    pub(crate) pose: crate::engine::physics::ItemPose,
    pub(crate) scale: f32,
    pub(crate) fracture: Option<crate::engine::physics::prop_fracture::Breakable>,
}

impl OwnedItemReset {
    pub(crate) fn restore(
        &self,
        physics: &mut crate::engine::physics::ItemWorld,
        key: u64,
        live: Option<crate::engine::physics::ItemPose>,
    ) -> Result<(), String> {
        if let Some(live_pose) = live {
            physics.restore_transferred(
                key,
                &self.definition,
                self.bounds,
                self.pose,
                live_pose,
                self.scale,
            )?;
        } else {
            physics.spawn_authored_oriented(
                key,
                &self.definition,
                self.bounds,
                self.pose.position,
                self.pose.rotation,
                self.scale,
            )?;
        }
        if let Some(fracture) = self.fracture {
            physics.register_breakable(key, fracture, self.scale);
        }
        Ok(())
    }
}

struct RestoredCarry {
    actor: String,
    key: u64,
    pose: crate::engine::physics::ItemPose,
}

pub struct CarryPlacement<'a> {
    pub(crate) actor: &'a str,
    pub(crate) socket: &'a str,
    pub(crate) grip: Mat4,
    pub(crate) authored_position: Vec3,
    pub(crate) original: &'a OwnedItemReset,
}

impl CarryPlacement<'_> {
    fn pose(&self, renderer: &Renderer) -> Option<ItemPose> {
        let socket = renderer.character_socket_transform(self.actor, self.socket)?;
        let (_, rotation, position) = socket.mul_mat4(&self.grip).to_scale_rotation_translation();
        Some(ItemPose { position, rotation })
    }
}

/// A request follows the actual posed grip, rather than a wall-clock delay.
pub struct ContactMotion {
    start: Vec3,
    previous: Vec3,
    expected: Option<Vec3>,
    tabletop: bool,
    bell_window: Option<(f32, f32)>,
}

impl ContactMotion {
    pub(crate) const fn new(position: Vec3) -> Self {
        Self {
            start: position,
            previous: position,
            expected: None,
            tabletop: false,
            bell_window: None,
        }
    }

    pub(crate) fn use_bell_window(&mut self, clip: &str) {
        self.bell_window = match clip {
            "pick_up_tabletop" | "set_down_tabletop" => Some((0.59, 0.85)),
            "pick_up_floor" | "set_down_floor" => Some((0.72, 1.02)),
            _ => None,
        };
    }

    pub(crate) const fn uses_bell_window(&self) -> bool {
        self.bell_window.is_some()
    }

    pub(crate) fn fit_pickup(
        &self,
        renderer: &mut crate::engine::render::Renderer,
        actor: &str,
        clip: &str,
        loose: crate::engine::physics::ItemPose,
        grip: Mat4,
    ) -> bool {
        if !self.uses_bell_window() {
            return true;
        }
        let Some(weight) = self.bell_reach_weight(renderer, actor, clip) else {
            return false;
        };
        let item = if clip == "pick_up_floor" {
            floor_bell_grip_target(loose)
        } else {
            Mat4::from_rotation_translation(loose.rotation, loose.position)
        };
        renderer
            .fit_feltling_bell_reach(actor, grip, item, weight)
            .is_some_and(|error| error <= 0.02)
    }

    fn bell_reach_weight(&self, renderer: &Renderer, actor: &str, clip: &str) -> Option<f32> {
        let (start, end) = self.bell_window?;
        let time = renderer.character_clip_time(actor, clip)?;
        let amount = ((time - start + 0.20) / 0.20).clamp(0.0, 1.0);
        (amount > 0.0 && time <= end).then_some(amount.powi(2) * amount.mul_add(-2.0, 3.0))
    }

    pub(crate) fn update_placement(
        &mut self,
        renderer: &mut Renderer,
        world: &ItemWorld,
        placement: &CarryPlacement<'_>,
        clip: &str,
        delta: f32,
    ) -> Option<(ItemPose, bool)> {
        let authored = placement.pose(renderer)?;
        let at_contact = self.at_frame_contact(
            renderer,
            placement.actor,
            clip,
            placement.authored_position,
            delta,
        );
        if !self.uses_bell_window() {
            return Some((authored, at_contact));
        }
        let Some(weight) = self.bell_reach_weight(renderer, placement.actor, clip) else {
            return Some((authored, false));
        };
        let original = placement.original;
        let Some(support) = world.transferred_support_pose(
            &original.definition,
            original.bounds,
            original.scale,
            authored,
        ) else {
            return Some((authored, false));
        };
        let target = Mat4::from_rotation_translation(support.rotation, support.position);
        let fitted =
            renderer.fit_feltling_bell_reach(placement.actor, placement.grip, target, weight);
        let displayed = placement.pose(renderer)?;
        let ready = at_contact
            && fitted.is_some_and(|error| error <= 0.02)
            && displayed.position.distance(support.position) <= 0.003;
        Some((displayed, ready))
    }

    pub(crate) fn at_frame_contact(
        &mut self,
        renderer: &crate::engine::render::Renderer,
        actor: &str,
        clip: &str,
        position: Vec3,
        delta: f32,
    ) -> bool {
        let contact = self.at_contact(position, delta);
        contact
            && self.bell_window.is_none_or(|(start, end)| {
                renderer
                    .character_clip_time(actor, clip)
                    .is_some_and(|time| (start..=end).contains(&time))
            })
    }

    pub(crate) const fn expect_placement(&mut self, contact: Vec3, tabletop: bool) {
        self.expected = Some(contact);
        self.tabletop = tabletop;
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "world and animated socket positions are finite; a non-finite result cannot enter the ordered contact window"
    )]
    pub(crate) fn at_contact(&mut self, position: Vec3, delta: f32) -> bool {
        let moved = position.distance(self.start) >= 0.08;
        let speed = if delta > 0.0 {
            position.distance(self.previous) / delta
        } else {
            f32::INFINITY
        };
        self.previous = position;
        moved
            && speed < 0.12
            && self.expected.is_none_or(|expected| {
                if self.tabletop {
                    // A loose approximation accepts the beginning of the reach,
                    // when the prop is still below a Feltling-height support.
                    let error = position - expected;
                    glam::Vec2::new(error.x, error.z).length() <= 0.085
                        && (-0.026..=0.06).contains(&error.y)
                } else {
                    position.distance(expected) <= 0.18
                }
            })
    }
}

pub fn contact_clip<'a>(
    game: &'a crate::game::Game,
    renderer: &crate::engine::render::Renderer,
    actor: &str,
    prefix: &str,
) -> Option<&'a str> {
    game.entity_frames()
        .iter()
        .find(|frame| frame.instance_id == actor)
        .and_then(|frame| frame.cue.as_ref())
        .and_then(crate::engine::entity::PoseCue::clip_name)
        .filter(|name| name.starts_with(prefix) && renderer.character_has_clip(actor, name))
}

pub fn authored_grip(def: &crate::engine::level::CarryDef) -> Mat4 {
    let [x, y, z] = def.rotation_degrees.map(f32::to_radians);
    Mat4::from_rotation_translation(
        Quat::from_euler(EulerRot::XYZ, x, y, z),
        Vec3::from_array(def.offset),
    )
}

#[derive(Default)]
pub(super) struct CarryRuntime {
    attachments: BTreeMap<String, Attachment>,
    replicas: BTreeMap<u64, bool>,
    pending_pickups: BTreeMap<String, ContactMotion>,
    loose_operations: BTreeMap<String, crate::engine::ai::controller::OperationToken>,
    loose_items: BTreeMap<String, String>,
    pending_uses: BTreeMap<
        crate::engine::ai::controller::OperationToken,
        crate::engine::ai::authoring::UsePoint,
    >,
    pending_putdowns: BTreeMap<String, ContactMotion>,
    occluders: Vec<WallAabb>,
    item_groups: BTreeMap<String, String>,
}

/// Only explicit uncut walls can hide an entire assembly. A roof profile
/// approximated by a collision prism is never proof of visual occlusion.
fn opaque_walls(level: &LevelDef, materials: &MaterialTable) -> Vec<WallAabb> {
    let mut occluders = Vec::new();
    let mut uncertain = Vec::new();
    let opaque = |id: &str| {
        materials.entry_of(id).is_some_and(|material| {
            material.alpha.mode == crate::engine::materials::AlphaMode::Opaque
        })
    };
    for wall in &level.walls {
        let height = wall.height.unwrap_or_default();
        let bounds = WallAabb::with_y(wall.x, wall.y, wall.z, wall.width, height, wall.depth);
        if !opaque(wall.material.as_deref().unwrap_or(&level.defaults.wall))
            || !wall.faces.values().all(|id| opaque(id))
        {
            uncertain.push(bounds);
        } else if height > 0.0 && wall.openings.is_empty() {
            occluders.push(bounds);
        }
    }
    for wall in &level.wall_segments {
        let Some(frame) = wall.frame() else {
            continue;
        };
        let height = wall.height.unwrap_or_default();
        let solid = frame.footprint().solid(wall.y, wall.y + height);
        if !opaque(wall.material.as_deref().unwrap_or(&level.defaults.wall))
            || !wall.faces.values().all(|id| opaque(id))
        {
            uncertain.push(solid);
        } else if height > 0.0 {
            occluders.push(solid);
        }
    }
    if uncertain.is_empty() {
        return occluders;
    }
    // Face ownership at a join can give the visible surface to a nonopaque
    // neighbour. Conservatively exclude even touching plan bounds here.
    let index = crate::engine::collision_index::CollisionIndex::build(&uncertain);
    occluders.retain(|wall| {
        let mut ambiguous = false;
        index.for_each_swept_disc(
            Vec2::new(wall.min_x, wall.min_z),
            Vec2::new(wall.max_x, wall.max_z),
            0.0,
            &uncertain,
            |other| {
                ambiguous |= wall.min_x <= other.max_x
                    && wall.max_x >= other.min_x
                    && wall.min_z <= other.max_z
                    && wall.max_z >= other.min_z;
            },
        );
        !ambiguous
    });
    occluders
}

impl CarryRuntime {
    pub(super) fn from_level(level: &LevelDef, materials: &MaterialTable) -> Self {
        let occluders = opaque_walls(level, materials);
        let item_groups = level
            .props
            .iter()
            .zip(level.prop_instance_ids())
            .filter_map(|(prop, id)| Some((id, prop.physics.as_ref()?.reset_group.clone()?)))
            .collect();
        Self {
            attachments: BTreeMap::new(),
            replicas: BTreeMap::new(),
            pending_pickups: BTreeMap::new(),
            loose_operations: BTreeMap::new(),
            loose_items: BTreeMap::new(),
            pending_uses: BTreeMap::new(),
            pending_putdowns: BTreeMap::new(),
            occluders,
            item_groups,
        }
    }

    /// Only socket-local presentation crosses the scene channel. The
    /// original body and its custody remain in the host's carry runtime.
    pub(super) fn display_grips(&self) -> impl Iterator<Item = CarryDisplay<'_>> {
        self.attachments
            .iter()
            .map(|(id, attachment)| CarryDisplay {
                actor: id,
                key: attachment.key,
                grip: (!attachment.retired).then_some(SocketGrip {
                    socket: &attachment.socket,
                    local: attachment.local,
                    seated_degrees: attachment.rotation_degrees,
                }),
            })
    }

    pub(super) fn sync_replicas<'a>(
        &mut self,
        renderer: &mut Renderer,
        world: &ItemWorld,
        carries: impl Iterator<Item = CarryDisplay<'a>>,
    ) {
        for CarryDisplay {
            actor,
            key,
            grip: attachment,
        } in carries
        {
            if world.held() == Some(key)
                || !world
                    .body_motion(key)
                    .is_some_and(crate::engine::physics::BodyMotion::is_movable)
            {
                continue;
            }
            let pose = if let Some(grip) = attachment {
                // A host spawn may exist only in the guest's renderer.
                let Some(socket) = renderer.character_socket_transform(actor, grip.socket) else {
                    continue;
                };
                ReplicaPose::Carried(socket.mul_mat4(&grip.local))
            } else {
                ReplicaPose::Retired
            };
            if renderer.pose_replica(key, pose) {
                let _previous = self.replicas.insert(key, true);
                if let Some(grip) = attachment {
                    renderer.set_authored_grip(
                        actor,
                        AuthoredGrip::load(key, grip.socket, grip.seated_degrees),
                    );
                }
            }
        }
        // Clear a stale view on release, loss of the socket, or disconnect.
        self.replicas.retain(|&key, updated| {
            let keep = std::mem::take(updated);
            if !keep {
                let _restored = renderer.pose_replica(key, ReplicaPose::Physical);
            }
            keep
        });
    }

    pub(super) fn has_attachment(&self, id: &str) -> bool {
        self.attachments.contains_key(id)
    }

    pub(super) fn owns_group(&self, group: &str) -> bool {
        self.attachments.values().any(|attachment| {
            self.item_groups
                .get(&attachment.item)
                .is_some_and(|owned| owned == group)
        })
    }

    /// Restores only transferred bodies; the caller reuses their render keys.
    /// On failure, newly restored bodies are rolled back and custody remains.
    fn restore_items(
        &mut self,
        physics: &mut crate::engine::physics::ItemWorld,
    ) -> Result<Vec<RestoredCarry>, String> {
        self.pending_pickups.clear();
        self.loose_operations.clear();
        self.loose_items.clear();
        self.pending_uses.clear();
        self.pending_putdowns.clear();
        let mut restored: Vec<RestoredCarry> = Vec::with_capacity(self.attachments.len());
        for (actor, attachment) in &self.attachments {
            let original = &attachment.reset;
            if let Err(problem) = original.restore(physics, attachment.key, None) {
                for previous in &restored {
                    let _removed = physics.remove(previous.key);
                }
                return Err(format!(
                    "Cannot restore NPC-owned item '{}': {problem}",
                    attachment.item
                ));
            }
            restored.push(RestoredCarry {
                actor: actor.clone(),
                key: attachment.key,
                pose: original.pose,
            });
        }
        self.attachments.clear();
        Ok(restored)
    }

    pub(super) fn diagnostics(
        &self,
        renderer: &crate::engine::render::Renderer,
    ) -> serde_json::Value {
        serde_json::json!({
            "opaque_uncut_walls":self.occluders.len(),
            "pending_pickups":self.pending_pickups.keys().collect::<Vec<_>>(),
            "pending_uses":self.pending_uses.iter().map(|(token,point)|serde_json::json!({"serial":token.serial,"target":point.target,"expected_contact":point.contact,"socket":point.socket})).collect::<Vec<_>>(),
            "pending_putdowns":self.pending_putdowns.keys().collect::<Vec<_>>(),
            "putdown_contacts":self.pending_putdowns.iter().map(|(actor,motion)|serde_json::json!({"actor":actor,"expected":motion.expected.map(|point|point.to_array()),"last_grip":motion.previous.to_array()})).collect::<Vec<_>>(),
            "attachments":self.attachments.iter().map(|(actor,attachment)| serde_json::json!({
                "actor":actor,"item":attachment.item,"key":attachment.key,"socket":attachment.socket,
                "socket_world":renderer.character_socket_transform(actor, &attachment.socket).map(|m| m.to_cols_array_2d()),
                "grip_local":attachment.local.to_cols_array_2d(),
                "retirement_requested":attachment.retirement_requested,"retired":attachment.retired,
                "whole_assembly_hidden":attachment.hidden,
                "item_mesh_visible":renderer.runtime_model_lighting_snapshot(attachment.key)
                    .and_then(|snapshot| snapshot.get("live").and_then(|live| live.get("visible")).and_then(serde_json::Value::as_bool)),
                "character_bounds":attachment.character_bounds.map(|bounds| serde_json::json!({"min":bounds.min,"max":bounds.max})),
                "item_bounds":attachment.item_bounds.map(|bounds| serde_json::json!({"min":bounds.min,"max":bounds.max})),
                "assembly_bounds":attachment.bounds.map(|bounds| serde_json::json!({"min":bounds.min,"max":bounds.max})),
            })).collect::<Vec<_>>()
        })
    }
}

impl FrameLoop<'_> {
    pub(super) fn restore_carry_visibility(&mut self, level: &LevelDef) {
        for (prop, id) in level.props.iter().zip(level.prop_instance_ids()) {
            if prop
                .components
                .iter()
                .any(|component| matches!(component, crate::engine::level::ComponentDef::Carry(_)))
            {
                let _restored = self.renderer.set_character_visible(&id, true);
            }
        }
    }

    pub(super) fn carry_group_command_blocked(&mut self, group: &str) -> bool {
        if !self.items.carry.owns_group(group) {
            return false;
        }
        crate::engine::logging::event(format!(
            "[physics] group '{group}' refused: an NPC owns a member; use a full map reset"
        ));
        self.trace.record(
            "physics_group_owned_refusal",
            self.load_generation,
            &serde_json::json!({"group":group,"reason":"npc_owned_item","atomic":true}).to_string(),
        );
        true
    }

    pub(super) fn reset_carry_assemblies(&mut self) {
        match self.items.carry.restore_items(&mut self.items.world) {
            Ok(restored) => {
                for item in restored {
                    let _actor_restored = self.renderer.set_character_visible(&item.actor, true);
                    let _prop_restored = self.renderer.set_runtime_model_visible(item.key, true);
                    let _pose_restored = self.renderer.set_runtime_model_pose(
                        item.key,
                        item.pose.position.to_array(),
                        item.pose.rotation.to_array(),
                    );
                }
                self.items.input.invalidate();
                self.items.target = None;
                self.observe_held_item();
            }
            Err(problem) => {
                self.fatal_error = Some(problem);
                self.game.stop();
            }
        }
    }

    fn carry_item_reset(&mut self, item: &str) -> Option<OwnedItemReset> {
        let loaded = self.current_level.as_ref()?;
        let level = &loaded.level;
        let identities = level.prop_instance_ids();
        let prop = level
            .props
            .iter()
            .zip(&identities)
            .find_map(|(prop, identity)| (identity == item).then_some(prop))?;
        let definition = loaded
            .catalog
            .assets()
            .fitted_pickup_physics(&prop.model, prop.physics.as_ref()?)
            .into_owned();
        let (minimum, maximum) = self.renderer.rigid_runtime_model_bounds(&prop.model).ok()?;
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        Some(OwnedItemReset {
            definition,
            bounds: (Vec3::from_array(minimum), Vec3::from_array(maximum)),
            pose: crate::engine::physics::ItemPose {
                position: Vec3::new(
                    prop.x,
                    surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                    prop.z,
                ),
                rotation: prop.orientation(),
            },
            scale: prop.scale,
            fracture: crate::engine::physics::prop_fracture::eligible(prop),
        })
    }

    fn carry_assets_ready(
        &mut self,
        target: &str,
        definition: &crate::engine::level::CarryDef,
        key: u64,
    ) -> bool {
        if self
            .renderer
            .character_socket_transform(target, &definition.socket)
            .is_some()
            && self
                .renderer
                .character_has_clip(target, &definition.idle_clip)
            && self
                .renderer
                .character_has_clip(target, &definition.walk_clip)
            && self.renderer.runtime_model_world_bounds(key).is_some()
        {
            return true;
        }
        crate::engine::logging::warn_once(
            format!("carry:{target}"),
            format!(
                "[carry] '{target}' handoff refused: socket '{}', clips '{}'/'{}', or actual item render resource could not resolve",
                definition.socket, definition.idle_clip, definition.walk_clip
            ),
        );
        self.trace_world("npc_handoff_asset_refusal");
        false
    }

    pub(super) fn observe_held_item(&mut self) {
        let identity = self.items.world.held().and_then(|key| {
            self.items
                .authored
                .iter()
                .find(|(body, _, _)| *body == key)
                .map(|(_, id, _)| id.clone())
        });
        self.game.entities_mut().observe_held_item(identity);
    }

    fn handoff_reachable(&mut self, target: &str, key: u64, loose_pickup: bool) -> bool {
        if loose_pickup {
            let Some(actor) = self
                .game
                .entity_frames()
                .iter()
                .find(|frame| frame.instance_id == target)
                .and_then(|frame| frame.transform)
                .map(|(position, _)| position)
            else {
                return false;
            };
            let mut nearby = false;
            self.items.world.for_each_pose(|body, pose| {
                if body == key {
                    nearby = pose.position.distance(actor) < 1.7;
                }
            });
            if !nearby {
                return false;
            }
        } else {
            if self.items.world.held() != Some(key) {
                return false;
            }
            self.synchronize_physical_player();
            let blocker = self.items.world.first_unheld_body_hit(
                self.game.player_position,
                self.game.view_direction(),
                crate::engine::interact::MAX_INTERACTION_REACH_M,
            );
            if !self
                .game
                .carried_door_target(blocker.map(|(_, distance)| distance))
                .is_some_and(|(index, _)| {
                    self.game
                        .interactables()
                        .get(index)
                        .is_some_and(|item| item.id == target)
                })
            {
                return false;
            }
        }
        true
    }

    fn grip_transform(&self, target: &str) -> Option<Mat4> {
        let handle = self.game.entities().handle_of(target)?;
        let def = &self.game.entities().components().carries.get(handle)?.def;
        let socket = self
            .renderer
            .character_socket_transform(target, &def.socket)?;
        Some(socket.mul_mat4(&authored_grip(def)))
    }

    fn contact_clip(&self, target: &str, prefix: &str) -> bool {
        self.game
            .entity_frames()
            .iter()
            .find(|frame| frame.instance_id == target)
            .and_then(|frame| frame.cue.as_ref())
            .and_then(crate::engine::entity::PoseCue::clip_name)
            .is_some_and(|name| name.starts_with(prefix))
    }

    pub(super) fn pickup_ai_item(
        &mut self,
        token: crate::engine::ai::controller::OperationToken,
        item: &str,
    ) {
        if !self.game.entities().ai_pickup_valid(token, item) {
            return;
        }
        let Some(actor) = self.game.entities().id_of(token.owner).map(str::to_string) else {
            return;
        };
        let Some(clip) = contact_clip(self.game, self.renderer, &actor, "pick_up_") else {
            return;
        };
        let bell_clip = self
            .game
            .entities()
            .ai_feltling_bells(token, item)
            .then(|| clip.to_owned());
        let _previous = self
            .items
            .carry
            .loose_operations
            .insert(actor.clone(), token);
        let _cancelled = self.items.carry.pending_pickups.remove(&actor);
        let _old_item = self
            .items
            .carry
            .loose_items
            .insert(actor.clone(), item.to_string());
        self.handoff_item(&actor);
        if let Some(fitted_clip) = bell_clip
            && let Some(motion) = self.items.carry.pending_pickups.get_mut(&actor)
        {
            motion.use_bell_window(&fitted_clip);
        }
    }
    pub(super) fn handoff_item(&mut self, target: &str) {
        if self.items.carry.has_attachment(target) {
            return;
        }
        if self.contact_clip(target, "pick_up_") {
            if let Some(grip) = self.grip_transform(target) {
                let _request = self
                    .items
                    .carry
                    .pending_pickups
                    .entry(target.to_string())
                    .or_insert_with(|| ContactMotion::new(grip.transform_point3(Vec3::ZERO)));
            }
        } else {
            self.handoff_item_now(target, false);
        }
    }

    fn loose_pickup_policy(
        &self,
        target: &str,
        item: &str,
        key: u64,
        npc_only: bool,
    ) -> Option<(bool, Option<crate::engine::ai::controller::OperationToken>)> {
        let operation = self.items.carry.loose_operations.get(target).copied();
        if operation.is_some_and(|token| !self.game.entities().ai_pickup_valid(token, item)) {
            return None;
        }
        let loose = npc_only || operation.is_some();
        if loose && self.items.world.held() == Some(key) {
            return None;
        }
        Some((loose, operation))
    }
    fn carry_attachment_pose(
        &self,
        target: &str,
        key: u64,
        def: &crate::engine::level::CarryDef,
        preserve_pose: bool,
    ) -> Option<(Mat4, Mat4)> {
        let grip = authored_grip(def);
        let local = if preserve_pose {
            let socket = self
                .renderer
                .character_socket_transform(target, &def.socket)?;
            let mut original_pose = None;
            self.items.world.for_each_pose(|body, pose| {
                if body == key {
                    original_pose = Some(pose);
                }
            });
            let pose = original_pose?;
            // The existing item starts in exactly its pre-contact world pose.
            // Subsequent socket motion lifts that same rendered resource.
            socket.inverse().mul_mat4(&Mat4::from_rotation_translation(
                pose.rotation,
                pose.position,
            ))
        } else {
            grip
        };
        Some((grip, local))
    }

    fn transfer_to_actor(&mut self, key: u64, loose_pickup: bool) -> bool {
        if loose_pickup {
            return self.items.world.remove_movable(key);
        }
        if !self.items.world.transfer_held(key) {
            return false;
        }
        self.game.release_gesture(GestureKind::Pass);
        crate::game::audio::Handling::Release.play(&mut self.audio.system, None);
        true
    }

    fn handoff_item_now(&mut self, target: &str, preserve_pose: bool) {
        if self.items.carry.attachments.contains_key(target) {
            return;
        }
        let Some(handle) = self.game.entities().handle_of(target) else {
            return;
        };
        let Some(carry) = self.game.entities().components().carries.get(handle) else {
            return;
        };
        if carry.item.is_some() || carry.retired {
            return;
        }
        let mut def = carry.def.clone();
        if let Some(selected) = self.items.carry.loose_items.get(target) {
            def.item.clone_from(selected);
        }
        let Some(key) = self
            .items
            .authored
            .iter()
            .find(|(_, id, _)| id == &def.item)
            .map(|(key, _, _)| *key)
        else {
            return;
        };
        let Some(reset) = self.carry_item_reset(&def.item) else {
            return;
        };
        let Some((loose_pickup, operation)) =
            self.loose_pickup_policy(target, &def.item, key, reset.definition.npc_only_movement)
        else {
            return;
        };
        if !self.handoff_reachable(target, key, loose_pickup) {
            return;
        }
        if reset.definition.npc_only_movement
            && operation.is_none()
            && !self.grip_transform(target).is_some_and(|grip| {
                self.items
                    .world
                    .item_visible_from(key, grip.transform_point3(Vec3::ZERO))
            })
        {
            return;
        }
        if !self.carry_assets_ready(target, &def, key) {
            return;
        }
        let Some((authored_grip, local)) =
            self.carry_attachment_pose(target, key, &def, preserve_pose)
        else {
            return;
        };
        if !self.transfer_to_actor(key, loose_pickup) {
            return;
        }
        let item = def.item;
        let socket = def.socket;
        let fitted_bells = preserve_pose
            && operation.is_some_and(|token| self.game.entities().ai_feltling_bells(token, &item));
        let alignment = preserve_pose.then(|| {
            if fitted_bells {
                GripAlignment::for_bells(local, authored_grip)
            } else {
                GripAlignment::new(local, authored_grip)
            }
        });
        drop(self.items.carry.attachments.insert(
            target.to_string(),
            Attachment {
                key,
                item: item.clone(),
                socket,
                rotation_degrees: def.rotation_degrees,
                local,
                alignment,
                retirement_requested: false,
                retired: false,
                bounds: None,
                character_bounds: None,
                item_bounds: None,
                hidden: false,
                reset,
                operation,
            },
        ));
        let _pending = self.items.carry.loose_operations.remove(target);
        let _selected = self.items.carry.loose_items.remove(target);
        self.items.input.invalidate();
        self.items.target = None;
        if fitted_bells {
            self.renderer.begin_feltling_bell_lift(target);
        }
        self.game.entities_mut().confirm_handoff(target, &item);
        self.trace_world("npc_item_handoff");
    }

    pub(super) fn release_ai_item(
        &mut self,
        token: crate::engine::ai::controller::OperationToken,
        contact: Vec3,
    ) {
        if !self.game.entities().ai().operation_running(token) {
            return;
        }
        let Some(actor) = self.game.entities().id_of(token.owner).map(str::to_string) else {
            return;
        };
        let Some(clip) = contact_clip(self.game, self.renderer, &actor, "set_down_") else {
            return;
        };
        let bell_clip = self
            .items
            .carry
            .attachments
            .get(&actor)
            .is_some_and(|attachment| {
                self.game
                    .entities()
                    .ai_feltling_bells(token, &attachment.item)
            })
            .then(|| clip.to_owned());
        if self
            .items
            .carry
            .attachments
            .get(&actor)
            .is_some_and(|attachment| attachment.operation == Some(token))
        {
            self.release_carried_item(&actor);
            if let Some(motion) = self.items.carry.pending_putdowns.get_mut(&actor) {
                motion.expect_placement(
                    contact,
                    self.game.entities().ai_feltling_tabletop(token, contact.y),
                );
                if let Some(fitted_clip) = bell_clip {
                    motion.use_bell_window(&fitted_clip);
                }
            }
        }
    }
    pub(super) fn release_carried_item(&mut self, target: &str) {
        if !self.items.carry.has_attachment(target) {
            return;
        }
        if self.contact_clip(target, "set_down_") {
            if let Some(grip) = self.grip_transform(target) {
                let _request = self
                    .items
                    .carry
                    .pending_putdowns
                    .entry(target.to_string())
                    .or_insert_with(|| ContactMotion::new(grip.transform_point3(Vec3::ZERO)));
            }
        } else {
            self.release_carried_item_now(target);
        }
    }

    pub(super) fn release_carried_item_now(&mut self, target: &str) {
        let _removed_request = self.items.carry.pending_pickups.remove(target);
        let _removed_putdown = self.items.carry.pending_putdowns.remove(target);
        let Some(attachment) = self.items.carry.attachments.get(target) else {
            return;
        };
        if attachment.retired {
            return;
        }
        let Some(socket) = self
            .renderer
            .character_socket_transform(target, &attachment.socket)
        else {
            return;
        };
        let (_, rotation, position) = socket
            .mul_mat4(&attachment.local)
            .to_scale_rotation_translation();
        let original = &attachment.reset;
        if let Err(problem) = original.restore(
            &mut self.items.world,
            attachment.key,
            Some(crate::engine::physics::ItemPose { position, rotation }),
        ) {
            self.ui_state.developer_diagnostic(
                format!("Could not put down the carried item: {problem}"),
                self.settings.developer_console,
            );
            return;
        }
        // Publish the restored solver center before the next AI tick can see
        // its new collider. The carried render origin can lie on its edge.
        let _moved = self.renderer.set_runtime_model_pose(
            attachment.key,
            position.to_array(),
            rotation.to_array(),
        );
        let item = attachment.item.clone();
        let restored_center = self.items.world.body_center(attachment.key);
        drop(self.items.carry.attachments.remove(target));
        if let Some(center) = restored_center {
            self.game.entities_mut().observe_carried_pose(&item, center);
        }
        self.game.entities_mut().confirm_item_release(target);
        self.trace_world("npc_item_released");
    }

    pub(super) fn request_carry_retirement(&mut self, target: &str) {
        if let Some(attachment) = self.items.carry.attachments.get_mut(target) {
            attachment.retirement_requested = true;
        }
    }

    pub(super) fn request_ai_contact(
        &mut self,
        token: crate::engine::ai::controller::OperationToken,
        point: crate::engine::ai::authoring::UsePoint,
    ) {
        if self.items.carry.pending_uses.len() < 64
            && self.game.entities().ai().operation_valid(token)
        {
            let _old = self.items.carry.pending_uses.insert(token, point);
        }
    }
    fn update_ai_contacts(&mut self) {
        if !self.simulation_active() {
            return;
        }
        let mut completed = Vec::new();
        self.items
            .carry
            .pending_uses
            .retain(|token, _| self.game.entities().ai().native_contact_valid(*token));
        for (token, point) in &self.items.carry.pending_uses {
            if !self.game.entities().ai().operation_running(*token) {
                continue;
            }
            let Some(actor) = self.game.entities().id_of(token.owner) else {
                continue;
            };
            let contact = point.socket.as_deref().map_or_else(
                || Some(Vec3::from_array(point.contact)),
                |socket| {
                    self.renderer
                        .character_socket_transform(actor, socket)
                        .map(|pose| pose.transform_point3(Vec3::ZERO))
                },
            );
            if contact
                .is_some_and(|actual| actual.distance(Vec3::from_array(point.contact)) <= 0.18)
            {
                completed.push((*token, point.clone()));
            }
        }
        for (token, point) in completed {
            if self.game.entities_mut().confirm_ai_contact(token, &point) {
                let _removed = self.items.carry.pending_uses.remove(&token);
                self.trace_world("ai_hand_contact");
            }
        }
    }
    fn cancel_ai_carry_contacts(&mut self) {
        let cancelled: Vec<_> = self
            .items
            .carry
            .loose_operations
            .iter()
            .filter(|(_, token)| !self.game.entities().ai().operation_valid(**token))
            .map(|(actor, _)| actor.clone())
            .collect();
        for actor in cancelled {
            let _pending = self.items.carry.pending_pickups.remove(&actor);
            let _operation = self.items.carry.loose_operations.remove(&actor);
            let _selected = self.items.carry.loose_items.remove(&actor);
        }
        let interrupted: Vec<_> = self
            .items
            .carry
            .attachments
            .iter()
            .filter(|(_, attachment)| {
                attachment
                    .operation
                    .is_some_and(|token| !self.game.entities().ai().operation_valid(token))
            })
            .map(|(actor, _)| actor.clone())
            .collect();
        for actor in interrupted {
            self.release_carried_item_now(&actor);
        }
    }
    pub(super) fn update_carry_contacts(&mut self, delta: f32) {
        self.update_ai_contacts();
        self.cancel_ai_carry_contacts();
        self.update_pickup_contacts(delta);
        self.update_putdown_contacts(delta);
    }

    fn update_pickup_contacts(&mut self, delta: f32) {
        let pickups: Vec<_> = self.items.carry.pending_pickups.keys().cloned().collect();
        for actor in pickups {
            if self.items.carry.loose_operations.contains_key(&actor) && !self.simulation_active() {
                continue;
            }
            if self
                .items
                .carry
                .loose_operations
                .get(&actor)
                .is_some_and(|token| !self.game.entities().ai().operation_running(*token))
            {
                continue;
            }
            let Some(clip) = contact_clip(self.game, self.renderer, &actor, "pick_up_") else {
                let _removed_request = self.items.carry.pending_pickups.remove(&actor);
                continue;
            };
            let Some(carry) = self
                .game
                .entities()
                .handle_of(&actor)
                .and_then(|handle| self.game.entities().components().carries.get(handle))
            else {
                continue;
            };
            let item = self
                .items
                .carry
                .loose_items
                .get(&actor)
                .unwrap_or(&carry.def.item);
            let Some(key) = self
                .items
                .authored
                .iter()
                .find_map(|(key, name, _)| (name == item).then_some(*key))
            else {
                continue;
            };
            let Some(motion) = self.items.carry.pending_pickups.get_mut(&actor) else {
                continue;
            };
            let local = authored_grip(&carry.def);
            let fitted = self
                .items
                .world
                .body_pose_velocity(key)
                .is_some_and(|(pose, _)| {
                    motion.fit_pickup(self.renderer, &actor, clip, pose, local)
                });
            let Some(socket) = self
                .renderer
                .character_socket_transform(&actor, &carry.def.socket)
            else {
                continue;
            };
            let grip = socket.mul_mat4(&local).transform_point3(Vec3::ZERO);
            let ready = motion.at_frame_contact(self.renderer, &actor, clip, grip, delta);
            let near = self
                .renderer
                .runtime_model_world_bounds(key)
                .is_some_and(|bounds| {
                    let nearest =
                        grip.clamp(Vec3::from_array(bounds.min), Vec3::from_array(bounds.max));
                    grip.distance(nearest) <= 0.16
                });
            if fitted && ready && near {
                let _removed_request = self.items.carry.pending_pickups.remove(&actor);
                self.handoff_item_now(&actor, true);
                self.trace_world("npc_pickup_hand_contact");
            }
        }
    }

    fn update_putdown_contacts(&mut self, delta: f32) {
        let putdowns: Vec<_> = self.items.carry.pending_putdowns.keys().cloned().collect();
        for actor in putdowns {
            if let Some(token) = self
                .items
                .carry
                .attachments
                .get(&actor)
                .and_then(|attachment| attachment.operation)
                && (!self.simulation_active()
                    || !self.game.entities().ai().operation_running(token))
            {
                continue;
            }
            let Some(clip) = contact_clip(self.game, self.renderer, &actor, "set_down_") else {
                let _removed_request = self.items.carry.pending_putdowns.remove(&actor);
                continue;
            };
            let Some(attachment) = self.items.carry.attachments.get(&actor) else {
                continue;
            };
            let Some(authored_position) = self
                .grip_transform(&actor)
                .map(|grip| grip.transform_point3(Vec3::ZERO))
            else {
                continue;
            };
            let placement = CarryPlacement {
                actor: &actor,
                socket: &attachment.socket,
                grip: attachment.local,
                authored_position,
                original: &attachment.reset,
            };
            if self
                .items
                .carry
                .pending_putdowns
                .get_mut(&actor)
                .is_some_and(|motion| {
                    motion
                        .update_placement(self.renderer, &self.items.world, &placement, clip, delta)
                        .is_some_and(|(_, ready)| ready)
                })
            {
                self.release_carried_item_now(&actor);
                self.trace_world("npc_putdown_hand_contact");
            }
        }
    }

    pub(super) fn update_carry_attachments(&mut self, delta: f32) {
        if self.items.carry.attachments.is_empty() {
            return;
        }
        let mut retired = Vec::new();
        let eye = self.frame_camera().position;
        let can_retire = self.gameplay_active();
        for (actor, attachment) in &mut self.items.carry.attachments {
            if attachment.retired {
                continue;
            }
            let Some(socket) = self
                .renderer
                .character_socket_transform(actor, &attachment.socket)
            else {
                continue;
            };
            if let Some(alignment) = &mut attachment.alignment {
                attachment.local = alignment.advance(delta);
                if attachment.local == alignment.target {
                    attachment.alignment = None;
                }
            }
            let (_, rotation, position) = socket
                .mul_mat4(&attachment.local)
                .to_scale_rotation_translation();
            self.game
                .entities_mut()
                .observe_carried_pose(&attachment.item, position);
            if self.renderer.set_runtime_model_pose(
                attachment.key,
                position.to_array(),
                rotation.to_array(),
            ) {
                self.renderer.set_authored_grip(
                    actor,
                    AuthoredGrip::load(
                        attachment.key,
                        &attachment.socket,
                        attachment.rotation_degrees,
                    ),
                );
            }
            let Some(mut bounds) = self.renderer.character_posed_bounds(actor) else {
                continue;
            };
            let Some(prop_bounds) = self.renderer.runtime_model_world_bounds(attachment.key) else {
                continue;
            };
            attachment.character_bounds = Some(bounds);
            attachment.item_bounds = Some(prop_bounds);
            bounds.expand(prop_bounds.min);
            bounds.expand(prop_bounds.max);
            attachment.bounds = Some(bounds);
            attachment.hidden = crate::engine::entities::carry::assembly_hidden(
                eye,
                bounds,
                &self.items.carry.occluders,
            );
            if can_retire && attachment.retirement_requested && attachment.hidden {
                // Both resources were preflighted at handoff and remain owned
                // here until map reset. A failed hide never marks retirement.
                if self.renderer.set_character_visible(actor, false)
                    && self
                        .renderer
                        .set_runtime_model_visible(attachment.key, false)
                {
                    attachment.retired = true;
                    retired.push(actor.clone());
                } else {
                    let _restored_actor = self.renderer.set_character_visible(actor, true);
                    let _restored_prop = self
                        .renderer
                        .set_runtime_model_visible(attachment.key, true);
                }
            }
        }
        for actor in retired {
            self.game.entities_mut().confirm_carry_retired(&actor);
            self.trace_world("npc_retired_hidden");
        }
    }
}
