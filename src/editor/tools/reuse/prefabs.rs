//! Map-local prefab sources and explicit three-way instance updates.
use super::{Document, ObjectId, array, number, objects, room_indices};
use crate::editor::document::{references, room_resize, wall_edit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const COLLECTIONS: [&str; 8] = [
    "rooms",
    "walls",
    "wall_segments",
    "columns",
    "pillars",
    "props",
    "doors",
    "ceiling_lights",
];
const META: &str = "editor_reuse";
const MEMBER: &str = "editor_prefab";
const SOURCE: &str = "editor_prefab_source";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Item {
    collection: String,
    key: String,
    record: Value,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Source {
    items: Vec<Item>,
    origin: [f32; 2],
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Instance {
    source: String,
    destination: [f32; 2],
    baseline: Vec<Item>,
}

pub(super) fn names(raw: &Value) -> Vec<String> {
    raw.pointer("/editor_reuse/prefabs")
        .and_then(Value::as_object)
        .map_or_else(Vec::new, |m| m.keys().cloned().collect())
}
fn meta(raw: &mut Value) -> Result<&mut serde_json::Map<String, Value>, String> {
    raw.as_object_mut()
        .ok_or("Invalid scene")?
        .entry(META)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "Invalid editor reuse metadata".into())
}
fn table<'a>(
    raw: &'a mut Value,
    name: &str,
) -> Result<&'a mut serde_json::Map<String, Value>, String> {
    meta(raw)?
        .entry(name)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "Invalid reusable source table".into())
}
fn next(raw: &mut Value) -> Result<u64, String> {
    let previous = meta(raw)?
        .get("sequence")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let n = previous
        .checked_add(1)
        .ok_or("Prefab identity budget exhausted")?;
    drop(meta(raw)?.insert("sequence".into(), json!(n)));
    Ok(n)
}
fn clean(mut value: Value) -> Value {
    if let Some(m) = value.as_object_mut() {
        drop(m.remove(MEMBER));
        drop(m.remove(SOURCE));
        drop(m.remove("editor_variation"));
        drop(m.remove("editor_surface_detail"));
        drop(m.remove("editor_surface_details"));
        drop(m.remove("editor_instance_id"));
        drop(m.remove("editor_locked"));
        drop(m.remove("editor_flicker"));
    }
    value
}
fn source(raw: &Value, name: &str) -> Result<Source, String> {
    let value = raw.pointer("/editor_reuse/prefabs").and_then(|v|v.get(name))
        .ok_or("Prefab source is missing. Existing geometry is preserved; restore the source or detach this instance.")?;
    let s: Source =
        serde_json::from_value(value.clone()).map_err(|e| format!("Invalid prefab source: {e}"))?;
    if s.items.is_empty() || s.items.len() > 512 || !s.origin.iter().all(|n| n.is_finite()) {
        return Err("Prefab source needs 1..512 members and a finite origin".into());
    }
    let mut keys = BTreeSet::new();
    for item in &s.items {
        if !COLLECTIONS.contains(&item.collection.as_str())
            || !keys.insert(&item.key)
            || !item.record.is_object()
        {
            return Err("Invalid or duplicate prefab member identity".into());
        }
    }
    if s.items.iter().filter(|i| i.collection == "rooms").count() != 1 {
        return Err("A prefab must have exactly one room carrier".into());
    }
    drop(check_targets(&s.items)?);
    Ok(s)
}
fn safe_room(doc: &Document, index: usize) -> Result<(), String> {
    let room = doc
        .level()
        .rooms
        .get(index)
        .ok_or("Select an existing room")?;
    room_resize::check_destination(doc.level(), index, room)?;
    super::members::check_structures(doc.level(), room)?;
    if let Some(feature) = super::members::unsupported(doc.level(), room) {
        return Err(format!(
            "Move {feature} outside this room before capture. Room prefabs include walls, openings, trim, columns, pillars, fixed props, doors and lights."
        ));
    }
    Ok(())
}

pub(super) fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || name.len() > 48
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err("Source name: 1..48 letters, digits, underscores or dashes".into());
    }
    Ok(())
}

