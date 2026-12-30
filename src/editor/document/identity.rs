//! Session identities never become source fields. A key is scoped to its owner,
//! so identical opening or route-step indices under different parents are distinct.
use super::ObjectId;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

/// New documents, member changes and every edit (including undo) consume a
/// different stamp. A reopened project can never satisfy an old popover.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct EditRevision(u64);

impl EditRevision {
    pub(super) fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    pub(in crate::editor) const fn sequence(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::editor) struct ObjectHandle(u64);

impl ObjectHandle {
    fn fresh() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    pub(in crate::editor) const fn serial(self) -> u64 {
        self.0
    }
}

type Collection = (Option<ObjectHandle>, &'static str);

#[derive(Default)]
pub(super) struct IdentityMap {
    rows: BTreeMap<Collection, Vec<ObjectHandle>>,
    pub(super) selected: Option<ObjectId>,
}

// Only authored objects are indexed. Unknown extension data, meshes, packed
// samples and arbitrary JSON arrays are deliberately opaque.
const ROOT: &[&str] = &[
    "rooms",
    "walls",
    "wall_segments",
    "columns",
    "pillars",
    "arc_walls",
    "decals",
    "props",
    "ramps",
    "floor_regions",
    "ceiling_lights",
    "sound_emitters",
    "doors",
    "volumes",
    "fog_regions",
    "ground_fog",
    "spawn_points",
    "spawn",
    "arrivals",
    "elevators",
    "tunnels",
    "void_walls",
    "stairs",
    "guardrails",
    "water",
    "acoustic_materials",
    "sky",
    "weather",
    "weather_alternate",
    "weather_cycle",
    "effects",
    "animated_emissions",
    "ladders",
    "timers",
    "sequences",
    "global_illuminators",
    "routes",
    "logic_nodes",
    "bindings",
    "floor_patches",
    "geometry_intent",
    "half_walls",
    "archways",
    "thresholds",
    "baseboards",
    "spawn_templates",
    "spawn_groups",
    "encounter",
];

fn children(key: &str) -> &'static [&'static str] {
    match key {
        "rooms" => &["tunnels"],
        "walls" | "wall_segments" => &["openings", "start", "end"],
        "guardrails" => &["path"],
        "routes" | "sequences" => &["steps", "points"],
        "tunnels" => &["start", "end"],
        "elevators" => &["stops"],
        "bindings" => &["actions", "conditions"],
        "props" => &["lights", "sockets", "bindings", "feltling", "tall_guest"],
        "feltling" => &["routes"],
        "tall_guest" => &["patrol", "passages"],
        "volumes" | "doors" | "ceiling_lights" | "timers" | "logic_nodes" | "effects"
        | "sound_emitters" => &["bindings"],
        _ => &[],
    }
}

fn records<'a>(raw: &'a Value, key: &str) -> &'a [Value] {
    match raw.get(key) {
        Some(value @ Value::Array(_)) if matches!(key, "start" | "end") => {
            std::slice::from_ref(value)
        }
        Some(Value::Array(values)) => values,
        Some(value @ Value::Object(_)) => std::slice::from_ref(value),
        _ => &[],
    }
}

fn authored_id(value: &Value) -> Option<&str> {
    value
        .get("id")
        .or_else(|| value.get("editor_instance_id"))?
        .as_str()
}

