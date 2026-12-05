//! Authored item state keyed by source identity, reconstructed in a private world.
use super::{BodyMotion, HeldItem, ItemPose, ItemWorld, Quat, Vec3, add, pose, vector};
use crate::engine::entities::checkpoint::number;
use rapier3d::prelude::{Collider, ColliderHandle};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    position: [f32; 3],
    rotation: [f32; 4],
    linear: [f32; 3],
    angular: [f32; 3],
    sleeping: bool,
    dormant: bool,
    held_rotation: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provenance: Option<Provenance>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    originating: crate::engine::physics::ImpactRelease,
    serial: u64,
    inherited: crate::engine::physics::ImpactRelease,
    source: u64,
    incident: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fracture_contact_tested: Option<bool>,
}
impl Provenance {
    fn validate(&self) -> Result<(), String> {
        if self.source == 0
            || (self.originating != crate::engine::physics::ImpactRelease::Natural
                && self.serial == 0)
            || (self.inherited != crate::engine::physics::ImpactRelease::Natural
                && self.incident == 0)
        {
            return Err("Invalid saved item release provenance".into());
        }
        Ok(())
    }
}

impl Item {
    /// Carry a validated rigid state between cabin frames. Held rotation is
    /// camera-relative, so it remains unchanged when rider and item rotate.
    #[must_use]
    pub fn transported(&self, from: Vec3, to: Vec3, turn: Quat) -> Self {
        let mut next = self.clone();
        next.position = crate::engine::elevator::map_cabin_point(
            from,
            to,
            turn,
            Vec3::from_array(self.position),
        )
        .to_array();
        next.rotation = turn
            .mul_quat(Quat::from_array(self.rotation))
            .normalize()
            .to_array();
        next.linear = turn.mul_vec3(Vec3::from_array(self.linear)).to_array();
        next.angular = turn.mul_vec3(Vec3::from_array(self.angular)).to_array();
        next
    }
}

fn rotation(value: [f32; 4]) -> Result<Quat, String> {
    let result = Quat::from_array(value);
    if !result.is_finite() || (result.length_squared() - 1.0).abs() > 0.001 {
        return Err("Invalid checkpoint item orientation".into());
    }
    Ok(result.normalize())
}

fn validate_npc_resting_records(
    runtime: &super::Runtime,
    authored: &[(u64, String, String)],
    records: &[(String, Item)],
) -> Result<(), String> {
    for (key, id, _) in authored {
        let entry = runtime
            .entries
            .get(key)
            .ok_or("Checkpoint body is missing")?;
        if entry.npc_only_movement()
            && records
                .iter()
                .any(|(name, item)| name == id && (!item.dormant || item.held_rotation.is_some()))
        {
            return Err("Checkpoint NPC-only prop must be fixed at rest".into());
        }
    }
    Ok(())
}

fn validate_records(
    authored: &[(u64, String, String)],
    records: &[(String, Item)],
) -> Result<(), String> {
    if records.len() != authored.len() || records.len() > crate::engine::physics::MAX_BODIES {
        return Err("Checkpoint item membership mismatch".into());
    }
    let mut seen = BTreeSet::new();
    let mut held_count = 0_usize;
    for (id, item) in records {
        if !seen.insert(id) || !authored.iter().any(|(_, name, _)| name == id) {
            return Err("Unknown or duplicate checkpoint item".into());
        }
        for value in item.position {
            number(value, 100_000.0)?;
        }
        for value in item.linear.into_iter().chain(item.angular) {
            number(value, 1000.0)?;
        }
        let _checked = rotation(item.rotation)?;
        if let Some(provenance) = &item.provenance {
            provenance.validate()?;
        }
        if let Some(relative) = item.held_rotation {
            let _checked_relative = rotation(relative)?;
            held_count = held_count.saturating_add(1);
            if item.dormant {
                return Err("A held checkpoint item cannot be dormant".into());
            }
        }
    }
    if held_count > 1 {
        return Err("Checkpoint has multiple held items".into());
    }
    Ok(())
}