pub(super) fn capture(
    doc: &Document,
    index: usize,
    name: &str,
) -> Result<(Value, String, Option<ObjectId>), String> {
    validate_name(name)?;
    safe_room(doc, index)?;
    if names(doc.raw()).len() >= 32 && !names(doc.raw()).iter().any(|n| n == name) {
        return Err("This map already has 32 reusable room sources".into());
    }
    let room = doc.level().rooms.get(index).ok_or("Missing room")?;
    let mut raw = doc.raw().clone();
    let ids = [
        doc.level().prop_instance_ids(),
        doc.level().door_instance_ids(),
        doc.level().light_instance_ids(),
    ];
    let items = capture_items(doc, index, name, &mut raw, &ids)?;
    if items.len() > 512 {
        return Err("Prefab member limit is 512".into());
    }
    let mut identities = BTreeSet::new();
    if items.iter().any(|item| !identities.insert(&item.key)) {
        return Err("Two members share a prefab identity. Separate the duplicated member before recapturing the source.".into());
    }
    // Circuit ownership cannot reach across the room capture boundary.
    let captured = check_targets(&items)?;
    for item in &items {
        for group in ["switch_group", "light_switch"]
            .into_iter()
            .filter_map(|field| item.record.get(field).and_then(Value::as_str))
        {
            for (key, field) in [
                ("ceiling_lights", "switch_group"),
                ("props", "switch_group"),
                ("props", "light_switch"),
            ] {
                if array(&raw, key).iter().any(|v| {
                    v.get(field).and_then(Value::as_str) == Some(group)
                        && !v
                            .get("id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| captured.contains(id))
                }) {
                    return Err("Circuit crosses this room boundary. Keep its switch and all members in the captured room.".into());
                }
            }
        }
    }
    let count = items.len();
    let s = Source {
        items,
        origin: [room.x, room.z],
    };
    drop(table(&mut raw, "prefabs")?.insert(
        name.into(),
        serde_json::to_value(s).map_err(|e| e.to_string())?,
    ));
    Ok((
        raw,
        format!(
            "Capture {name}: {count} members. Existing linked instances update only when requested."
        ),
        None,
    ))
}
fn capture_items(
    doc: &Document,
    index: usize,
    name: &str,
    raw: &mut Value,
    ids: &[Vec<String>; 3],
) -> Result<Vec<Item>, String> {
    let room = doc.level().rooms.get(index).ok_or("Missing room")?;
    let mut items = Vec::new();
    for key in COLLECTIONS {
        let indices = if key == "rooms" {
            vec![index]
        } else {
            room_indices(doc, index, key)?
        };
        for i in indices {
            let original = array(doc.raw(), key).get(i).ok_or("Member disappeared")?;
            if original.get("editor_locked").and_then(Value::as_bool) == Some(true) {
                return Err(format!(
                    "Unlock {key} member {} before capture",
                    i.saturating_add(1)
                ));
            }
            if key == "props" {
                let prop = doc.level().props.get(i).ok_or("Missing prop")?;
                if prop.physics.is_some()
                    || prop.float.is_some()
                    || prop.span.is_some()
                    || prop.components.iter().any(|c| {
                        !matches!(
                            c,
                            crate::engine::level::ComponentDef::Interactable {
                                prompt: _,
                                reach: _,
                                enabled: _,
                                label: _
                            }
                        )
                    })
                    || prop.animated_door.is_some()
                    || prop.escalator.is_some()
                    || prop.electrical_panel.is_some()
                    || prop.tall_guest.is_some()
                    || prop.feltling.is_some()
                    || prop.horde_reward.is_some()
                {
                    return Err(format!(
                        "Move {} out of the room before capture. Prefabs support fixed scenery and ordinary circuit switches.",
                        prop.model
                    ));
                }
            }
            if original
                .pointer("/editor_flicker/settings/enabled")
                .and_then(Value::as_bool)
                == Some(true)
            {
                return Err("A captured member owns scripted behavior/flicker. Disable its generated flicker and remove script bindings before capture; embedded script identities cannot be safely cloned.".into());
            }
            let old_key = original
                .get(SOURCE)
                .and_then(|s| s.get("key"))
                .and_then(Value::as_str);
            let member_key = if let Some(k) = old_key {
                k.to_owned()
            } else {
                format!("m{}", next(raw)?)
            };
            let record = objects::array_mut(raw, key)?
                .get_mut(i)
                .ok_or("Member disappeared")?
                .as_object_mut()
                .ok_or("Invalid member")?;
            drop(record.insert(SOURCE.into(), json!({"source":name,"key":member_key})));
            let identities = match key {
                "props" => ids.first(),
                "doors" => ids.get(1),
                "ceiling_lights" => ids.get(2),
                _ => None,
            };
            if let Some(id) = identities.and_then(|a| a.get(i)) {
                drop(record.insert("id".into(), json!(id)));
            }
            let mut copy = record.clone();
            if matches!(key, "props" | "doors") {
                super::members::localize(&mut copy, doc.level(), room)?;
            }
            if key == "walls" {
                crate::editor::document::zombie_horde::clear_copied_designations(&mut copy);
            }
            items.push(Item {
                collection: key.into(),
                key: member_key,
                record: clean(Value::Object(copy)),
            });
        }
    }
    Ok(items)
}

fn check_targets(items: &[Item]) -> Result<BTreeSet<&str>, String> {
    let mut captured = BTreeSet::new();
    for item in items.iter().filter(|item| {
        matches!(
            item.collection.as_str(),
            "props" | "doors" | "ceiling_lights"
        )
    }) {
        let id = item
            .record
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .ok_or("Missing prefab member ID. Recapture its source room first.")?;
        if !captured.insert(id) {
            return Err(format!(
                "Duplicate prefab target '{id}'. Give each member a unique ID."
            ));
        }
    }
    for item in items {
        check_references(item, &captured)?;
    }
    Ok(captured)
}

fn check_references(item: &Item, captured: &BTreeSet<&str>) -> Result<(), String> {
    use crate::engine::level::{ActionDef, EventBindingDef};
    if !matches!(
        item.collection.as_str(),
        "props" | "doors" | "ceiling_lights"
    ) {
        return Ok(());
    }
    let check = |target: &str| {
        if captured.contains(target.trim()) {
            Ok(())
        } else {
            Err(format!(
                "Binding target '{target}' is outside the captured room. Include it or unlink the binding first."
            ))
        }
    };
    for row in array(&item.record, "bindings") {
        let binding = EventBindingDef::deserialize(row).map_err(|error| error.to_string())?;
        for condition in &binding.when {
            check(condition.target())?;
        }
        for action in &binding.actions {
            if let Some(target) = action.target() {
                check(target)?;
            }
            if matches!(
                action,
                ActionDef::RunScript {
                    script: _,
                    handler: _
                } | ActionDef::ShowConversation {
                    actors: _,
                    title: _,
                    line: _
                } | ActionDef::AiTask {
                    target: _,
                    key: _,
                    request: _
                } | ActionDef::AiSenses {
                    target: _,
                    rules: _
                } | ActionDef::Navigate {
                    target: _,
                    position: _,
                    speed_mps: _
                } | ActionDef::MoveObject {
                    target: _,
                    x: _,
                    y: _,
                    z: _,
                    speed: _
                } | ActionDef::SpawnEntity {
                    template: _,
                    point: _,
                    name: _,
                    group: _
                } | ActionDef::DespawnEntity { target: _ }
                    | ActionDef::SetActive {
                        targets: _,
                        active: _
                    }
                    | ActionDef::ResetScope { targets: _ }
                    | ActionDef::ActorRoute {
                        target: _,
                        control: _
                    }
                    | ActionDef::StartSequence {
                        target: _,
                        sequence: _
                    }
            ) {
                return Err(format!(
                    "The '{}' action depends on map-specific positions, actors, scripts or sequences. Unlink it before room capture.",
                    action.kind()
                ));
            }
        }
    }
    Ok(())
}
fn shift(item: &mut Item, dx: f32, dz: f32) -> Result<(), String> {
    let m = item.record.as_object_mut().ok_or("Invalid prefab record")?;
    if item.collection == "wall_segments" {
        return wall_edit::segment::translate(m, [dx, 0.0, dz]);
    }
    for (key, delta) in [("x", dx), ("z", dz)] {
        if delta != 0.0 {
            let value = m.get(key).and_then(Value::as_f64).unwrap_or_default();
            drop(m.insert(key.into(), Value::from(value + f64::from(delta))));
        }
    }
    if item.collection == "rooms"
        && let Some(origin) = m
            .get_mut("ceiling_tile_origin")
            .and_then(Value::as_array_mut)
    {
        for (value, distance) in origin.iter_mut().zip([dx, dz]) {
            if distance != 0.0 {
                *value = Value::from(
                    value.as_f64().ok_or("Invalid ceiling tile origin")? + f64::from(distance),
                );
            }
        }
    }
    Ok(())
}
fn instantiated(
    s: &Source,
    id: &str,
    destination: [f32; 2],
    linked: bool,
) -> Result<Vec<Item>, String> {
    let map: BTreeMap<_, _> = s
        .items
        .iter()
        .filter(|item| {
            matches!(
                item.collection.as_str(),
                "props" | "doors" | "ceiling_lights"
            )
        })
        .filter_map(|item| {
            Some((
                item.record.get("id")?.as_str()?.to_owned(),
                Some(format!("{id}_{}", item.key)),
            ))
        })
        .collect();
    let mut items = s.items.clone();
    for (index, item) in items.iter_mut().enumerate() {
        if item.collection == "walls" {
            let wall = item.record.as_object_mut().ok_or("Invalid prefab wall")?;
            crate::editor::document::zombie_horde::clear_copied_designations(wall);
        }
        shift(
            item,
            destination[0] - s.origin[0],
            destination[1] - s.origin[1],
        )?;
        references::rebind_prefab(&mut item.record, &item.collection, index, &map)?;
        if matches!(item.collection.as_str(), "props" | "ceiling_lights") {
            for field in ["switch_group", "light_switch"] {
                if let Some(Value::String(group)) = item.record.get_mut(field) {
                    let digest = crate::engine::package::hash::sha256_hex(group.as_bytes());
                    *group = format!("{id}_g{}", digest.chars().take(16).collect::<String>());
                }
            }
        }
        if linked {
            drop(
                item.record
                    .as_object_mut()
                    .ok_or("Invalid member")?
                    .insert(MEMBER.into(), json!({"instance":id,"key":item.key})),
            );
        }
    }
    Ok(items)
}
fn disjoint(doc: &Document, items: &[Item], index: usize) -> Result<(), String> {
    let room = items
        .iter()
        .find(|i| i.collection == "rooms")
        .ok_or("Prefab has no room")?;
    let carrier =
        crate::engine::level::RoomDef::deserialize(&room.record).map_err(|e| e.to_string())?;
    room_resize::check_destination(doc.level(), index, &carrier)?;
    super::members::check_structures(doc.level(), &carrier)?;
    // Floor-relative actors will use the first room in level order. An
    // earlier floor at the destination would reinterpret their local Y.
    for item in items {
        let relative = matches!(item.collection.as_str(), "props" | "doors")
            || matches!(
                item.collection.as_str(),
                "columns" | "pillars" | "ceiling_lights"
            ) && item.record.get("y").is_none_or(Value::is_null);
        if relative {
            let x = number(&item.record, "x", 0.0);
            let z = number(&item.record, "z", 0.0);
            if doc.level().rooms.iter().take(index).any(|other| {
                other.contains(x, z) && (other.floor_y - carrier.floor_y).abs() > 0.001
            }) {
                return Err(format!(
                    "{} would attach to a different storey at ({x:.2}, {z:.2}). Choose a clear footprint.",
                    item.collection
                ));
            }
        }
    }
    Ok(())
}
pub(super) fn stamp(
    doc: &Document,
    name: &str,
    destination: [f32; 2],
    linked: bool,
) -> Result<(Value, String, Option<ObjectId>), String> {
    let s = source(doc.raw(), name)?;
    let mut raw = doc.raw().clone();
    if linked && table(&mut raw, "instances")?.len() >= 128 {
        return Err("This map already has 128 linked instances".into());
    }
    let id = format!("pf{}", next(&mut raw)?);
    let items = instantiated(&s, &id, destination, linked)?;
    let room_index = array(&raw, "rooms").len();
    disjoint(doc, &items, room_index)?;
    for item in &items {
        objects::array_mut(&mut raw, &item.collection)?.push(item.record.clone());
    }
    if linked {
        drop(
            table(&mut raw, "instances")?.insert(
                id,
                serde_json::to_value(Instance {
                    source: name.into(),
                    destination,
                    baseline: items.clone(),
                })
                .map_err(|e| e.to_string())?,
            ),
        );
    }
    Ok((
        raw,
        format!(
            "Stamp {name}: {} members, {}. Select its room to reuse or update.",
            items.len(),
            if linked { "linked" } else { "independent" }
        ),
        Some(ObjectId::Room(room_index)),
    ))
}
pub(super) fn instance_id(doc: &Document, selected: ObjectId) -> Option<&str> {
    let (key, i) = selected.collection();
    array(doc.raw(), key)
        .get(i)
        .and_then(|v| v.pointer("/editor_prefab/instance"))
        .and_then(Value::as_str)
}

fn selected_instance(doc: &Document, selected: ObjectId) -> Result<(String, Instance), String> {
    let id = instance_id(doc, selected)
        .ok_or("Select a linked stamp member. Independent copies have no update link.")?;
    let v = doc
        .raw()
        .pointer("/editor_reuse/instances")
        .and_then(|v| v.get(id))
        .ok_or("Instance link metadata is missing; existing geometry was preserved")?;
    let instance: Instance = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    Ok((id.into(), instance))
}
fn member<'a>(raw: &'a Value, collection: &str, id: &str, key: &str) -> Option<(usize, &'a Value)> {
    array(raw, collection).iter().enumerate().find(|(_, v)| {
        v.pointer("/editor_prefab/instance").and_then(Value::as_str) == Some(id)
            && v.pointer("/editor_prefab/key").and_then(Value::as_str) == Some(key)
    })
}
// Three-way object merge. Arrays are one coherent override (openings/bindings).
// Missing fields, deleted members, and explicit nulls are all meaningful.
fn merge(base: Option<&Value>, current: Option<&Value>, new: Option<&Value>) -> Option<Value> {
    if current == base {
        return new.cloned();
    }
    if let (Some(Value::Object(b)), Some(Value::Object(c)), Some(Value::Object(n))) =
        (base, current, new)
    {
        let keys: BTreeSet<_> = b.keys().chain(c.keys()).chain(n.keys()).collect();
        let mut result = serde_json::Map::new();
        for k in keys {
            if let Some(v) = merge(b.get(k), c.get(k), n.get(k)) {
                drop(result.insert(k.clone(), v));
            }
        }
        Some(Value::Object(result))
    } else {
        current.cloned()
    }
}
fn ensure_unique_members(raw: &Value, id: &str, instance: &Instance) -> Result<(), String> {
    let mut identities = BTreeSet::new();
    for collection in COLLECTIONS {
        for record in array(raw, collection) {
            if record
                .pointer("/editor_prefab/instance")
                .and_then(Value::as_str)
                == Some(id)
            {
                let key = record
                    .pointer("/editor_prefab/key")
                    .and_then(Value::as_str)
                    .ok_or("Linked member has no identity")?;
                if !identities.insert(key) {
                    return Err("Duplicate linked member identities. Detach the instance before updating; geometry was preserved.".into());
                }
                if !instance
                    .baseline
                    .iter()
                    .any(|item| item.key == key && item.collection == collection)
                {
                    return Err("A linked member changed representation locally. Detach the instance before updating so the edited geometry stays intact.".into());
                }
            }
        }
    }
    Ok(())
}
fn ensure_carrier_override(doc: &Document, id: &str, instance: &Instance) -> Result<(), String> {
    let base = instance
        .baseline
        .iter()
        .find(|i| i.collection == "rooms")
        .ok_or("Missing prefab room baseline")?;
    let (_index, current) = member(doc.raw(), "rooms", id, &base.key)
        .ok_or("This instance's carrier was deleted; detach remaining members instead")?;
    let normalized = |v: &Value| -> Result<Value, String> {
        let room: crate::engine::level::RoomDef =
            serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        serde_json::to_value(room).map_err(|e| e.to_string())
    };
    let old = normalized(&base.record)?;
    let now = normalized(current)?;
    if [
        "x", "z", "width", "depth", "height", "floor_y", "ceiling", "tunnels",
    ]
    .iter()
    .any(|k| old.get(*k) != now.get(*k))
    {
        return Err("This linked room has a carrier geometry override. Restore its room geometry or detach before updating; surface and furnishing overrides remain supported.".into());
    }
    Ok(())
}

