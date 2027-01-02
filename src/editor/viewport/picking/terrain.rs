//! Picking follows the same region precedence and signed ramp surface as play.

use super::{Aabb, LevelDef, LevelSurfaces, ObjectId, PickObject, Vec3};
use crate::engine::level::{FloorRect, WallAxis};

pub(super) fn terrain_objects(level: &LevelDef) -> Vec<PickObject> {
    let surfaces = LevelSurfaces::new(level);
    let mut objects: Vec<PickObject> = Vec::new();
    for (room_index, room) in level.rooms.iter().enumerate() {
        for grid in surfaces.floor_bands(room, std::iter::empty()) {
            let xs = grid.xs;
            let zs = grid.zs;
            for x_span in xs.windows(2) {
                let &[x0, x1] = x_span else {
                    continue;
                };
                for z_span in zs.windows(2) {
                    let &[z0, z1] = z_span else {
                        continue;
                    };
                    let cell = FloorRect::new((x0, x1, z0, z1));
                    let slope = surfaces.ramp_in_cell(cell);
                    let region_match = surfaces.indexed_region_in_cell((x0, x1, z0, z1));
                    let id = slope.map_or_else(
                        || {
                            region_match.map_or(ObjectId::Room(room_index), |(index, _)| {
                                ObjectId::FloorRegion(index)
                            })
                        },
                        |(index, _)| ObjectId::Ramp(index),
                    );
                    let height = |px, pz| {
                        room.floor_y
                            + slope.map_or_else(
                                || region_match.map_or(0.0, |(_, region)| region.offset_y),
                                |(_, ramp)| ramp.offset_at(px, pz),
                            )
                    };
                    let index = objects
                        .iter()
                        .position(|object| object.id == id)
                        .unwrap_or_else(|| {
                            objects.push(PickObject::boxed(id, Aabb::EMPTY, Vec::new()));
                            objects.len().saturating_sub(1)
                        });
                    if let Some(object) = objects.get_mut(index) {
                        let mut add = |points: [Vec3; 4]| {
                            for point in points {
                                object.bounds.expand(point.to_array());
                            }
                            let [northwest, northeast, southeast, southwest] = points;
                            object.triangles.extend([
                                [northwest, northeast, southeast],
                                [northwest, southeast, southwest],
                            ]);
                        };
                        // Stairs are still selected through their carrier room.
                        // Pick the exposed treads, including below its base.
                        if slope.is_none()
                            && let Some(stair) = surfaces.stair_in_cell(room, cell)
                        {
                            let surface = stair.surface();
                            let (span, _) = cell.spans(surface.axis());
                            for step in surface.treads_in(span) {
                                let (lo, hi) = surface.tread_span(step);
                                let y = room.floor_y + surface.tread_offset(step);
                                let (left, right, near, far) = match surface.axis() {
                                    WallAxis::X => (x0.max(lo), x1.min(hi), z0, z1),
                                    WallAxis::Z => (x0, x1, z0.max(lo), z1.min(hi)),
                                };
                                if left < right && near < far {
                                    add([
                                        Vec3::new(left, y, near),
                                        Vec3::new(right, y, near),
                                        Vec3::new(right, y, far),
                                        Vec3::new(left, y, far),
                                    ]);
                                }
                            }
                        } else {
                            add([
                                Vec3::new(x0, height(x0, z0), z0),
                                Vec3::new(x1, height(x1, z0), z0),
                                Vec3::new(x1, height(x1, z1), z1),
                                Vec3::new(x0, height(x0, z1), z1),
                            ]);
                        }
                        if matches!(id, ObjectId::Room(_)) {
                            object.bounds.expand([x0, room.eave_y(), z0]);
                        } else {
                            object.bounds.expand([x0, room.floor_y, z0]);
                        }
                    }
                }
            }
        }
    }
    objects
}
