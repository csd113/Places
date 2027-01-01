//! Static balanced AABB tree over authored triggers. Swept actor bounds admit
//! candidates, plus previously occupied boxes so disappearing actors are found.
//! Buffers are reserved at load. Empty-space queries traverse the
//! tree instead of every volume; arbitrary large boxes need no global fallback.

use std::collections::{HashMap, HashSet};

use glam::Vec3;

use super::{MAX_TRIGGER_ITEMS, MAX_TRIGGER_PATH_POINTS, TriggerItem};
use crate::engine::entities::components::{ComponentTable, Transform, TriggerVolume};
use crate::engine::entities::id::{EntityHandle, EntityNames};
use crate::engine::level::TriggerFilterDef;

const ITEM_MASK_WORDS: usize = MAX_TRIGGER_ITEMS.div_ceil(64);

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct TriggerQueryStats {
    pub volumes_sampled: usize,
    pub item_sweeps: usize,
    pub entity_sweeps: usize,
    pub spatial_candidates: usize,
    pub broadphase_nodes: usize,
}

#[derive(Clone, Copy, Default)]
pub(in crate::engine::entities) struct Candidate {
    pub player: bool,
    pub items: [u64; ITEM_MASK_WORDS],
    pub entity: Option<usize>,
}

impl Candidate {
    pub fn item_indices(self) -> impl Iterator<Item = usize> {
        self.items
            .into_iter()
            .enumerate()
            .flat_map(|(word_index, mut word)| {
                std::iter::from_fn(move || {
                    if word == 0 {
                        return None;
                    }
                    let bit = usize::try_from(word.trailing_zeros()).ok()?;
                    word &= word.wrapping_sub(1);
                    Some(word_index.saturating_mul(64).saturating_add(bit))
                })
            })
    }
}

struct WatchedEntity {
    id: String,
    previous: Option<(EntityHandle, Vec3)>,
    sample: Option<EntityHandle>,
    path: Vec<Vec3>,
    times: Vec<f64>,
    traced: bool,
    physical: bool,
}

#[derive(Default)]
pub(in crate::engine::entities) struct TriggerIndex {
    tree: Vec<Node>,
    bounds: Vec<Bounds>,
    order: Vec<usize>,
    traversal: Vec<usize>,
    pub handles: Vec<EntityHandle>,
    filters: Vec<TriggerFilterDef>,
    has_any_or_item: bool,
    carryable: HashSet<String>,
    npc_previous: HashMap<EntityHandle, Vec3>,
    pub npcs: Vec<Vec<(EntityHandle, [Vec3; 2])>>,
    pub shared_players: bool,
    pub visitors: Vec<super::Visitor>,
    pub next_visitors: Vec<super::Visitor>,
    watchers: Vec<WatchedEntity>,
    watch_by_id: HashMap<String, usize>,
    watch_for_volume: Vec<Option<usize>>,
    pub candidates: Vec<usize>,
    pub actor_candidates: Vec<Candidate>,
    occupied: Vec<usize>,
    next_occupied: Vec<usize>,
    epoch: u64,
    stamps: Vec<u64>,

    query_slots: Vec<usize>,
    pub stats: TriggerQueryStats,
}