fn removed_target(doc: &Document, collection: &str, instance: &str, key: &str) -> Option<String> {
    let (index, _) = member(doc.raw(), collection, instance, key)?;
    doc.reference_identity(match collection {
        "props" => ObjectId::Prop(index),
        "doors" => ObjectId::Door(index),
        "ceiling_lights" => ObjectId::Light(index),
        _ => return None,
    })
}

// A source endpoint edit may turn a rectangular wall into a directed one.
// The member key survives conversion. Never add a second copy over an
// override or reintroduce a wall the stamp's author deliberately deleted.
fn changed_members<'a>(
    doc: &Document,
    id: &str,
    instance: &'a Instance,
    fresh: &[Item],
) -> Result<BTreeSet<&'a str>, String> {
    let mut deleted = BTreeSet::new();
    for old in &instance.baseline {
        let next = fresh.iter().find(|item| item.key == old.key);
        if old.collection == "rooms" && next.is_none() {
            return Err("The prefab room source was replaced. Detach this instance or recapture its original source room before updating.".into());
        }
        if next.is_some_and(|item| item.collection != old.collection) {
            if let Some((_, current)) = member(doc.raw(), &old.collection, id, &old.key) {
                if current != &old.record {
                    return Err("The source wall changed representation and this stamp has a local override. Restore that wall or detach before updating.".into());
                }
            } else {
                let _removed = deleted.insert(old.key.as_str());
            }
        }
    }
    Ok(deleted)
}

