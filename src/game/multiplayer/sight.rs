//! Member-scoped authored occlusion and clearance without a second solver.

use super::shared_world::{Aim, SharedItem, shareable};
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::entities::SharedLighting;
use crate::engine::interact::{
    Interactable, clear_pickup_ray_indexed, nearest_target_indexed, target_distance,
};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::physics::{PICKUP_REACH, SharedBody, SharedFixedShape, SharedPickupShape};
use glam::{Vec2, Vec3};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[cfg(test)]
#[path = "../tests/shared_sight.rs"]
mod tests;

pub(in crate::game) struct MemberSight {
    walls: Vec<WallAabb>,
    index: Mutex<CollisionIndex>,
    motion_walls: Vec<WallAabb>,
    motion_index: Mutex<CollisionIndex>,
    doors: Vec<DoorCollider>,
    items: BTreeMap<u64, SharedPickupShape>,
    fixed: BTreeMap<u64, SharedFixedShape>,
    switches: BTreeMap<u64, String>,
    targets: Vec<Interactable>,
}

impl MemberSight {
    pub(in crate::game) fn prepare(
        level: &LevelDef,
        lighting: &SharedLighting,
        targets: Vec<Interactable>,
    ) -> Result<Self, String> {
        let walls = level.collision_aabbs();
        let index = CollisionIndex::build(&walls);
        let motion_walls = level.item_collision_aabbs_from(&walls);
        let motion_index = CollisionIndex::build(&motion_walls);
        let doors = crate::engine::door::Doors::from_level(level).colliders();
        let mut result = Self {
            walls,
            index: Mutex::new(index),
            motion_walls,
            motion_index: Mutex::new(motion_index),
            doors,
            items: BTreeMap::new(),
            fixed: BTreeMap::new(),
            switches: lighting
                .switch_targets()
                .map(|(slot, target)| (slot, target.id.clone()))
                .collect(),
            targets,
        };
        result.prepare_physical(level)?;
        Ok(result)
    }

    fn prepare_physical(&mut self, level: &LevelDef) -> Result<(), String> {
        let relevant = |prop: &crate::engine::level::PropDef| {
            shareable(prop)
                || prop.has_fixed_physics_shape()
                || crate::engine::props::model_collision::stock(prop).is_some()
        };
        if !level.props.iter().any(relevant) {
            return Ok(());
        }
        let catalog = crate::engine::assets::AssetCatalog::load_default();
        let mut assets = crate::engine::props::PropAssets::load_default();
        let surfaces = LevelSurfaces::new(level);
        for (prop, id) in level
            .props
            .iter()
            .zip(level.prop_instance_ids())
            .filter(|(prop, _)| relevant(prop))
        {
            crate::engine::resources::checkpoint()?;
            let slot = crate::engine::package::hash::authored_slot(&id);
            if let Some(parts) = crate::engine::props::model_collision::stock(prop) {
                let fixed = SharedFixedShape::from_stock(prop, parts, &surfaces);
                if self.fixed.insert(slot, fixed).is_some() {
                    return Err("Duplicate shared fixed collider identity".into());
                }
                continue;
            }
            let profile = prop
                .physics
                .as_ref()
                .ok_or("Missing shared physics profile")?;
            let (min, max) =
                crate::engine::props::rigid_model_bounds(&mut assets, &catalog, &prop.model)?;
            let bounds = (Vec3::from_array(min), Vec3::from_array(max));
            if prop.has_fixed_physics_shape() {
                let position = Vec3::new(
                    prop.x,
                    surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                    prop.z,
                );
                let body = SharedBody::placed(position, prop.orientation());
                let fixed = SharedFixedShape::new(profile, bounds, prop.scale, body)?;
                if self.fixed.insert(slot, fixed).is_some() {
                    return Err("Duplicate shared fixed collider identity".into());
                }
            } else {
                let fitted = catalog.fitted_pickup_physics(&prop.model, profile);
                let shape = SharedPickupShape::new(&fitted, bounds, prop.scale)?;
                if self.items.insert(slot, shape).is_some() {
                    return Err("Duplicate shared pickup collider identity".into());
                }
            }
        }
        Ok(())
    }

    fn first_body(
        &self,
        aim: Aim,
        reach: f32,
        items: impl Iterator<Item = SharedItem>,
    ) -> Option<(f32, u64)> {
        items
            .filter_map(|item| {
                let distance = self.items.get(&item.slot)?.ray_entry(
                    item.body,
                    aim.eye(),
                    aim.direction(),
                    reach,
                )?;
                Some((distance, item.slot))
            })
            .min_by(|left, right| left.0.total_cmp(&right.0))
    }

    pub(in crate::game) fn pickup_visible(
        &self,
        aim: Aim,
        slot: u64,
        items: impl Iterator<Item = SharedItem>,
    ) -> bool {
        if !self.items.get(&slot).is_some_and(|shape| shape.fits_pickup) {
            return false;
        }
        self.first_body(aim, PICKUP_REACH, items)
            .is_some_and(|(distance, hit)| {
                hit == slot
                    && self.fixed.values().all(|fixed| {
                        fixed
                            .ray_entry(aim.eye(), aim.direction(), distance)
                            .is_none()
                    })
                    && self.index.lock().is_ok_and(|index| {
                        clear_pickup_ray_indexed(
                            aim.eye(),
                            aim.direction(),
                            distance,
                            &index,
                            &self.walls,
                            &self.doors,
                        )
                    })
            })
    }

    pub(in crate::game) fn switch_visible(
        &self,
        aim: Aim,
        slot: u64,
        items: impl Iterator<Item = SharedItem>,
    ) -> bool {
        let Some(id) = self.switches.get(&slot) else {
            return false;
        };
        let reach = self.index.lock().ok().and_then(|index| {
            nearest_target_indexed(
                aim.eye(),
                aim.direction(),
                &self.targets,
                &index,
                &self.walls,
                &self.doors,
            )
            .and_then(|which| self.targets.get(which))
            .filter(|item| item.id == *id)
            .and_then(|item| target_distance(aim.eye(), aim.direction(), item, &self.doors))
        });
        reach.is_some_and(|distance| {
            self.first_body(aim, distance, items).is_none()
                && self.fixed.iter().all(|(fixed_slot, fixed)| {
                    *fixed_slot == slot
                        || fixed
                            .ray_entry(aim.eye(), aim.direction(), distance)
                            .is_none()
                })
        })
    }

    pub(in crate::game) fn motion_clear(
        &self,
        slot: u64,
        from: SharedBody,
        to: SharedBody,
        items: impl Iterator<Item = SharedItem>,
    ) -> bool {
        let Some(shape) = self.items.get(&slot) else {
            return false;
        };
        let motion = shape.sweep(from, to);
        let [source_x, _, source_z] = from.position;
        let [target_x, _, target_z] = to.position;
        self.motion_index.lock().is_ok_and(|index| {
            let mut clear = true;
            index.for_each_swept_disc(
                Vec2::new(source_x, source_z),
                Vec2::new(target_x, target_z),
                motion.radius(),
                &self.motion_walls,
                |wall| {
                    clear = clear && motion.clears_wall(wall);
                },
            );
            clear
        }) && self.doors.iter().all(|door| motion.clears_door(door))
            && self.fixed.values().all(|fixed| motion.clears_fixed(fixed))
            && items.filter(|item| item.slot != slot).all(|item| {
                self.items
                    .get(&item.slot)
                    .is_some_and(|other| motion.clears_item(other, item.body))
            })
    }
}