impl TriggerIndex {
    pub fn build(
        volumes: &ComponentTable<TriggerVolume>,
        level: &crate::engine::level::LevelDef,
    ) -> Self {
        let count = volumes.len();
        let mut result = Self {
            handles: Vec::with_capacity(count),
            filters: Vec::with_capacity(count),
            watch_for_volume: Vec::with_capacity(count),
            candidates: Vec::with_capacity(count),
            actor_candidates: vec![Candidate::default(); count],
            occupied: Vec::with_capacity(count),
            next_occupied: Vec::with_capacity(count),
            stamps: vec![0; count],
            bounds: Vec::with_capacity(count),
            order: Vec::with_capacity(count),
            tree: Vec::with_capacity(count.saturating_mul(2)),
            traversal: Vec::with_capacity(count.saturating_mul(2)),
            query_slots: Vec::with_capacity(count),
            ..Self::default()
        };
        for (handle, volume) in volumes.iter() {
            let slot = result.handles.len();
            result.handles.push(handle);
            result.filters.push(volume.filter.clone());
            result.shared_players |= volume.shared_players;
            result.has_any_or_item |= matches!(
                volume.filter,
                TriggerFilterDef::Any
                    | TriggerFilterDef::Carryable
                    | TriggerFilterDef::Item {
                        asset: _,
                        instance: _,
                        held: _
                    }
            );
            let watch = if let TriggerFilterDef::Entity { instance } = &volume.filter {
                let next = result.watchers.len();
                let watch_index =
                    *result
                        .watch_by_id
                        .entry(instance.clone())
                        .or_insert_with(|| {
                            result.watchers.push(WatchedEntity {
                                id: instance.clone(),
                                previous: None,
                                sample: None,
                                path: Vec::new(),
                                times: Vec::new(),
                                traced: false,
                                physical: false,
                            });
                            next
                        });
                Some(watch_index)
            } else {
                None
            };
            result.watch_for_volume.push(watch);
            result.bounds.push(Bounds {
                low: Vec3::new(volume.bounds[0], volume.bottom_y, volume.bounds[2]),
                high: Vec3::new(volume.bounds[1], volume.top_y, volume.bounds[3]),
            });
            result.order.push(slot);
        }
        if result.filters.contains(&TriggerFilterDef::Carryable) {
            result.carryable = level
                .props
                .iter()
                .zip(level.prop_instance_ids())
                .filter(|(prop, _)| {
                    prop.physics
                        .as_ref()
                        .is_some_and(crate::engine::physics::PhysicsDef::allows_player_pickup)
                })
                .map(|(_, id)| id)
                .collect();
        }
        if result.filters.contains(&TriggerFilterDef::Npc) {
            result.npcs.resize_with(count, Vec::new);
        }
        if count > 0 {
            let _ = build_node(
                &mut result.tree,
                &mut result.order,
                &result.bounds,
                0,
                count,
            );
        }
        result
    }