pub(super) fn update(
    doc: &Document,
    selected: ObjectId,
) -> Result<(Value, String, Option<ObjectId>), String> {
    let (id, instance) = selected_instance(doc, selected)?;
    ensure_unique_members(doc.raw(), &id, &instance)?;
    ensure_carrier_override(doc, &id, &instance)?;
    let s = source(doc.raw(), &instance.source)?;
    let fresh = instantiated(&s, &id, instance.destination, true)?;
    let deleted = changed_members(doc, &id, &instance, &fresh)?;
    let mut raw = doc.raw().clone();
    let mut overrides = 0_usize;
    let mut removed_targets = Vec::new();
    for key in COLLECTIONS {
        let previous: Vec<_> = instance
            .baseline
            .iter()
            .filter(|i| i.collection == key)
            .collect();
        for old in previous {
            let next_item = fresh
                .iter()
                .find(|i| i.key == old.key && i.collection == key);
            let current = member(&raw, key, &id, &old.key).map(|(i, v)| (i, v.clone()));
            let Some((i, record)) = current else {
                overrides = overrides.saturating_add(1);
                continue;
            };
            if record != old.record {
                overrides = overrides.saturating_add(1);
            }
            let result = merge(
                Some(&old.record),
                Some(&record),
                next_item.map(|n| &n.record),
            );
            let a = objects::array_mut(&mut raw, key)?;
            if let Some(mut v) = result {
                if next_item.is_none() {
                    drop(
                        v.as_object_mut()
                            .ok_or("Invalid retained override")?
                            .remove(MEMBER),
                    );
                }
                *a.get_mut(i).ok_or("Member disappeared")? = v;
            } else {
                removed_targets.extend(removed_target(doc, key, &id, &old.key));
                drop(a.remove(i));
            }
        }
        for new in fresh.iter().filter(|n| {
            n.collection == key
                && !deleted.contains(n.key.as_str())
                && !instance
                    .baseline
                    .iter()
                    .any(|i| i.key == n.key && i.collection == key)
        }) {
            objects::array_mut(&mut raw, key)?.push(new.record.clone());
        }
    }
    references::check_deleted_targets(&mut raw, removed_targets)?;
    let room = fresh
        .iter()
        .find(|i| i.collection == "rooms")
        .ok_or("Missing room baseline")?;
    let current_room = member(&raw, "rooms", &id, &room.key)
        .ok_or("This instance's carrier was deleted; detach remaining members instead")?;
    let room_index = current_room.0;
    disjoint(doc, &fresh, room_index)?;
    // Keep deleted-member tombstones in the baseline until the instance detaches.
    let mut baseline = fresh;
    for old in &instance.baseline {
        if !baseline.iter().any(|i| i.key == old.key) {
            baseline.push(old.clone());
        }
    }
    drop(
        table(&mut raw, "instances")?.insert(
            id,
            serde_json::to_value(Instance {
                source: instance.source,
                destination: instance.destination,
                baseline,
            })
            .map_err(|e| e.to_string())?,
        ),
    );
    Ok((
        raw,
        format!(
            "Linked update: {overrides} overridden/deleted members preserved. Arrays remain coherent overrides."
        ),
        Some(ObjectId::Room(room_index)),
    ))
}
pub(super) fn detach(
    doc: &Document,
    selected: ObjectId,
) -> Result<(Value, String, Option<ObjectId>), String> {
    let (id, _instance) = selected_instance(doc, selected)?;
    let mut raw = doc.raw().clone();
    for key in COLLECTIONS {
        for record in raw
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if record
                .pointer("/editor_prefab/instance")
                .and_then(Value::as_str)
                == Some(id.as_str())
            {
                drop(
                    record
                        .as_object_mut()
                        .ok_or("Invalid member")?
                        .remove(MEMBER),
                );
            }
        }
    }
    drop(table(&mut raw, "instances")?.remove(&id));
    Ok((
        raw,
        "Detach link: current geometry and all overrides remain editable.".into(),
        None,
    ))
}
