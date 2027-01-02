//! Saved cargo, resident poses and placement in an arriving level.

use crate::engine::{
    elevator::{CabinFrame, Elevator},
    level::{LevelDef, LevelSurfaces, PropDef},
};

use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(in crate::game) const MAX_TRAVELLERS: usize = 32;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ledger {
    pub(in crate::game) entries: Vec<Traveller>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(in crate::game) npc_residents: BTreeMap<String, ResidentProps>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct ResidentProps {
    pub(in crate::game) revision: String,
    pub(in crate::game) poses: BTreeMap<String, ResidentPose>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct ResidentPose {
    pub(in crate::game) position: [f32; 3],
    pub(in crate::game) rotation: [f32; 4],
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
pub(in crate::game) struct Traveller {
    pub(in crate::game) id: String,
    pub(in crate::game) origin_level: String,
    pub(in crate::game) origin_id: String,
    pub(in crate::game) host: String,
    pub(in crate::game) definition: PropDef,
    pub(in crate::game) position: Vec3,
    pub(in crate::game) orientation: Quat,
    pub(in crate::game) state: crate::engine::entities::passengers::Record,
    pub(in crate::game) physical: Option<crate::engine::physics::checkpoint::Item>,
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

    pub(in crate::game) fn runtime_id(&self) -> &str {
        if self.host == self.origin_level {
            &self.origin_id
        } else {
            &self.id
        }
    }
}

pub(in crate::game) fn stays_in_level(prop: &PropDef) -> bool {
    prop.physics
        .as_ref()
        .is_some_and(|profile| profile.npc_only_movement)
}

pub(in crate::game) fn portable_definition(prop: &PropDef) -> Result<(), String> {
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
    pub(in crate::game) selected: Vec<String>,
}

pub struct Visit {
    pub ledger: Ledger,
    pub transfer: Option<Transfer>,
}

impl Ledger {
    pub(in crate::game) const fn has_travellers(&self) -> bool {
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

    pub(in crate::game) fn forget_npc_residents(&mut self, level: &str) {
        drop(self.npc_residents.remove(level));
    }

    pub fn has_host(&self, level: &str) -> bool {
        self.entries.iter().any(|r| r.host == level) || self.npc_residents.contains_key(level)
    }

    pub fn restore_world(&self, game: &mut crate::game::Game, level: &str) -> Result<(), String> {
        for record in self.entries.iter().filter(|r| r.host == level) {
            game.entities_mut().restore_passenger(&record.state)?;
        }
        Ok(())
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
    pub(in crate::game) fn refresh(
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