fn validate_checkpoint_membership(
    runtime: &super::Runtime,
    authored_count: usize,
) -> Result<(), String> {
    let mut installed = 0_usize;
    for entry in runtime.entries.values().filter(|entry| entry.is_mount()) {
        if entry.motion != BodyMotion::Fixed {
            return Err("Checkpoint cannot save while a barricade board is loose".into());
        }
        installed = installed.saturating_add(1);
    }
    // Fracture debris and mounted fixtures are reconstructed from source
    // and do not widen the save membership schema.
    let debris = runtime
        .breakables
        .values()
        .flat_map(|record| &record.pieces)
        .filter(|key| runtime.entries.contains_key(key))
        .count();
    if !runtime.ragdolls.is_empty()
        || runtime
            .entries
            .len()
            .saturating_sub(debris)
            .saturating_sub(installed)
            != authored_count
    {
        return Err("Checkpoint supports authored rigid items only; remove session props or finish articulated interactions".into());
    }
    Ok(())
}

fn validate_checkpoint_mount_clearance(
    runtime: &super::Runtime,
    authored: &[(u64, String, String)],
    records: &[(String, Item)],
) -> Result<(), String> {
    if !runtime.entries.values().any(super::BodyEntry::is_mount) {
        return Ok(());
    }
    let installed = installed_mounts(runtime);
    let filter = super::query_filter().predicate(&installed);
    for (id, record) in records {
        let key = authored
            .iter()
            .find(|(_, name, _)| name == id)
            .map(|(key, _, _)| key)
            .ok_or("Checkpoint item identity is missing")?;
        let entry = runtime
            .entries
            .get(key)
            .ok_or("Checkpoint body is missing")?;
        let turn = rotation(record.rotation)?;
        let target = pose(
            add(
                Vec3::from_array(record.position),
                turn.mul_vec3(entry.center),
            ),
            turn,
        );
        if !runtime.mount_pose_clear(target, &entry.shape, filter) {
            return Err(format!(
                "Checkpoint item '{id}' overlaps an installed barricade board"
            ));
        }
    }
    Ok(())
}

fn installed_mounts(runtime: &super::Runtime) -> impl Fn(ColliderHandle, &Collider) -> bool + '_ {
    move |handle, collider| {
        collider.is_enabled()
            && runtime
                .key_for_collider(handle)
                .and_then(|key| runtime.entries.get(&key))
                .is_some_and(|entry| entry.is_mount() && entry.motion == BodyMotion::Fixed)
    }
}

fn validate_checkpoint_player_mount_clearance(
    runtime: &super::Runtime,
    player: super::PlayerContext,
) -> Result<(), String> {
    if !runtime.entries.values().any(super::BodyEntry::is_mount) {
        return Ok(());
    }
    if !player.valid() {
        return Err("Checkpoint needs a valid player hull".into());
    }
    let (position, hull) = crate::engine::physics::hold::player_item_hull(player);
    let installed = installed_mounts(runtime);
    if runtime
        .world
        .intersect_shape(position, &hull, super::query_filter().predicate(&installed))
        .next()
        .is_some()
    {
        return Err("Move clear of the installed barricade board before saving".into());
    }
    Ok(())
}

