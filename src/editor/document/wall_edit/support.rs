//! Protect actual mounted backs during wall edits. Measurements are captured
//! from installed preview models or an already measured active placement.
//! Candidate motion uses geometry only, with no asset loading.
use super::{Document, ObjectId};
use crate::editor::{
    document::{EditRevision, mounting},
    tools::lighting::WALL_SWITCH,
    viewport::Viewport,
};
use crate::engine::{
    assets::AssetCatalog,
    electrical_panel,
    level::{LevelDef, LevelSurfaces, LightMount, WallFrame},
    spatial::Aabb,
};
use glam::Vec2;
use std::collections::BTreeMap;

#[derive(Default)]
pub(in crate::editor::document) struct Measurements {
    records: BTreeMap<String, Aabb>,
    revision: Option<EditRevision>,
}

impl Document {
    pub(in crate::editor) fn remember_wall_mounts(
        &mut self,
        catalog: &AssetCatalog,
        viewport: &Viewport,
    ) {
        if self.wall_mounts.revision == Some(self.revision()) || !viewport.document_scene_ready() {
            return;
        }
        let level = self.selected.level();
        if level.wall_segments.is_empty() {
            self.wall_mounts.revision = Some(self.revision());
            return;
        }
        let switches = level
            .props
            .iter()
            .enumerate()
            .find(|(_, p)| p.model == WALL_SWITCH)
            .map(|(i, _)| (WALL_SWITCH, ObjectId::Prop(i)));
        let fixtures = level
            .ceiling_lights
            .iter()
            .enumerate()
            .filter(|(_, f)| f.mount == LightMount::Wall)
            .map(|(i, f)| (f.fixture.as_str(), ObjectId::Light(i)));
        let mut seen = std::collections::BTreeSet::new();
        for (key, id) in switches.into_iter().chain(fixtures) {
            if seen.insert(key)
                && let Ok(bounds) = mounting::measure(level, id, catalog, |path| {
                    viewport
                        .resident_model(path)
                        .ok_or_else(|| "Waiting for model preview".into())
                })
            {
                let _old = self.wall_mounts.records.insert(key.to_owned(), bounds);
            }
        }
        self.wall_mounts.revision = Some(self.revision());
    }

    pub(in crate::editor) fn remember_wall_model(&mut self, key: &str, bounds: Aabb) {
        let _previous = self.wall_mounts.records.insert(key.to_owned(), bounds);
        self.wall_mounts.revision = None;
    }
}

#[derive(Clone, Copy)]
struct Back {
    origin: Vec2,
    normal: Vec2,
    bounds: Aabb,
    y: f32,
}

impl Back {
    fn read(
        level: &LevelDef,
        surfaces: &LevelSurfaces<'_>,
        id: ObjectId,
        measured: &Measurements,
    ) -> Option<Self> {
        if let ObjectId::Light(index) = id {
            let light = level.ceiling_lights.get(index)?;
            if light.mount != LightMount::Wall {
                return None;
            }
            let (sin, cos) = light.rotation_degrees.to_radians().sin_cos();
            return Some(Self {
                origin: Vec2::new(light.x, light.z),
                normal: Vec2::new(sin, cos),
                y: light.y?,
                bounds: *measured.records.get(&light.fixture)?,
            });
        }
        let ObjectId::Prop(index) = id else {
            return None;
        };
        let prop = level.props.get(index)?;
        let bounds = if prop.model == WALL_SWITCH {
            *measured.records.get(WALL_SWITCH)?
        } else if prop.electrical_panel.is_some() {
            let [width, height, depth] = electrical_panel::SIZE;
            Aabb {
                min: [-width * 0.5, -height * 0.5, 0.0],
                max: [width * 0.5, height * 0.5, depth],
            }
        } else {
            return None;
        };
        if prop.pitch_degrees != 0.0
            || prop.roll_degrees != 0.0
            || prop.span.is_some()
            || prop.float.is_some()
        {
            return None;
        }
        let (sin, cos) = prop.rotation_degrees.to_radians().sin_cos();
        Some(Self {
            origin: Vec2::new(prop.x, prop.z),
            normal: Vec2::new(sin, cos),
            y: surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
            bounds: Aabb {
                min: bounds.min.map(|v| v * prop.scale),
                max: bounds.max.map(|v| v * prop.scale),
            },
        })
    }

