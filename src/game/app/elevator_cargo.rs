//! Travelled objects retain one semantic owner across package-level visits.
use super::{FrameLoop, item_runtime::Items};
use crate::engine::{
    elevator::{CabinFrame, Elevator},
    level::{LevelDef, LevelSurfaces, PropDef},
    loader::PropCatalog,
    render::LevelBuild,
};
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

const MAX_TRAVELLERS: usize = 32;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    entries: Vec<Traveller>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    npc_residents: BTreeMap<String, ResidentProps>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResidentProps {
    revision: String,
    poses: BTreeMap<String, ResidentPose>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResidentPose {
    position: [f32; 3],
    rotation: [f32; 4],
}

impl ResidentProps {
    fn validate(&self) -> Result<(), String> {
        if self.poses.len() > crate::engine::level::MAX_LEVEL_PHYSICS_PROPS
            || self.revision.len() != 64
            || !self
                .revision
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err("Invalid NPC prop placements for a saved level".into());
        }
        for (id, pose) in &self.poses {
            let position = Vec3::from_array(pose.position);
            let rotation = Quat::from_array(pose.rotation);
            if !crate::engine::assets::is_valid_asset_id(id)
                || !position.is_finite()
                || position.abs().max_element() > 100_000.0
                || !rotation.is_normalized()
            {
                return Err("Invalid saved NPC prop placement".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Traveller {
    id: String,
    origin_level: String,
    origin_id: String,
    host: String,
    definition: PropDef,
    position: Vec3,
    orientation: Quat,
    state: crate::engine::entities::passengers::Record,
    physical: Option<crate::engine::physics::checkpoint::Item>,
}

impl Traveller {
    fn floor_y(&self, level: &LevelDef) -> f32 {
        LevelSurfaces::new(level)
            .floor_y_at(self.position.x, self.position.z)
            .unwrap_or(0.0)
    }

    fn place(&self, prop: &mut PropDef, floor_y: f32) {
        prop.x = self.position.x;
        prop.z = self.position.z;
        prop.y = self.position.y - floor_y;
        let (yaw, pitch, roll) = self.orientation.to_euler(glam::EulerRot::YXZ);
        prop.rotation_degrees = yaw.to_degrees();
        prop.pitch_degrees = pitch.to_degrees();
        prop.roll_degrees = roll.to_degrees();
    }

    fn runtime_id(&self) -> &str {
        if self.host == self.origin_level {
            &self.origin_id
        } else {
            &self.id
        }
    }
}

fn stays_in_level(prop: &PropDef) -> bool {
    prop.physics
        .as_ref()
        .is_some_and(|profile| profile.npc_only_movement)
}

fn portable_definition(prop: &PropDef) -> Result<(), String> {
    use crate::engine::level::ComponentDef;
    if stays_in_level(prop) {
        return Err("An NPC-only prop cannot travel as elevator cargo".into());
    }
    if prop.solid || !prop.bindings.is_empty() || prop.float.is_some() || prop.animated_door.is_some()
        || !prop.lights.is_empty() || prop.switch_group.is_some() || prop.light_switch.is_some()
        || prop.components.iter().any(|c| !matches!(c,
            ComponentDef::State {name:_,value:_} | ComponentDef::NavAgent {radius:_,height:_,speed_mps:_,step_height:_,max_slope:_}
            | ComponentDef::Ai(_) | ComponentDef::Animation {clip:_,speed:_,looped:_,playing:_}
            | ComponentDef::Interactable {prompt:_,reach:_,enabled:_,label:_}))
        || prop.components.iter().any(|c| matches!(c,ComponentDef::Ai(ai) if !ai.tasks.is_empty() || !ai.senses.is_empty() || ai.home_bounds.is_some()))
    { return Err("Elevator passengers currently support ordinary movable props and NPCs without map-bound wiring, tasks or effects".into()); }
    Ok(())
}

#[derive(Clone)]
pub struct Transfer {
    pub from: CabinFrame,
    pub arrival: String,
    selected: Vec<String>,
}

pub struct Visit {
    pub ledger: Ledger,
    pub transfer: Option<Transfer>,
}

fn body_bounds(game: &crate::game::Game, items: &Items, id: &str) -> Option<(Vec3, Vec3)> {
    if let Some((key, _, _)) = items.authored.iter().find(|(_, name, _)| name == id) {
        return items.world.body_bounds(*key);
    }
    let agent = game.entities().ai().agent(id)?;
    Some(agent_bounds(agent))
}

fn agent_bounds(agent: &crate::engine::ai::AiAgent) -> (Vec3, Vec3) {
    let p = agent.position;
    let r = agent.profile.radius;
    (
        Vec3::new(p.x - r, p.y, p.z - r),
        Vec3::new(p.x + r, p.y + agent.profile.height, p.z + r),
    )
}

fn refuse_unsupported_occupants(items: &Items, frame: &CabinFrame) -> Result<(), String> {
    for body in items.world.snapshots().iter().filter(|b| {
        b.motion.is_movable() && !items.authored.iter().any(|(key, _, _)| *key == b.key)
    }) {
        if let Some((min, max)) = items.world.body_bounds(body.key)
            && frame.contains_bounds(min, max)
        {
            return Err(
                "Session-created props are not yet portable; use an authored movable prop".into(),
            );
        }
    }
    for actor in items.world.ragdoll_snapshots() {
        if actor.world_positions.iter().any(|p| {
            let local = frame.local(Vec3::from_array(*p));
            local.x.abs() < 1.2
                && local.z > 0.0
                && local.z < 2.4
                && local.y >= 0.0
                && local.y < crate::engine::elevator::HEIGHT
        }) {
            return Err(format!(
                "Articulated actor '{}' cannot travel yet; restore its NPC controller first",
                actor.id
            ));
        }
    }
    Ok(())
}

impl Ledger {
    pub(super) const fn has_travellers(&self) -> bool {
        !self.entries.is_empty()
    }

    fn remove_travellers_from_source(&self, level: &mut LevelDef) {
        if !self.has_travellers() {
            return;
        }
        let ids = level.prop_instance_ids();
        let has_departed_props = self
            .entries
            .iter()
            .any(|record| record.origin_level == level.id);
        level.props = std::mem::take(&mut level.props)
            .into_iter()
            .zip(ids)
            .filter_map(|(mut prop, id)| {
                if self.entries.iter().any(|record| {
                    record.id == id || (record.origin_level == level.id && record.origin_id == id)
                }) {
                    return None;
                }
                // Removing a passenger must not renumber implicit identities
                // used by the remaining residents and their saved placements.
                if has_departed_props
                    && crate::engine::level::authored_instance_id(prop.id.as_deref()).is_none()
                {
                    prop.id = Some(id);
                }
                Some(prop)
            })
            .collect();
    }

    fn remember_npc_residents(&mut self, level: &str, revision: &str, items: &Items) {
        let poses: BTreeMap<_, _> = items
            .authored
            .iter()
            .filter_map(|(key, id, _)| {
                let pose = items.world.npc_placed_pose(*key)?;
                Some((
                    id.clone(),
                    ResidentPose {
                        position: pose.position.to_array(),
                        rotation: pose.rotation.to_array(),
                    },
                ))
            })
            .collect();
        if poses.is_empty() {
            drop(self.npc_residents.remove(level));
        } else {
            drop(self.npc_residents.insert(
                level.into(),
                ResidentProps {
                    revision: revision.into(),
                    poses,
                },
            ));
        }
    }

    pub(super) fn restore_npc_residents(
        &self,
        level: &str,
        revision: &str,
        items: &mut super::item_runtime::PreparedItems,
    ) -> Result<(), String> {
        let Some(residents) = self
            .npc_residents
            .get(level)
            .filter(|resident| resident.revision == revision)
        else {
            return Ok(());
        };
        for (id, saved) in &residents.poses {
            let key = items
                .authored
                .iter()
                .find_map(|(key, name, _)| (name == id).then_some(*key))
                .ok_or("NPC-only prop no longer exists in the returning level")?;
            if !items.world.restore_npc_placed_pose(
                key,
                crate::engine::physics::ItemPose {
                    position: Vec3::from_array(saved.position),
                    rotation: Quat::from_array(saved.rotation),
                },
            ) {
                return Err(format!(
                    "Invalid NPC placement for '{id}' in the returning level"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn forget_npc_residents(&mut self, level: &str) {
        drop(self.npc_residents.remove(level));
    }

    pub fn validate_arrivals(
        &self,
        game: &crate::game::Game,
        items: Option<&super::item_runtime::PreparedItems>,
        level: &str,
    ) -> Result<(), String> {
        for agent in game.entities().ai().agents() {
            check_npc_player(
                game,
                agent.position,
                agent.profile.radius,
                agent.profile.height,
            )?;
            if items.is_some_and(|prepared| {
                !prepared.world.passenger_space_clear(
                    agent.position,
                    agent.profile.height,
                    agent.profile.radius,
                )
            }) {
                return Err(format!(
                    "Arrival is obstructed for resident NPC '{}'",
                    agent.instance_id
                ));
            }
        }
        for record in self.entries.iter().filter(|r| r.host == level) {
            let Some(agent) = game.entities().ai().agent(record.runtime_id()) else {
                continue;
            };
            check_npc_space(
                game,
                agent.instance_id.as_str(),
                agent.position,
                agent.profile.radius,
                agent.profile.height,
            )?;
            if game
                .navigation
                .as_ref()
                .and_then(|nav| nav.compatible_class_index(&agent.profile.class()))
                .is_none()
            {
                return Err(format!(
                    "Destination has no safe baked navigation class for NPC '{}'",
                    agent.instance_id
                ));
            }
            if items.is_some_and(|i| {
                !i.world.passenger_space_clear(
                    agent.position,
                    agent.profile.height,
                    agent.profile.radius,
                )
            }) {
                return Err(format!(
                    "Arrival is obstructed for NPC '{}'",
                    agent.instance_id
                ));
            }
        }
        Ok(())
    }
    pub fn has_host(&self, level: &str) -> bool {
        self.entries.iter().any(|r| r.host == level) || self.npc_residents.contains_key(level)
    }
    pub(super) fn refresh(
        &mut self,
        level: &LevelDef,
        game: &crate::game::Game,
        items: &Items,
    ) -> Result<(), String> {
        for record in self.entries.iter_mut().filter(|r| r.host == level.id) {
            let live_id = if record.origin_level == level.id
                && game.entities().handle_of(&record.origin_id).is_some()
            {
                &record.origin_id
            } else {
                &record.id
            };
            let live_name = live_id.clone();
            Self::observe(record, &live_name, game, items)?;
        }
        Ok(())
    }

    fn observe(
        record: &mut Traveller,
        id: &str,
        game: &crate::game::Game,
        items: &Items,
    ) -> Result<(), String> {
        record.state = game.entities().passenger_record(id)?;
        let handle = game
            .entities()
            .handle_of(id)
            .ok_or("Travelled entity disappeared")?;
        let transform = game
            .entities()
            .components()
            .transforms
            .get(handle)
            .ok_or("Passenger transform disappeared")?;
        record.position = transform.position;
        record.orientation = Quat::from_rotation_y(transform.yaw_degrees.to_radians());
        if let Some(item) = items
            .authored
            .iter()
            .find(|(_, name, _)| name.as_str() == id)
        {
            let (pose, _) = items
                .world
                .body_pose_velocity(item.0)
                .ok_or("Passenger body disappeared")?;
            record.position = pose.position;
            record.orientation = pose.rotation;
            record.physical = items
                .world
                .transport_checkpoint(std::slice::from_ref(item))?
                .into_iter()
                .next()
                .map(|(_, state)| state);
        }
        record.state.set_pose(
            id,
            record.position,
            record
                .orientation
                .to_euler(glam::EulerRot::YXZ)
                .0
                .to_degrees(),
        );
        Ok(())
    }

    fn capture(
        &mut self,
        level: &LevelDef,
        game: &crate::game::Game,
        items: &Items,
        frame: &CabinFrame,
        arrival: &str,
        shared: bool,
    ) -> Result<Transfer, String> {
        refuse_unsupported_occupants(items, frame)?;
        self.refresh(level, game, items)?;
        let ids = level.prop_instance_ids();
        let mut selected = Vec::new();
        let mut aliases = Vec::new();
        for (prop, id) in level.props.iter().zip(ids) {
            if stays_in_level(prop)
                || (shared && crate::game::multiplayer::shared_world::shareable(prop))
            {
                continue;
            }
            let Some((min, max)) = body_bounds(game, items, &id) else {
                continue;
            };
            if !frame.contains_bounds(min, max) {
                let centre = frame.local(Vec3::new(
                    f32::midpoint(min.x, max.x),
                    f32::midpoint(min.y, max.y),
                    f32::midpoint(min.z, max.z),
                ));
                if centre.x.abs() < 1.2
                    && centre.z > 0.36
                    && centre.z < 2.4
                    && centre.y >= 0.0
                    && centre.y < crate::engine::elevator::HEIGHT
                {
                    return Err(format!(
                        "Passenger '{id}' does not fit completely inside the cabin"
                    ));
                }
                continue;
            }
            portable_definition(prop).map_err(|e| format!("Passenger '{id}': {e}"))?;
            let found_index = self.entries.iter().position(|r| {
                r.host == level.id
                    && (r.id == id || (r.origin_level == level.id && r.origin_id == id))
            });
            let index = if let Some(previous) = found_index {
                previous
            } else {
                if self.entries.len() >= MAX_TRAVELLERS {
                    return Err("Elevator traveller limit reached (32)".into());
                }
                let hash = crate::engine::package::hash::sha256_hex(
                    format!("{}\n{id}", level.id).as_bytes(),
                );
                let token = format!(
                    "travel_{}",
                    hash.get(..32).ok_or("Invalid passenger identity")?
                );
                let state = game.entities().passenger_record(&id)?;
                self.entries.push(Traveller {
                    id: token,
                    origin_level: level.id.clone(),
                    origin_id: id.clone(),
                    host: level.id.clone(),
                    definition: prop.clone(),
                    position: Vec3::ZERO,
                    orientation: Quat::IDENTITY,
                    state,
                    physical: None,
                });
                self.entries.len().saturating_sub(1)
            };
            let record = self
                .entries
                .get_mut(index)
                .ok_or("Passenger slot missing")?;
            Self::observe(record, &id, game, items)?;
            record.state.cabin_home(frame);
            aliases.push((id, record.id.clone()));
            selected.push(record.id.clone());
        }
        if let Some(held) = items.world.held()
            && !items
                .authored
                .iter()
                .any(|(key, id, _)| *key == held && aliases.iter().any(|(old, _)| old == id))
        {
            return Err("Bring the whole held prop inside the cabin before travelling".into());
        }
        for agent in game.entities().ai().agents() {
            let (min, max) = agent_bounds(agent);
            if frame.contains_bounds(min, max)
                && !aliases.iter().any(|(id, _)| *id == agent.instance_id)
            {
                return Err(format!(
                    "Runtime NPC '{}' is not yet portable; use an authored NPC",
                    agent.instance_id
                ));
            }
        }
        for record in self.entries.iter_mut().filter(|r| selected.contains(&r.id)) {
            record.state.remap_targets(&aliases);
        }
        Ok(Transfer {
            from: frame.clone(),
            arrival: arrival.into(),
            selected,
        })
    }

    pub fn restore_world(&self, game: &mut crate::game::Game, level: &str) -> Result<(), String> {
        for record in self.entries.iter().filter(|r| r.host == level) {
            game.entities_mut().restore_passenger(&record.state)?;
        }
        Ok(())
    }

    pub fn restore_items(
        &self,
        items: &mut super::item_runtime::PreparedItems,
        level: &str,
    ) -> Result<(), String> {
        let records: Vec<_> = self
            .entries
            .iter()
            .filter(|r| r.host == level)
            .filter_map(|r| {
                r.physical
                    .as_ref()
                    .map(|p| (r.runtime_id().into(), p.clone()))
            })
            .collect();
        let selected: Vec<_> = items
            .authored
            .iter()
            .filter(|(_, id, _)| records.iter().any(|(name, _)| name == id))
            .cloned()
            .collect();
        items.world.restore_checkpoint(&selected, &records)?;
        for (key, id, _) in &selected {
            if items
                .world
                .body_penetration_depth(*key)
                .is_none_or(|d| d > 0.004)
            {
                return Err(format!(
                    "Arrival is obstructed for passenger '{id}'; departure retained"
                ));
            }
        }
        Ok(())
    }
}

/// Only fixed light ordinals and mobile actor model identities can change
/// the interpretation of the otherwise immutable prepared batches.
pub(super) struct VisitOwners {
    fixtures: u32,
    props: Vec<(u32, String)>,
    actors: Vec<String>,
}

fn placed_model(catalog: &PropCatalog, prop: &PropDef) -> Option<String> {
    let path = catalog.assets().placeable(&prop.model)?.model.as_deref()?;
    Some(crate::engine::props::model_variant_identity(
        path,
        &prop.material_overrides,
    ))
}

impl VisitOwners {
    pub(super) fn capture(level: &LevelDef, catalog: &PropCatalog) -> Result<Self, String> {
        let mut actors: Vec<_> = level
            .props
            .iter()
            .filter(|p| {
                !p.is_physics_movable()
                    && !p.shadow_only
                    && p.components
                        .iter()
                        .any(|c| matches!(c, crate::engine::level::ComponentDef::Ai(_)))
            })
            .filter_map(|p| placed_model(catalog, p))
            .collect();
        actors.sort_unstable();
        actors.dedup();
        let prefix = level.ceiling_lights.len();
        let fixtures = u32::try_from(prefix).map_err(|e| e.to_string())?;
        let mut props = Vec::new();
        if level
            .props
            .iter()
            .any(|prop| prop.light_control().is_some())
        {
            for (index, (prop, id)) in level
                .props
                .iter()
                .zip(level.prop_instance_ids())
                .enumerate()
            {
                if prop.light_control().is_some() {
                    let ordinal = prop
                        .light_control_index(prefix, index)
                        .ok_or("Prop light controller index overflow")?;
                    props.push((ordinal, id));
                }
            }
        }
        Ok(Self {
            fixtures,
            props,
            actors,
        })
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.light_bytes().saturating_add(self.actor_bytes())
    }

    pub(super) fn actor_bytes(&self) -> usize {
        self.actors.iter().fold(
            self.actors.capacity().saturating_mul(size_of::<String>()),
            |n, model| n.saturating_add(model.capacity()),
        )
    }

    pub(super) fn light_bytes(&self) -> usize {
        self.props.iter().fold(
            self.props
                .capacity()
                .saturating_mul(size_of::<(u32, String)>()),
            |total, (_, id)| total.saturating_add(id.capacity()),
        )
    }

    /// Both inputs have passed entity validation, including unique instance
    /// IDs. Check their correspondence even on a retained graphics reload.
    pub(super) fn visit_build(
        &self,
        level: &LevelDef,
        catalog: &PropCatalog,
        stored: &Arc<LevelBuild>,
    ) -> Result<Arc<LevelBuild>, String> {
        let live = Self::capture(level, catalog)?;
        if self.fixtures != live.fixtures
            || self
                .props
                .iter()
                .map(|(_, id)| id)
                .ne(live.props.iter().map(|(_, id)| id))
        {
            return Err("Elevator travel changed a fixed light owner".into());
        }
        // A departed model no longer participates in the live character
        // claim plan. Keep that absence from resurrecting its old bind pose.
        // A batch shared with any remaining placement must stay available.
        let mut departed: std::collections::BTreeSet<_> = self
            .actors
            .iter()
            .filter(|path| live.actors.binary_search(path).is_err())
            .collect();
        if !departed.is_empty() {
            for model in level
                .props
                .iter()
                .filter(|p| !p.is_physics_movable() && !p.shadow_only && p.float.is_none())
                .filter_map(|p| placed_model(catalog, p))
            {
                let _remaining = departed.remove(&model);
            }
        }
        let moved = self.props != live.props || !departed.is_empty();
        let mut batches = Vec::new();
        let _reservation = if moved {
            let reservation = crate::engine::resources::allocation(stored.metadata_bytes())?;
            batches
                .try_reserve_exact(stored.batches.len())
                .map_err(|e| e.to_string())?;
            Some(reservation)
        } else {
            None
        };
        for (index, batch) in stored.batches.iter().enumerate() {
            if index.is_multiple_of(1024) {
                crate::engine::resources::checkpoint()?;
            }
            if !batch.casts_static_lighting
                && batch.light_control.is_none()
                && departed.contains(&batch.model)
            {
                continue;
            }
            let mut control = batch.light_control;
            if let Some(ordinal) = control
                && ordinal >= self.fixtures
            {
                let owner = self
                    .props
                    .binary_search_by_key(&ordinal, |(key, _)| *key)
                    .ok()
                    .and_then(|slot| live.props.get(slot))
                    .ok_or_else(|| {
                        format!("Prepared prop batch {index} has no light owner {ordinal}")
                    })?;
                control = Some(owner.0);
            }
            if moved {
                // Vertices, indices and images are Arc-backed, including
                // compact and shared records. Only the draw metadata differs.
                batches.push(crate::engine::render::PropMeshBatch {
                    light_control: control,
                    ..batch.clone()
                });
            }
        }
        if !moved {
            return Ok(Arc::clone(stored));
        }
        Ok(Arc::new(LevelBuild {
            mesh: Arc::clone(&stored.mesh),
            batches,
            placement: stored.placement.clone(),
            timings: stored.timings,
        }))
    }
}

impl Visit {
    fn validate(&self, catalog: &crate::engine::loader::PropCatalog) -> Result<(), String> {
        if self.ledger.entries.len() > MAX_TRAVELLERS {
            return Err("Too many transported entities".into());
        }
        if self.ledger.npc_residents.len() > crate::engine::project::MAX_PROJECT_LEVELS {
            return Err("Too many levels with saved NPC prop placements".into());
        }
        for (level, residents) in &self.ledger.npc_residents {
            crate::engine::project::validate_id(level)?;
            residents.validate()?;
        }
        for record in &self.ledger.entries {
            portable_definition(&record.definition)?;
            if !catalog.contains(&record.definition.model) {
                return Err("Transported model is not in the installed catalogue".into());
            }
            if !record.position.is_finite()
                || record.position.abs().max_element() > 100_000.0
                || !record.orientation.is_finite()
                || (record.orientation.length_squared() - 1.0).abs() > 0.001
            {
                return Err("Invalid transported entity pose".into());
            }
        }
        Ok(())
    }

    /// A graphics refresh retains the running `EntityWorld`. A passenger
    /// moved by a local elevator still occupies its original prop slot.
    /// Update only the live pose, preserving implicit IDs and all ordering.
    pub(super) fn refresh(
        self,
        level: &mut LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
    ) -> Result<Ledger, String> {
        self.validate(catalog)?;
        if self.transfer.is_some() {
            return Err("A graphics refresh cannot transfer elevator passengers".into());
        }
        let mut residents = self
            .ledger
            .entries
            .iter()
            .filter(|record| record.host == level.id)
            .peekable();
        if residents.peek().is_some() {
            let ids = level.prop_instance_ids();
            for record in residents {
                let floor_y = record.floor_y(level);
                let prop = ids
                    .iter()
                    .position(|id| id == record.runtime_id())
                    .and_then(|slot| level.props.get_mut(slot))
                    .ok_or("Elevator passenger missing from the displayed level")?;
                portable_definition(prop)?;
                if prop.model != record.definition.model {
                    return Err("Elevator passenger model changed during graphics refresh".into());
                }
                record.place(prop, floor_y);
            }
        }
        Ok(self.ledger)
    }

    /// Runs on the loading worker before physics, AI and character preparation.
    pub fn apply(
        mut self,
        level: &mut LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
    ) -> Result<Ledger, String> {
        self.validate(catalog)?;
        if let Some(transfer) = &self.transfer {
            let def = level
                .elevators
                .iter()
                .find(|e| e.id == transfer.arrival)
                .ok_or("Arrival elevator is missing")?;
            let target = CabinFrame::from_elevator(&Elevator::new(def));
            let turn = transfer.from.turn_to(&target);
            for record in self
                .ledger
                .entries
                .iter_mut()
                .filter(|r| transfer.selected.contains(&r.id))
            {
                let crossing = record.host != level.id;
                record.host.clone_from(&level.id);
                record.position = crate::engine::elevator::map_cabin_point(
                    transfer.from.origin,
                    target.origin,
                    turn,
                    record.position,
                );
                record.orientation = turn.mul_quat(record.orientation).normalize();
                if crossing {
                    record.state.retain_targets(&transfer.selected);
                }
                let live_name = record.runtime_id().to_string();
                record
                    .state
                    .relocate(&live_name, transfer.from.origin, target.origin, turn);
                record.physical = record
                    .physical
                    .as_ref()
                    .map(|p| p.transported(transfer.from.origin, target.origin, turn));
            }
        }
        let aliases: Vec<_> = self
            .ledger
            .entries
            .iter()
            .filter(|r| r.host == level.id)
            .map(|r| (r.id.clone(), r.runtime_id().to_string()))
            .collect();
        for record in self
            .ledger
            .entries
            .iter_mut()
            .filter(|r| r.host == level.id)
        {
            let live_name = record.runtime_id().to_string();
            record.state.set_pose(
                &live_name,
                record.position,
                record
                    .orientation
                    .to_euler(glam::EulerRot::YXZ)
                    .0
                    .to_degrees(),
            );
            record.state.remap_targets(&aliases);
        }
        self.ledger.remove_travellers_from_source(level);
        for record in self.ledger.entries.iter().filter(|r| r.host == level.id) {
            let mut prop = record.definition.clone();
            prop.id = Some(record.runtime_id().into());
            record.place(&mut prop, record.floor_y(level));
            level.props.push(prop);
        }
        if level
            .props
            .iter()
            .filter(|p| p.is_physics_movable())
            .count()
            > crate::engine::level::MAX_LEVEL_PHYSICS_PROPS
        {
            return Err("Destination has too many physics props for elevator passengers".into());
        }
        Ok(self.ledger)
    }
}

impl FrameLoop<'_> {
    pub(super) fn finish_local_elevator_cargo(&mut self) {
        let Some(trip) = self.game.take_local_elevator_trip() else {
            return;
        };
        if let Err(problem) = self.move_local_cargo(&trip) {
            self.game.rollback_local_elevator_trip(&trip);
            self.synchronize_physical_player();
            self.sync_mechanisms();
            self.elevator_notice(&problem);
        }
    }

    fn move_local_cargo(
        &mut self,
        trip: &crate::game::elevator_transport::LocalTrip,
    ) -> Result<(), String> {
        let loaded = self
            .current_level
            .as_ref()
            .ok_or("Local elevator has no level")?;
        let mut ledger = self.elevator_cargo.clone();
        let transfer = ledger.capture(
            &loaded.level,
            self.game,
            &self.items,
            &trip.from,
            &trip.target_id,
            false,
        )?;
        let turn = trip.from.turn_to(&trip.to);
        let mut states = Vec::new();
        let mut physical = Vec::new();
        let mut aliases = Vec::new();
        for record in ledger.entries.iter().filter(|r| r.host == loaded.level.id) {
            let live = if record.origin_level == loaded.level.id
                && self.game.entities().handle_of(&record.origin_id).is_some()
            {
                record.origin_id.clone()
            } else {
                record.id.clone()
            };
            aliases.push((record.id.clone(), live));
        }
        for record in ledger
            .entries
            .iter_mut()
            .filter(|r| transfer.selected.contains(&r.id))
        {
            record.position = crate::engine::elevator::map_cabin_point(
                trip.from.origin,
                trip.to.origin,
                turn,
                record.position,
            );
            record.orientation = turn.mul_quat(record.orientation).normalize();
            record
                .state
                .relocate(&record.id, trip.from.origin, trip.to.origin, turn);
            record.physical = record
                .physical
                .as_ref()
                .map(|p| p.transported(trip.from.origin, trip.to.origin, turn));
            let live = aliases
                .iter()
                .find(|(id, _)| *id == record.id)
                .map(|(_, id)| id.clone())
                .ok_or("Passenger alias missing")?;
            check_local_npc(self.game, &self.items, record, &live, &aliases, &transfer)?;
            let mut state = record.state.clone();
            state.set_pose(
                &live,
                record.position,
                record
                    .orientation
                    .to_euler(glam::EulerRot::YXZ)
                    .0
                    .to_degrees(),
            );
            state.remap_targets(&aliases);
            states.push(state);
            if let Some(item) = &record.physical {
                physical.push((live, item.clone()));
            }
        }
        // Validate semantic restoration before changing any resident owner.
        let mut witness = crate::engine::entities::EntityWorld::from_level(&loaded.level);
        for state in &states {
            witness.restore_passenger(state)?;
        }
        let selected: Vec<_> = self
            .items
            .authored
            .iter()
            .filter(|(_, id, _)| physical.iter().any(|(name, _)| name == id))
            .cloned()
            .collect();
        self.synchronize_physical_player();
        check_local_residents(
            self.game,
            &self.items,
            &selected,
            &physical,
            &aliases,
            &transfer,
        )?;
        self.items.world.restore_transport(&selected, &physical)?;
        for state in &states {
            self.game.entities_mut().restore_passenger(state)?;
        }
        self.elevator_cargo = ledger;
        self.update_item_triggers(true);
        self.trace_world("elevator_cargo_transferred");
        Ok(())
    }

    pub(super) fn cargo_visit(&self, source: &super::loading::Source) -> Result<Visit, String> {
        if let Some(resume) = &self.checkpoints.resume {
            return Ok(Visit {
                ledger: resume.snapshot.elevator_cargo.clone(),
                transfer: None,
            });
        }
        let mut ledger = self.elevator_cargo.clone();
        let mut transfer = None;
        if let Some(loaded) = self.current_level.as_ref() {
            let path = match source {
                super::loading::Source::Entry(e, _) => &e.path,
                super::loading::Source::Retained(l, _) => &l.entry.path,
            };
            if *path != loaded.entry.path {
                ledger = Ledger::default();
            } else if let Some(arrival) = &self.elevator_arrival {
                transfer = Some(ledger.capture(
                    &loaded.level,
                    self.game,
                    &self.items,
                    &arrival.frame,
                    &arrival.id,
                    self.shared_role().is_some(),
                )?);
            } else {
                ledger.refresh(&loaded.level, self.game, &self.items)?;
            }
            if *path == loaded.entry.path
                && source.level_id() != loaded.level.id
                && let Some(revision) = &self.checkpoints.live_revision
            {
                ledger.remember_npc_residents(
                    &loaded.level.id,
                    revision.manifest_sha256(),
                    &self.items,
                );
            }
        }
        Ok(Visit { ledger, transfer })
    }
}

fn check_local_residents(
    game: &crate::game::Game,
    items: &Items,
    selected: &[(u64, String, String)],
    physical: &[(String, crate::engine::physics::checkpoint::Item)],
    aliases: &[(String, String)],
    transfer: &Transfer,
) -> Result<(), String> {
    if !items
        .world
        .player_pose_clear(super::item_runtime::player_context(game))
    {
        return Err("The arrival cabin is obstructed at the rider's position".into());
    }
    for agent in game.entities().ai().agents().iter().filter(|agent| {
        !aliases.iter().any(|(canonical, id)| {
            transfer.selected.contains(canonical) && *id == agent.instance_id
        })
    }) {
        check_npc_player(
            game,
            agent.position,
            agent.profile.radius,
            agent.profile.height,
        )?;
        if !items.world.transport_actor_clear(
            selected,
            physical,
            agent.position,
            agent.profile.height,
            agent.profile.radius,
        )? {
            return Err(format!(
                "An NPC is occupying the arrival space for transported props: '{}'",
                agent.instance_id
            ));
        }
    }
    Ok(())
}

fn check_local_npc(
    game: &crate::game::Game,
    items: &Items,
    record: &Traveller,
    live: &str,
    aliases: &[(String, String)],
    transfer: &Transfer,
) -> Result<(), String> {
    if let Some(agent) = game.entities().ai().agent(live) {
        if !items.world.passenger_space_clear(
            record.position,
            agent.profile.height,
            agent.profile.radius,
        ) {
            return Err(format!(
                "Elevator destination is obstructed for NPC '{live}'"
            ));
        }
        check_npc_player(
            game,
            record.position,
            agent.profile.radius,
            agent.profile.height,
        )?;
        if !game.body_fits_for(record.position, agent.profile.height, agent.profile.radius) {
            return Err(format!(
                "Elevator destination is obstructed for NPC '{live}'"
            ));
        }
        for other in game.entities().ai().agents().iter().filter(|a| {
            !aliases.iter().any(|(canonical, id)| {
                transfer.selected.contains(canonical) && *id == a.instance_id
            })
        }) {
            if record.position.y < other.position.y + other.profile.height
                && other.position.y < record.position.y + agent.profile.height
                && Vec3::new(
                    record.position.x - other.position.x,
                    0.0,
                    record.position.z - other.position.z,
                )
                .length()
                    < agent.profile.radius + other.profile.radius
            {
                return Err("An NPC is occupying the arrival cabin".into());
            }
        }
    }
    Ok(())
}

fn check_npc_player(
    game: &crate::game::Game,
    position: Vec3,
    radius: f32,
    height: f32,
) -> Result<(), String> {
    let player = game.player_position;
    let half = game.body_half();
    let near_x = position.x.clamp(player.x - half, player.x + half);
    let near_z = position.z.clamp(player.z - half, player.z + half);
    let dx = position.x - near_x;
    let dz = position.z - near_z;
    if position.y < game.feet_y() + game.body_height()
        && game.feet_y() < position.y + height
        && dz.mul_add(dz, dx * dx) < radius.mul_add(radius, -0.0001)
    {
        return Err("An NPC would overlap the rider at arrival".into());
    }
    Ok(())
}

fn check_npc_space(
    game: &crate::game::Game,
    id: &str,
    position: Vec3,
    radius: f32,
    height: f32,
) -> Result<(), String> {
    check_npc_player(game, position, radius, height)?;
    if !game.body_fits_for(position, height, radius) {
        return Err(format!("Arrival is obstructed for NPC '{id}'"));
    }
    for other in game
        .entities()
        .ai()
        .agents()
        .iter()
        .filter(|a| a.instance_id != id)
    {
        let dx = position.x - other.position.x;
        let dz = position.z - other.position.z;
        let distance = radius + other.profile.radius;
        if position.y < other.position.y + other.profile.height
            && other.position.y < position.y + height
            && dz.mul_add(dz, dx * dx) < distance.mul_add(distance, -0.0001)
        {
            return Err("NPC passengers overlap at arrival".into());
        }
    }
    Ok(())
}