impl ItemWorld {
    /// Check a resident NPC against the *candidate* batch before any body moves.
    /// NPC controllers are separate from the rigid-body query world.
    pub(crate) fn transport_actor_clear(
        &self,
        selected: &[(u64, String, String)],
        records: &[(String, Item)],
        feet: Vec3,
        height: f32,
        radius: f32,
    ) -> Result<bool, String> {
        validate_records(selected, records)?;
        if records.is_empty() {
            return Ok(true);
        }
        let runtime = self
            .runtime
            .as_ref()
            .ok_or("Transport physics world is missing")?;
        let actor = rapier3d::prelude::SharedShape::cylinder(height * 0.5, radius);
        let actor_pose = pose(
            Vec3::new(feet.x, height.mul_add(0.5, feet.y), feet.z),
            Quat::IDENTITY,
        );
        for (id, record) in records {
            let key = selected
                .iter()
                .find(|(_, name, _)| name == id)
                .map(|(key, _, _)| key)
                .ok_or("Transport body identity is missing")?;
            let entry = runtime
                .entries
                .get(key)
                .ok_or("Transport body is missing")?;
            let turn = rotation(record.rotation)?;
            let target = pose(
                add(
                    Vec3::from_array(record.position),
                    turn.mul_vec3(entry.center),
                ),
                turn,
            );
            if super::shape_contact(
                &target,
                entry.shape.as_ref(),
                &actor_pose,
                actor.as_ref(),
                0.0,
            )
            .map_err(|error| error.to_string())?
            .is_some_and(|contact| contact.dist < -0.003)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Proves every target against unrelated live bodies, scenery and doors
    /// before publishing a local cabin transfer. Selected bodies retain their
    /// mutual contact layout; the player is admitted separately by Game.
    pub(crate) fn restore_transport(
        &mut self,
        selected: &[(u64, String, String)],
        records: &[(String, Item)],
    ) -> Result<(), String> {
        validate_records(selected, records)?;
        if selected.is_empty() && records.is_empty() {
            return Ok(());
        }
        let runtime = self
            .runtime
            .as_mut()
            .ok_or("Transport physics world is missing")?;
        runtime.refresh_queries();
        let unrelated = |handle, _: &rapier3d::prelude::Collider| {
            runtime
                .key_for_collider(handle)
                .is_none_or(|key| !selected.iter().any(|(k, _, _)| *k == key))
        };
        let filter = super::query_filter()
            .exclude_rigid_body(runtime.player)
            .predicate(&unrelated);
        for (id, record) in records {
            let key = selected
                .iter()
                .find(|(_, name, _)| name == id)
                .map(|(key, _, _)| *key)
                .ok_or("Transport body identity is missing")?;
            let entry = runtime
                .entries
                .get(&key)
                .ok_or("Transport body is missing")?;
            let turn = rotation(record.rotation)?;
            let target = pose(
                add(
                    Vec3::from_array(record.position),
                    turn.mul_vec3(entry.center),
                ),
                turn,
            );
            for (_, other) in runtime
                .world
                .intersect_shape(target, entry.shape.as_ref(), filter)
            {
                let contact = super::shape_contact(
                    &target,
                    entry.shape.as_ref(),
                    other.position(),
                    other.shape(),
                    0.0,
                )
                .map_err(|e| e.to_string())?;
                if contact.is_some_and(|c| c.dist < -0.003) {
                    return Err(format!(
                        "Elevator destination for item '{id}' is obstructed"
                    ));
                }
            }
        }
        let accumulator = self.accumulator;
        let result = self.restore_checkpoint(selected, records);
        self.accumulator = accumulator;
        result
    }

    /// # Errors
    /// Session-created props, articulated bodies, suspended items and
    /// detached mounts cannot be saved.
    pub fn checkpoint(
        &self,
        authored: &[(u64, String, String)],
    ) -> Result<Vec<(String, Item)>, String> {
        self.checkpoint_records(authored, true)
    }

    /// Checks the player against installed mounts and the authored poses of
    /// fractured props that will be intact on resume.
    pub(crate) fn checkpoint_for_player(
        &self,
        authored: &[(u64, String, String)],
        player: super::PlayerContext,
    ) -> Result<Vec<(String, Item)>, String> {
        let records = self.checkpoint(authored)?;
        if let Some(runtime) = self.runtime.as_ref() {
            validate_checkpoint_player_mount_clearance(runtime, player)?;
            for (key, id, _) in authored {
                if runtime
                    .breakables
                    .get(key)
                    .is_none_or(|record| record.pieces.is_empty())
                {
                    continue;
                }
                let entry = runtime
                    .entries
                    .get(key)
                    .ok_or("Checkpoint item identity is missing")?;
                if !player.valid() {
                    return Err("Checkpoint needs a valid player hull".into());
                }
                let (player_pose, hull) = crate::engine::physics::hold::player_item_hull(player);
                let authored_pose = entry.authored_pose;
                let restored_pose = pose(
                    add(
                        authored_pose.position,
                        authored_pose.rotation.mul_vec3(entry.center),
                    ),
                    authored_pose.rotation,
                );
                let clear = rapier3d::parry::query::intersection_test(
                    &player_pose,
                    &hull,
                    &restored_pose,
                    entry.shape.as_ref(),
                )
                .is_ok_and(|hit| !hit.intersecting);
                if !clear {
                    return Err(format!(
                        "Move clear of the original placement of the broken item '{id}' before saving"
                    ));
                }
            }
        }
        Ok(records)
    }

    /// Bounded transport seam: exports only named rigid bodies. It never
    /// serializes solver handles or articulated actors outside that selection.
    pub(crate) fn transport_checkpoint(
        &self,
        selected: &[(u64, String, String)],
    ) -> Result<Vec<(String, Item)>, String> {
        self.checkpoint_records(selected, false)
    }

    fn checkpoint_records(
        &self,
        authored: &[(u64, String, String)],
        strict: bool,
    ) -> Result<Vec<(String, Item)>, String> {
        if self.simulation.paused || (self.simulation.time_scale - 1.0).abs() > f32::EPSILON {
            return Err("Checkpoint needs the ordinary running physics clock".into());
        }
        let Some(runtime) = self.runtime.as_ref() else {
            return Ok(Vec::new());
        };
        if strict {
            validate_checkpoint_membership(runtime, authored.len())?;
        }
        let mut result = Vec::new();
        for (key, id, _) in authored {
            let entry = runtime
                .entries
                .get(key)
                .ok_or("Checkpoint item identity is missing")?;
            let body = runtime
                .world
                .bodies
                .get(entry.body)
                .ok_or("Checkpoint body is missing")?;
            if runtime
                .breakables
                .get(key)
                .is_some_and(|record| !record.pieces.is_empty())
            {
                result.push((
                    id.clone(),
                    Item {
                        position: entry.authored_pose.position.to_array(),
                        rotation: entry.authored_pose.rotation.to_array(),
                        linear: [0.0; 3],
                        angular: [0.0; 3],
                        sleeping: true,
                        dormant: true,
                        held_rotation: None,
                        provenance: None,
                    },
                ));
                continue;
            }
            if !body.is_enabled() {
                return Err("Checkpoint cannot retain a suspended item".into());
            }
            let held_rotation = runtime
                .held
                .as_ref()
                .filter(|held| held.key == *key)
                .map(HeldItem::checkpoint_rotation);
            for coordinate in entry.current.position.to_array() {
                number(coordinate, 100_000.0)?;
            }
            for velocity in super::point(body.linvel())
                .to_array()
                .into_iter()
                .chain(super::point(body.angvel()).to_array())
            {
                number(velocity, 1000.0)?;
            }
            let _checked = rotation(entry.current.rotation.to_array())?;
            result.push((
                id.clone(),
                Item {
                    position: entry.current.position.to_array(),
                    rotation: entry.current.rotation.to_array(),
                    linear: super::point(body.linvel()).to_array(),
                    angular: super::point(body.angvel()).to_array(),
                    sleeping: body.is_sleeping(),
                    dormant: entry.dormant,
                    held_rotation,
                    provenance: Some(Provenance {
                        originating: entry.originating_release,
                        serial: entry.release_serial,
                        inherited: entry.release,
                        source: entry.release_source,
                        incident: entry.release_incident,
                        fracture_contact_tested: runtime.breakables.get(key).and_then(|record| {
                            record.saved_contact(entry.originating_release, entry.release_serial)
                        }),
                    }),
                },
            ));
        }
        if strict {
            validate_checkpoint_mount_clearance(runtime, authored, &result)?;
        }
        Ok(result)
    }

    /// Restores a fresh candidate's rigid props and verifies the restored player hull.
    ///
    /// # Errors
    /// Refuses invalid item records or a player pose blocked by the resulting bodies.
    pub fn restore_player_checkpoint(
        &mut self,
        authored: &[(u64, String, String)],
        records: &[(String, Item)],
        player: super::PlayerContext,
    ) -> Result<(), String> {
        self.restore_checkpoint(authored, records)?;
        if let Some(runtime) = self.runtime.as_ref() {
            validate_checkpoint_mount_clearance(runtime, authored, records)?;
        }
        if !self.player_pose_clear(player) {
            return Err("Checkpoint player pose is obstructed by a physical item. Start new to play from the beginning.".into());
        }
        Ok(())
    }

    /// # Errors
    /// Validates all identities and values before modifying the private candidate.
    pub fn restore_checkpoint(
        &mut self,
        authored: &[(u64, String, String)],
        records: &[(String, Item)],
    ) -> Result<(), String> {
        validate_records(authored, records)?;
        if records.is_empty() {
            return Ok(());
        }
        let runtime = self
            .runtime
            .as_mut()
            .ok_or("Checkpoint physics world is missing")?;
        validate_npc_resting_records(runtime, authored, records)?;
        if runtime
            .held
            .as_ref()
            .is_some_and(|held| authored.iter().any(|(key, _, _)| *key == held.key))
        {
            runtime.restore_carry_contacts();
            runtime.held = None;
        }
        for (id, item) in records {
            let key = authored
                .iter()
                .find(|(_, name, _)| name == id)
                .map(|(key, _, _)| *key)
                .ok_or("Unknown checkpoint item")?;
            let entry = runtime
                .entries
                .get_mut(&key)
                .ok_or("Checkpoint body is missing")?;
            let target = ItemPose {
                position: Vec3::from_array(item.position),
                rotation: rotation(item.rotation)?,
            };
            let body = runtime
                .world
                .bodies
                .get_mut(entry.body)
                .ok_or("Checkpoint solver body is missing")?;
            let motion = if item.dormant {
                rapier3d::prelude::RigidBodyType::Fixed
            } else if item.held_rotation.is_some() {
                rapier3d::prelude::RigidBodyType::KinematicPositionBased
            } else {
                match entry.motion {
                    BodyMotion::Fixed => rapier3d::prelude::RigidBodyType::Fixed,
                    BodyMotion::Dynamic => rapier3d::prelude::RigidBodyType::Dynamic,
                    BodyMotion::Kinematic => {
                        rapier3d::prelude::RigidBodyType::KinematicPositionBased
                    }
                }
            };
            body.set_body_type(motion, true);
            let solver_pose = pose(
                add(target.position, target.rotation.mul_vec3(entry.center)),
                target.rotation,
            );
            body.set_position(solver_pose, true);
            body.set_next_kinematic_position(solver_pose);
            body.set_linvel(vector(Vec3::from_array(item.linear)), true);
            body.set_angvel(vector(Vec3::from_array(item.angular)), true);
            if item.sleeping {
                body.sleep();
            }
            entry.dormant = item.dormant;
            entry.dormant_pose = target;
            entry.current = target;
            entry.previous = target;
            entry.solver_pose = None;
            entry.reset_trigger_path(runtime.capture_trigger_paths);
            entry.impact_motion = super::ImpactMotion::default();
            entry.impact_cooldown = 0.0;
            let provenance = item.provenance.as_ref();
            let natural = crate::engine::physics::ImpactRelease::Natural;
            entry.originating_release = provenance.map_or(natural, |p| p.originating);
            entry.release_serial = provenance.map_or(0, |p| p.serial);
            entry.release = provenance.map_or(natural, |p| p.inherited);
            entry.release_source = provenance.map_or(key, |p| p.source);
            entry.release_incident = provenance.map_or(0, |p| p.incident);
            entry.recovery.reset(target);
            if let Some(record) = runtime.breakables.get_mut(&key) {
                // Old snapshots cannot distinguish already-consumed contacts.
                // Treat ambiguous eligible releases as tested, not a new release.
                let tested = provenance.and_then(|p| p.fracture_contact_tested);
                record.restore_contact(
                    entry.originating_release,
                    entry.release_serial,
                    tested.unwrap_or(true),
                );
            }
            if let Some(relative) = item.held_rotation {
                runtime.held = Some(HeldItem::from_checkpoint(key, relative));
            }
        }
        self.accumulator = 0.0;
        runtime.control_player = None;
        runtime.control_remainder = 0.0;
        for (key, _, _) in authored {
            runtime.clear_item_contacts(*key);
        }
        runtime.refresh_queries();
        runtime.update_poses();
        Ok(())
    }
}

#[cfg(test)]
mod festive_regressions {
    use super::{Item, add};
    use crate::engine::physics::{
        BodyMotion, ImpactRelease, ItemPose, ItemWorld, PhysicsDef, PlayerContext, ShapeDef,
        prop_fracture::Breakable,
    };
    use glam::{Quat, Vec3};

    const KEY: u64 = 7;
    const BOUNDS: (Vec3, Vec3) = (Vec3::new(-0.1, 0.0, -0.1), Vec3::new(0.1, 0.2, 0.1));

    fn shape() -> PhysicsDef {
        PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            shape: Some(ShapeDef::Sphere { radius: 0.1 }),
            ..PhysicsDef::default()
        }
    }

    fn globe() -> Result<ItemWorld, String> {
        let mut world = ItemWorld::default();
        world.spawn_authored(KEY, &shape(), BOUNDS, Vec3::ZERO, 0.0, 1.0)?;
        world.register_breakable(KEY, Breakable::SpruceGlobe, 1.0);
        Ok(world)
    }

    fn player(feet: Vec3) -> PlayerContext {
        PlayerContext {
            eye: add(feet, Vec3::new(0.0, 1.6, 0.0)),
            feet,
            yaw: 0.0,
            view: Vec3::NEG_Z,
            height: 1.8,
            half: 0.4,
            active: true,
        }
    }

    // Real shape and restored player queries agree. The live debris is away
    // from the player, but recreating the original collider would block them.
    #[test]
    fn festive_checkpoint_preflight_checks_only_recreated_colliders() -> Result<(), String> {
        let id = [(KEY, "globe".into(), "christmas:snow_globe_spruce".into())];
        let mut world = globe()?;
        let standing_inside = player(Vec3::ZERO);
        assert!(
            world.checkpoint_for_player(&id, standing_inside).is_ok(),
            "the new refusal applies to recreated props, not existing checkpoint behavior"
        );
        let away = Vec3::new(2.0, 0.0, 0.0);
        assert!(
            world.set_dynamic_pose(
                KEY,
                ItemPose {
                    position: away,
                    rotation: Quat::IDENTITY
                }
            ),
            "the live prop can move away from its authored footprint"
        );
        let part = world.next_fragment_key().ok_or("fragment key")?;
        world.spawn(part, &shape(), BOUNDS, away, 0.0, 1.0)?;
        assert!(
            world.commit_break(KEY, vec![part]),
            "fracture retires the original collider"
        );
        assert!(
            world.player_pose_clear(standing_inside),
            "live footprint must be empty"
        );
        assert!(
            world
                .checkpoint_for_player(&id, standing_inside)
                .is_err_and(|message| message.contains("globe")),
            "publishing the blocked checkpoint is refused and identifies the culprit"
        );
        assert!(
            globe()?
                .restore_player_checkpoint(&id, &world.checkpoint(&id)?, standing_inside)
                .is_err(),
            "the otherwise publishable record would refuse resume"
        );
        let safe_player = player(Vec3::new(-1.0, 0.0, 0.0));
        let records = world.checkpoint_for_player(&id, safe_player)?;
        let mut fresh = globe()?;
        fresh.restore_player_checkpoint(&id, &records, safe_player)?;
        let restored = fresh.snapshots();
        assert_eq!(restored.len(), 1, "debris does not survive resume");
        assert_eq!(
            restored.first().ok_or("restored globe")?.pose.position,
            Vec3::ZERO,
            "the intact replacement returns to the authored pose"
        );
        Ok(())
    }

    fn contact(
        world: &mut ItemWorld,
        generation: u64,
        speed: f32,
        impulse: f32,
    ) -> Result<(), String> {
        let runtime = world.runtime.as_mut().ok_or("world")?;
        let entry = runtime.entries.get_mut(&KEY).ok_or("entry")?;
        entry.originating_release = ImpactRelease::Dropped;
        entry.release = ImpactRelease::Dropped;
        entry.release_serial = generation;
        entry.release_incident = generation;
        let breakable = runtime.breakables.get_mut(&KEY).ok_or("breakable")?;
        let _qualified = breakable.witness_contact(KEY, entry, false, speed, impulse);
        Ok(())
    }

    // The first gentle contact spends this drop forever. A save taken before
    // contact and a genuinely new drop remain eligible. Legacy saves never
    // rearm their ambiguous historical Dropped generation.
    #[test]
    fn festive_checkpoint_keeps_the_one_contact_per_drop_gate() -> Result<(), String> {
        let ids = [(KEY, "globe".into(), "christmas:snow_globe_spruce".into())];
        for (first_impulse, legacy, expect_fracture) in [
            (0.05, false, false),
            (0.05, true, false),
            (0.0, false, true),
        ] {
            let mut original = globe()?;
            contact(&mut original, 1, 0.4, first_impulse)?;
            let mut records = original.checkpoint(&ids)?;
            if legacy {
                records
                    .first_mut()
                    .ok_or("record")?
                    .1
                    .provenance
                    .as_mut()
                    .ok_or("provenance")?
                    .fracture_contact_tested = None;
            }
            let bytes = serde_json::to_vec(&records).map_err(|error| error.to_string())?;
            let saved: Vec<(String, Item)> =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            let mut restored = globe()?;
            restored.restore_checkpoint(&ids, &saved)?;
            contact(&mut restored, 1, 3.0, 0.15)?;
            assert_eq!(
                !restored.drain_break_plans().is_empty(),
                expect_fracture,
                "saved contact consumption must distinguish old and still-pending drops"
            );
            contact(&mut restored, 2, 3.0, 0.15)?;
            assert_eq!(
                restored.drain_break_plans().len(),
                1,
                "next drop still works"
            );
        }
        Ok(())
    }
}