    fn span(self, frame: WallFrame) -> Option<(bool, f32, f32)> {
        // The measured back, rather than proximity to the wall or an
        // axis-aligned envelope, determines whether it is actually mounted.
        let local = frame.local(self.origin);
        let right = self.normal.dot(frame.normal) > 0.0;
        if self.normal.dot(frame.tangent).abs() > 0.0001 {
            return None;
        }
        let depth = if right { local.y } else { -local.y };
        let gap = depth + self.bounds.min[2] - frame.half_thickness;
        let precision = (4.0 * f32::EPSILON * self.origin.abs().max_element()).max(0.00025);
        if (gap - mounting::CLEARANCE).abs() > precision {
            return None;
        }
        let (left, end) = if right {
            (local.x + self.bounds.min[0], local.x + self.bounds.max[0])
        } else {
            (local.x - self.bounds.max[0], local.x - self.bounds.min[0])
        };
        Some((right, left, end))
    }

    fn supported(self, level: &LevelDef, surfaces: &LevelSurfaces<'_>, include_axis: bool) -> bool {
        let low = self.y + self.bounds.min[1];
        let high = self.y + self.bounds.max[1];
        level.wall_segments.iter().any(|wall| {
            let Some((right, left, end)) = wall.frame().and_then(|run| self.span(run)) else {
                return false;
            };
            surfaces.segment_supports_footprint(wall, right, (left, end), (low, high))
        }) || include_axis
            && level.walls.iter().any(|wall| {
                let Some((right, left, end)) = self.span(WallFrame::axis(wall)) else {
                    return false;
                };
                surfaces.wall_supports_footprint(
                    wall,
                    &surfaces.wall_mount_slices(wall),
                    right == (wall.axis() == crate::engine::level::WallAxis::X),
                    [left, end],
                    [low, high],
                )
            })
    }
}

fn rows<'a>(source: &'a serde_json::Value, collection: &str) -> &'a [serde_json::Value] {
    source
        .get(collection)
        .and_then(serde_json::Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Share the session identity rules. An unrelated deletion can shift the
/// entire table, so an old row number alone is never a successor claim.
fn retained(
    source: &serde_json::Value,
    candidate: &serde_json::Value,
    key: &str,
) -> impl Iterator<Item = (usize, usize)> {
    let previous = rows(source, key);
    let current = rows(candidate, key);
    let remap =
        (previous != current).then(|| super::super::identity::successors(previous, current, None));
    (0..current.len()).filter_map(move |index| {
        let prior = remap
            .as_ref()
            .map_or(Some(index), |slots| slots.get(index).copied().flatten())?;
        Some((prior, index))
    })
}

fn geometry_changed(source: &serde_json::Value, candidate: &serde_json::Value) -> bool {
    let changed = |collection: &str, fields: &[&str]| {
        let old = rows(source, collection);
        let new = rows(candidate, collection);
        old.len() != new.len()
            || old
                .iter()
                .zip(new)
                .any(|(a, b)| fields.iter().any(|key| a.get(*key) != b.get(*key)))
    };
    changed(
        "wall_segments",
        &["start", "end", "y", "thickness", "height"],
    ) || changed(
        "rooms",
        &["x", "z", "floor_y", "width", "depth", "height", "ceiling"],
    )
}

impl Measurements {
    pub(in crate::editor::document) fn preserve(
        &self,
        document: &Document,
        candidate: &serde_json::Value,
        after: &LevelDef,
    ) -> Result<(), String> {
        let before = document.level();
        if before.wall_segments.is_empty() || !geometry_changed(document.raw(), candidate) {
            return Ok(());
        }
        let old = LevelSurfaces::new(before);
        let new = LevelSurfaces::new(after);
        let fittings = retained(document.raw(), candidate, "props").filter_map(|(prior, index)| {
            let prop = before.props.get(prior)?;
            (prop.model == WALL_SWITCH || prop.electrical_panel.is_some()).then_some((
                ObjectId::Prop(prior),
                ObjectId::Prop(index),
                prop.id.as_deref().unwrap_or(&prop.model),
            ))
        });
        let lights =
            retained(document.raw(), candidate, "ceiling_lights").filter_map(|(prior, index)| {
                let light = before.ceiling_lights.get(prior)?;
                (light.mount == LightMount::Wall).then_some((
                    ObjectId::Light(prior),
                    ObjectId::Light(index),
                    light.id.as_deref().unwrap_or(&light.fixture),
                ))
            });
        for (prior, target, name) in fittings.chain(lights) {
            if let Some(initial) = Back::read(before, &old, prior, self)
                && initial.supported(before, &old, false)
                && let Some(mount) = Back::read(after, &new, target, self)
                && !mount.supported(after, &new, true)
            {
                return Err(format!(
                    "This edit would detach {name}. Keep the full mounting back supported or move the fitting first."
                ));
            }
        }
        Ok(())
    }
}
