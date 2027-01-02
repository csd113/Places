//! One previous editor build supplies immutable batches; no second geometry cache.
use crate::engine::level::{LevelDef, LevelSurfaces};
use serde_json::{Value, json};
use std::collections::HashMap;

use super::level_build::LevelBuild;
use super::props::PropMeshBatch;

/// The worker owns the normalized scene and file identities. It can offer an
/// earlier build, but only the builder decides which products still match.
pub struct PreviewRequest<'a> {
    pub source: &'a Value,
    pub materials: &'a Value,
    pub inputs: &'a str,
    pub previous: Option<(&'a LevelBuild, &'a PreviewDependencies)>,
}

#[derive(Default)]
pub struct PreviewDependencies {
    keys: ProductKeys,
    complete_props: bool,
    batches: Vec<String>,
    pub reused_batches: usize,
    pub reused_mesh: bool,
    pub reused_props: bool,
}

impl PreviewDependencies {
    pub const fn batch_count(&self) -> usize {
        self.batches.len()
    }

    /// The editor supplies the same owned-tree charge as for its history.
    pub fn reuse_key_bytes(&self, charge: impl Fn(&Value) -> usize) -> usize {
        let keys = &self.keys;
        let bytes = keys
            .inputs
            .capacity()
            .saturating_add(keys.grid.capacity())
            .saturating_add(charge(&keys.materials))
            .saturating_add(charge(&keys.architecture))
            .saturating_add(charge(&keys.props))
            .saturating_add(
                keys.lanes
                    .capacity()
                    .saturating_mul(size_of::<(usize, crate::engine::escalator::Lane)>()),
            )
            .saturating_add(self.batches.capacity().saturating_mul(size_of::<String>()));
        self.batches
            .iter()
            .fold(bytes, |total, key| total.saturating_add(key.capacity()))
    }
}

#[derive(Default)]
struct ProductKeys {
    inputs: String,
    materials: Value,
    grid: String,
    architecture: Value,
    lanes: Vec<(usize, crate::engine::escalator::Lane)>,
    props: Value,
}

impl ProductKeys {
    fn new(level: &LevelDef, request: &PreviewRequest<'_>) -> Self {
        let surfaces = LevelSurfaces::new(level);
        let floors: Vec<_> = level
            .props
            .iter()
            .map(|prop| surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0).to_bits())
            .collect();
        let rooms: Vec<_> = level
            .room_iter()
            .map(|room| {
                (
                    room.x,
                    room.z,
                    room.width,
                    room.depth,
                    room.floor_y,
                    room.height,
                    &room.ceiling,
                )
            })
            .collect();
        let props = json!({
            "props": request.source.get("props"),
            "templates": level.spawn_templates,
            "fixtures": request.source.get("ceiling_lights"),
            "rooms": rooms,
            "floors": floors,
            "magazine_pickups": level.props.iter().any(|prop| crate::engine::rules::pistol::is_pickup(level,prop)),
        });
        let mut architecture = request.source.clone();
        if let Some(fields) = architecture.as_object_mut() {
            drop(fields.remove("props"));
        }
        Self {
            inputs: request.inputs.to_owned(),
            materials: request.materials.clone(),
            grid: format!("{:?}", super::spatial_cell_grid(level)),
            architecture,
            // Use the same placed lanes as the slab emitter, including both
            // landings. Moving an unrelated model leaves the floor intact.
            lanes: crate::engine::escalator::support_lanes(level, &surfaces),
            props,
        }
    }
}

#[derive(Default)]
pub(super) struct PreviewReuse<'a> {
    keys: ProductKeys,
    previous: Option<(&'a LevelBuild, &'a PreviewDependencies)>,
    pub inspect: Option<&'a [PropMeshBatch]>,
    pub mesh: Option<&'a LevelBuild>,
}

impl<'a> PreviewReuse<'a> {
    pub fn select(level: &LevelDef, request: &PreviewRequest<'a>) -> Self {
        let keys = ProductKeys::new(level, request);
        let previous = request
            .previous
            .filter(|(_, old)| old.keys.inputs == keys.inputs);
        let complete = previous.filter(|(_, old)| {
            old.complete_props && old.keys.materials == keys.materials && old.keys.grid == keys.grid
        });
        // A panel's fitted stock depends on wall slices, storeys and hull
        // clearance. Replan after a support change. Ordinary batches still
        // participate in per-batch reuse, including the cabinet itself.
        let panels = crate::engine::electrical_panel::present(level);
        let inspect = complete
            .filter(|(_, old)| {
                old.keys.props == keys.props
                    && (!panels || old.keys.architecture == keys.architecture)
            })
            .map(|(build, _)| build.batches.as_slice());
        let mesh = complete
            .filter(|(_, old)| {
                old.keys.architecture == keys.architecture && old.keys.lanes == keys.lanes
            })
            .map(|(build, _)| build);
        Self {
            keys,
            previous,
            inspect,
            mesh,
        }
    }

    pub fn prop_reuse(&self) -> PropReuse<'a> {
        PropReuse::new(
            self.previous
                .map(|(build, old)| (old.batches.as_slice(), build.batches.as_slice())),
        )
    }
}

pub(super) struct PropReuse<'a> {
    previous: HashMap<&'a str, &'a PropMeshBatch>,
    pub next: Vec<String>,
    pub reused: usize,
}

impl<'a> PropReuse<'a> {
    pub(super) fn new(previous: Option<(&'a [String], &'a [PropMeshBatch])>) -> Self {
        Self {
            previous: previous
                .into_iter()
                .flat_map(|(keys, batches)| keys.iter().zip(batches))
                .filter(|(key, _)| !key.is_empty())
                .map(|(key, batch)| (key.as_str(), batch))
                .collect(),
            next: Vec::new(),
            reused: 0,
        }
    }

    pub fn batch(&mut self, key: String) -> Option<PropMeshBatch> {
        let previous = self.previous.get(key.as_str()).copied();
        self.next.push(key);
        if previous.is_some() {
            self.reused = self.reused.saturating_add(1);
        }
        previous.cloned()
    }
}

pub(super) fn finish_dependencies(
    reuse: PreviewReuse<'_>,
    props: PropReuse<'_>,
    reused_mesh: bool,
    complete_props: bool,
) -> PreviewDependencies {
    PreviewDependencies {
        keys: reuse.keys,
        complete_props,
        reused_props: reuse.inspect.is_some(),
        batches: if reuse.inspect.is_some() {
            reuse
                .previous
                .map_or_else(Vec::new, |(_, old)| old.batches.clone())
        } else {
            props.next
        },
        reused_batches: props.reused,
        reused_mesh,
    }
}