    pub fn needs_item_paths<'a>(&self, instances: impl IntoIterator<Item = &'a str>) -> bool {
        self.has_any_or_item
            || (!self.watch_by_id.is_empty()
                && instances
                    .into_iter()
                    .any(|id| self.watch_by_id.contains_key(id)))
    }

    pub fn forget(&mut self, handle: EntityHandle, id: &str) {
        let _previous = self.npc_previous.remove(&handle);
        if let Some(watch) = self
            .watch_by_id
            .get(id)
            .and_then(|index| self.watchers.get_mut(*index))
        {
            watch.previous = None;
            watch.sample = None;
            watch.traced = false;
            watch.path.clear();
            watch.times.clear();
        }
    }

    pub fn begin(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamps.fill(0);
            self.epoch = 1;
        }
        self.candidates.clear();
        self.next_occupied.clear();
        self.stats = TriggerQueryStats::default();
        for index in 0..self.occupied.len() {
            if let Some(slot) = self.occupied.get(index).copied() {
                self.claim(slot);
            }
        }
        for watch in &mut self.watchers {
            watch.physical = false;
        }
    }

    pub fn player(&mut self, path: &[Vec3]) {
        let Some((low, high)) = path_bounds(path) else {
            return;
        };
        self.gather(low, high);
        for index in 0..self.query_slots.len() {
            let Some(slot) = self.query_slots.get(index).copied() else {
                continue;
            };
            if self
                .filters
                .get(slot)
                .is_some_and(TriggerFilterDef::accepts_player)
            {
                self.claim(slot);
                if let Some(candidate) = self.actor_candidates.get_mut(slot) {
                    candidate.player = true;
                }
            }
        }
    }

    pub fn is_carryable(&self, item: &TriggerItem<'_>) -> bool {
        self.carryable.contains(item.instance)
    }

    pub fn item(&mut self, item: &TriggerItem<'_>, item_index: usize) {
        if let Some(watch) = self
            .watch_by_id
            .get(item.instance)
            .and_then(|index| self.watchers.get_mut(*index))
        {
            watch.physical = true;
        }
        let mut low = item.from.min(item.to);
        let mut high = item.from.max(item.to);
        if let Some(path) = item.path {
            if path.len() > MAX_TRIGGER_PATH_POINTS || path.iter().any(|point| !point.is_finite()) {
                return;
            }
            for point in path {
                low = low.min(*point);
                high = high.max(*point);
            }
        }
        self.gather(
            Vec3::new(
                low.x - item.half_extents.x,
                low.y - item.half_extents.y,
                low.z - item.half_extents.z,
            ),
            Vec3::new(
                high.x + item.half_extents.x,
                high.y + item.half_extents.y,
                high.z + item.half_extents.z,
            ),
        );
        for index in 0..self.query_slots.len() {
            let Some(slot) = self.query_slots.get(index).copied() else {
                continue;
            };
            if self.filters.get(slot).is_some_and(|filter| {
                filter.accepts_item(item)
                    && (*filter != TriggerFilterDef::Carryable || self.is_carryable(item))
            }) {
                self.claim(slot);
                if let Some(word) = self
                    .actor_candidates
                    .get_mut(slot)
                    .and_then(|candidate| candidate.items.get_mut(item_index / 64))
                {
                    *word |= 1_u64 << item_index.checked_rem(64).unwrap_or_default();
                }
            }
        }
    }

    pub fn route_path(&mut self, id: &str, from: Vec3) -> Option<(&mut Vec<Vec3>, &mut Vec<f64>)> {
        let watch = self.watchers.get_mut(*self.watch_by_id.get(id)?)?;
        watch.path.clear();
        watch.path.push(from);
        watch.times.clear();
        watch.times.push(0.0_f64);
        watch.traced = true;
        Some((&mut watch.path, &mut watch.times))
    }

    /// NPCs can spawn and retire between frames. Keep history by generational
    /// handle, and query the same tree as exact-identity actor traces.
    pub fn npcs(
        &mut self,
        actors: impl Iterator<Item = EntityHandle>,
        transforms: &ComponentTable<Transform>,
        seed: bool,
    ) {
        if self.npcs.is_empty() {
            return;
        }
        self.npc_previous
            .retain(|actor, _| transforms.contains(*actor));
        for actor in actors {
            let Some(to) = transforms
                .get(actor)
                .map(|pose| pose.position)
                .filter(|p| p.is_finite())
            else {
                continue;
            };
            let from = self
                .npc_previous
                .insert(actor, to)
                .filter(|_| !seed)
                .unwrap_or(to);
            self.gather(from.min(to), from.max(to));
            for index in 0..self.query_slots.len() {
                let Some(slot) = self.query_slots.get(index).copied() else {
                    continue;
                };
                if self.filters.get(slot) == Some(&TriggerFilterDef::Npc) {
                    self.claim(slot);
                    if let Some(list) = self.npcs.get_mut(slot)
                        && !list.iter().any(|(id, _)| *id == actor)
                    {
                        list.push((actor, [from, to]));
                    }
                }
            }
        }
    }

    pub fn entities(
        &mut self,
        names: &EntityNames,
        transforms: &ComponentTable<Transform>,
        seed: bool,
    ) {
        for watch_index in 0..self.watchers.len() {
            let Some(watch) = self.watchers.get_mut(watch_index) else {
                continue;
            };
            let current = names
                .get(&watch.id)
                .and_then(|actor| transforms.get(actor).map(|pose| (actor, pose.position)));
            let previous = watch.previous;
            watch.previous = current;
            watch.sample = current.map(|(actor, _)| actor);
            let traced = std::mem::take(&mut watch.traced);
            let Some((actor, to)) = current.filter(|_| !watch.physical) else {
                continue;
            };
            let from = previous
                .filter(|(old_actor, _)| *old_actor == actor)
                .map(|(_, position)| position);
            if let Some(start) = from.filter(|_| !seed && traced && watch.path.last() == Some(&to))
            {
                if watch.path.first() != Some(&start) {
                    watch.path.insert(0, start);
                    watch.times.insert(0, 0.0_f64);
                }
                if watch.times.last().is_some_and(|time| *time < 1.0_f64) {
                    watch.path.push(to);
                    watch.times.push(1.0_f64);
                }
            } else {
                watch.path.clear();
                watch.times.clear();
                if let Some(start) = from.filter(|_| !seed) {
                    watch.path.push(start);
                    watch.times.push(0.0_f64);
                }
                watch.path.push(to);
                watch.times.push(1.0_f64);
            }
            let Some((low, high)) = path_bounds(&watch.path) else {
                continue;
            };
            self.gather(low, high);
            for index in 0..self.query_slots.len() {
                let Some(slot) = self.query_slots.get(index).copied() else {
                    continue;
                };
                if self.watch_for_volume.get(slot).copied().flatten() == Some(watch_index) {
                    self.claim(slot);
                    if let Some(candidate) = self.actor_candidates.get_mut(slot) {
                        candidate.entity = Some(watch_index);
                    }
                }
            }
        }
        self.candidates.sort_unstable();
    }

    pub fn entity_sample(&self, watch: usize) -> Option<(EntityHandle, &[Vec3], &[f64])> {
        let entry = self.watchers.get(watch)?;
        Some((entry.sample?, &entry.path, &entry.times))
    }

    pub fn finish_volume(&mut self, slot: usize, inside: bool) {
        self.stats.volumes_sampled = self.stats.volumes_sampled.saturating_add(1);
        if inside {
            self.next_occupied.push(slot);
        }
    }

    pub const fn finish(&mut self) {
        std::mem::swap(&mut self.occupied, &mut self.next_occupied);
    }

    fn claim(&mut self, slot: usize) {
        let Some(stamp) = self.stamps.get_mut(slot) else {
            return;
        };
        if *stamp != self.epoch {
            *stamp = self.epoch;
            self.candidates.push(slot);
            if let Some(actors) = self.npcs.get_mut(slot) {
                actors.clear();
            }
            if let Some(candidate) = self.actor_candidates.get_mut(slot) {
                *candidate = Candidate::default();
            }
        }
    }

    fn gather(&mut self, low: Vec3, high: Vec3) {
        self.query_slots.clear();
        self.traversal.clear();
        if self.tree.is_empty() {
            return;
        }
        self.traversal.push(0);
        let query = Bounds { low, high };
        while let Some(index) = self.traversal.pop() {
            self.stats.broadphase_nodes = self.stats.broadphase_nodes.saturating_add(1);
            let Some(node) = self.tree.get(index) else {
                continue;
            };
            if !node.bounds.overlaps(query) {
                continue;
            }
            if let Some((left, right)) = node.children {
                self.traversal.push(right);
                self.traversal.push(left);
            } else if let Some(order) = self.order.get(node.start..node.end) {
                for &slot in order {
                    if self
                        .bounds
                        .get(slot)
                        .is_some_and(|bounds| bounds.overlaps(query))
                    {
                        self.query_slots.push(slot);
                    }
                }
            }
        }
        self.stats.spatial_candidates = self
            .stats
            .spatial_candidates
            .saturating_add(self.query_slots.len());
    }
}