/// An ambiguous duplicate has no automatic successor after structural edits.
/// Exact equality is safe for unique anonymous records, including moves.
/// An in-place edit may retain the same slot only if it is still unclaimed.
pub(super) fn successors(
    before: &[Value],
    after: &[Value],
    renamed: Option<usize>,
) -> Vec<Option<usize>> {
    if before == after {
        return (0..before.len()).map(Some).collect();
    }
    let mut by_id = HashMap::new();
    let mut by_value = HashMap::new();
    for (index, record) in before.iter().enumerate() {
        if let Some(id) = authored_id(record) {
            let _candidate = by_id
                .entry(id)
                .and_modify(|slot| *slot = None)
                .or_insert(Some(index));
        }
        let _entry = by_value
            .entry(record)
            .and_modify(|slot| *slot = None)
            .or_insert(Some(index));
    }
    let mut claims = vec![0_u8; before.len()];
    let mut mapped: Vec<_> = after
        .iter()
        .map(|record| {
            let previous = authored_id(record)
                .and_then(|id| by_id.get(id).copied().flatten())
                .or_else(|| by_value.get(record).copied().flatten())?;
            let count = claims.get_mut(previous)?;
            *count = count.saturating_add(1);
            Some(previous)
        })
        .collect();
    for (index, slot) in mapped.iter_mut().enumerate() {
        // A duplicate inserted before the old record must not steal its handle.
        if slot.is_some_and(|prior| claims.get(prior) != Some(&1)) {
            *slot = None;
        }
        if before.len() == after.len()
            && slot.is_none()
            && claims.get(index) != Some(&1)
            && let Some((old, new)) = before.get(index).zip(after.get(index))
            && (renamed == Some(index)
                || authored_id(old).is_none()
                || authored_id(old) == authored_id(new))
        {
            *slot = Some(index);
        }
    }
    mapped
}

impl IdentityMap {
    pub(super) fn open(raw: &Value) -> Self {
        Self::default().remap(&Value::Null, raw, &[], None)
    }

    pub(super) fn remap(
        &self,
        before: &Value,
        after: &Value,
        objects: &[super::ObjectInfo],
        renamed: Option<ObjectId>,
    ) -> Self {
        let mut next = Self::default();
        for key in ROOT {
            let slot = renamed
                .map(ObjectId::collection)
                .filter(|(name, _)| name == key)
                .map(|(_, index)| index);
            self.remap_collection(&mut next, (None, key), before, after, slot);
        }
        next.selected = self
            .selected
            .and_then(|id| self.object(id))
            .and_then(|handle| {
                objects
                    .iter()
                    .find(|record| next.object(record.id) == Some(handle))
                    .map(|record| record.id)
            });
        next
    }

    fn remap_collection(
        &self,
        next: &mut Self,
        key: Collection,
        before: &Value,
        after: &Value,
        renamed: Option<usize>,
    ) {
        let previous = records(before, key.1);
        let current = records(after, key.1);
        if current.is_empty() {
            return;
        }
        let old = self.rows.get(&key);
        let mut handles = Vec::with_capacity(current.len());
        for (value, index) in current.iter().zip(successors(previous, current, renamed)) {
            let handle = index
                .and_then(|i| old?.get(i).copied())
                .unwrap_or_else(ObjectHandle::fresh);
            handles.push(handle);
            let prior = index.and_then(|i| previous.get(i)).unwrap_or(&Value::Null);
            for child in children(key.1) {
                self.remap_collection(next, (Some(handle), child), prior, value, None);
            }
        }
        drop(next.rows.insert(key, handles));
    }

    /// Endpoint conversion is a change of representation for a single wall.
    /// Its fresh endpoint handles remain scoped to the original wall handle.
    pub(super) fn inherit_wall(&mut self, index: usize, previous: ObjectHandle) {
        let Some(slot) = self
            .rows
            .get_mut(&(None, "wall_segments"))
            .and_then(|rows| rows.get_mut(index))
        else {
            return;
        };
        let generated = std::mem::replace(slot, previous);
        for key in ["start", "end"] {
            if let Some(points) = self.rows.remove(&(Some(generated), key)) {
                drop(self.rows.insert((Some(previous), key), points));
            }
        }
    }

    pub(super) fn object(&self, id: ObjectId) -> Option<ObjectHandle> {
        let (name, index) = id.collection();
        self.get(None, name, index)
    }

    pub(super) fn get(
        &self,
        parent: Option<ObjectHandle>,
        name: &'static str,
        index: usize,
    ) -> Option<ObjectHandle> {
        self.rows.get(&(parent, name))?.get(index).copied()
    }

    pub(super) fn heap_charge(&self) -> usize {
        self.rows.values().fold(0_usize, |sum, row| {
            sum.saturating_add(std::mem::size_of::<(Collection, Vec<ObjectHandle>)>())
                .saturating_add(
                    row.capacity()
                        .saturating_mul(std::mem::size_of::<ObjectHandle>()),
                )
        })
    }
}