fn path_bounds(path: &[Vec3]) -> Option<(Vec3, Vec3)> {
    let (&first, rest) = path.split_first()?;
    if !first.is_finite() {
        return None;
    }
    rest.iter().try_fold((first, first), |(low, high), &point| {
        point.is_finite().then(|| (low.min(point), high.max(point)))
    })
}

#[derive(Clone, Copy)]
struct Bounds {
    low: Vec3,
    high: Vec3,
}

impl Bounds {
    fn overlaps(self, other: Self) -> bool {
        self.low.cmple(other.high).all() && self.high.cmpge(other.low).all()
    }

    const fn center_axis(self, axis: usize) -> f32 {
        match axis {
            0 => f32::midpoint(self.low.x, self.high.x),
            1 => f32::midpoint(self.low.y, self.high.y),
            _ => f32::midpoint(self.low.z, self.high.z),
        }
    }
}

struct Node {
    bounds: Bounds,
    children: Option<(usize, usize)>,
    start: usize,
    end: usize,
}

fn build_node(
    nodes: &mut Vec<Node>,
    order: &mut [usize],
    bounds: &[Bounds],
    start: usize,
    end: usize,
) -> usize {
    let mut combined = Bounds {
        low: Vec3::splat(f32::INFINITY),
        high: Vec3::splat(f32::NEG_INFINITY),
    };
    if let Some(entries) = order.get(start..end) {
        for &slot in entries {
            if let Some(bound) = bounds.get(slot) {
                combined.low = combined.low.min(bound.low);
                combined.high = combined.high.max(bound.high);
            }
        }
    }
    let index = nodes.len();
    nodes.push(Node {
        bounds: combined,
        children: None,
        start,
        end,
    });
    if end.saturating_sub(start) > 8 {
        let span_x = combined.high.x - combined.low.x;
        let span_y = combined.high.y - combined.low.y;
        let span_z = combined.high.z - combined.low.z;
        let axis = if span_x >= span_z && span_x >= span_y {
            0
        } else if span_y >= span_z {
            1
        } else {
            2
        };
        if let Some(entries) = order.get_mut(start..end) {
            entries.sort_unstable_by(|a, b| {
                let left = bounds.get(*a).map_or(0.0, |bound| bound.center_axis(axis));
                let right = bounds.get(*b).map_or(0.0, |bound| bound.center_axis(axis));
                left.total_cmp(&right).then_with(|| a.cmp(b))
            });
        }
        let middle = start.saturating_add(end.saturating_sub(start) / 2);
        let left = build_node(nodes, order, bounds, start, middle);
        let right = build_node(nodes, order, bounds, middle, end);
        if let Some(node) = nodes.get_mut(index) {
            node.children = Some((left, right));
        }
    }
    index
}
