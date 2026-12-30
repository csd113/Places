//! Source forms for construction attachments; ordinary preview/history owns admission.
use super::{App, Detail, Draft, Field, Tool, Value, flag, number, text};
use crate::editor::document::ObjectId;
use crate::engine::level::{LevelDef, LevelSurfaces, WALL_SLICE_EPS, WallOpeningDef};

pub(super) fn fields(tool: Tool) -> Vec<Field> {
    match tool {
        Tool::Recess => vec![
            number("/offset", "Along wall / near edge m", "0.5"),
            number("/width", "Opening width m", "1.4"),
            number("/height", "Opening height m", "0.8"),
            number("/sill", "Elevation above wall base m", "1"),
            number("/recess/depth", "Depth m / keep 5 cm backing", "0.1"),
            flag(
                "/recess/positive_face",
                "Face: false north/west, true S/E",
                "false",
            ),
            text("/recess/back_material", "Back material / blank = wall", ""),
            text("/recess/side_material", "Side material / blank = wall", ""),
            number("/surround/width", "Optional frame width m / blank", ""),
            number("/surround/projection", "Frame projection m", "0.025"),
            number("/surround/trim_width", "Outer trim width m", "0"),
            text(
                "/surround/material",
                "Frame material",
                "home:baseboard_white_01",
            ),
        ],
        Tool::Glazing => glazing_fields(None),
        Tool::EmptyWindow => vec![
            number("/offset", "Along wall / near edge m", "0.5"),
            number("/width", "Opening width m", "1.2"),
            number("/height", "Opening height m", "1.2"),
            number("/sill", "Sill above wall base m", "0.6"),
        ],
        Tool::Surround => vec![
            number("/surround/width", "Frame width m", "0.07"),
            number("/surround/projection", "Frame projection m", "0.025"),
            number(
                "/surround/sill_projection",
                "Sill projection / 0 = none",
                "0.12",
            ),
            number("/surround/trim_width", "Outer trim / 0 = none", "0.02"),
            text(
                "/surround/material",
                "Frame material / blank = wall",
                "home:baseboard_white_01",
            ),
            text(
                "/surround/sill_material",
                "Sill material / blank = frame",
                "",
            ),
            text(
                "/surround/trim_material",
                "Trim material / blank = frame",
                "",
            ),
        ],
        Tool::Tunnel => passage_fields(),
        Tool::RailPath => rail_path_fields(),
        Tool::Detail(_)
        | Tool::Wall
        | Tool::WallSegment
        | Tool::Arrival
        | Tool::Logic
        | Tool::Connection
        | Tool::Light
        | Tool::Shaft
        | Tool::Deck
        | Tool::Feltling
        | Tool::TallGuest
        | Tool::Elevator
        | Tool::Column
        | Tool::Pillar
        | Tool::ArcWall
        | Tool::WallTrim
        | Tool::Room
        | Tool::Ramp
        | Tool::Stairs
        | Tool::Rail
        | Tool::Water
        | Tool::Sky
        | Tool::Weather
        | Tool::Sun
        | Tool::Ceiling
        | Tool::AcousticMaterial
        | Tool::LocalFloor
        | Tool::GlobalPatch
        | Tool::GlobalRegion
        | Tool::Route => Vec::new(),
    }
}

fn passage_fields() -> Vec<Field> {
    vec![
        number("/start/0", "Start X / relative to room", "1.5"),
        number("/start/1", "Start Z / relative to room", "2"),
        number("/end/0", "End X / relative to room", "4.5"),
        number("/end/1", "End Z / relative to room", "2"),
        number("/width", "Clear width m", "1.1"),
        number("/clearance", "Crown or flat clearance m", "1.05"),
        number("/thickness", "Shell thickness m", "0.1"),
        text("/material", "Shell material / blank = wall", ""),
        super::choice(
            "/shape",
            "Passage shape",
            &["arch", "floor_arch"],
            "Rectangle",
        ),
    ]
}

fn rail_path_fields() -> Vec<Field> {
    vec![
        number("/height", "Railing / fence height m", "1"),
        number("/post_spacing", "Post spacing m", "1.2"),
        text("/material", "Rail material / blank = wall", ""),
        text("/post_material", "Post material / blank = rail", ""),
        number("/x", "Start X / world metres", "1"),
        number("/z", "Start Z / world metres", "1"),
        number("/y", "World base Y / blank = follow floor", ""),
        number("/rise", "Section rise / blank = follow floor", ""),
        text("/glass", "Glass infill / blank = open railing", ""),
    ]
}

pub(super) const RIBBED_GLAZING_NAME: &str = "Horizontally Ribbed Glass";

pub(super) fn set_ribbed_glazing(draft: &mut Draft) {
    if draft.tool != Tool::Glazing {
        return;
    }
    for (field, value) in &mut draft.fields {
        match field.path.as_ref() {
            "/glass" => *value = crate::engine::level::RIBBED_WINDOW_GLASS.into(),
            "/surround/material" => *value = "core:metal_brushed_01".into(),
            _ => {}
        }
    }
    draft.active = None;
    draft.preview = false;
}

pub(super) fn glazing_fields(record: Option<&Value>) -> Vec<Field> {
    let existing = record.is_some_and(|source| source.get("width").is_some());
    let glazed = record.is_some_and(|source| source.get("glass").is_some_and(Value::is_string));
    vec![
        number("/offset", "Along wall / near edge m", "0.5"),
        number("/width", "Clear pane width m", "1.8"),
        number("/height", "Clear pane height m", "2.0"),
        number(
            "/sill",
            "Pane base above wall base m",
            if existing { "0" } else { "0.15" },
        ),
        text(
            "/glass",
            "Glass material / installed ID",
            "core:glass_window_clear_01",
        ),
        text("/surround/material", "Frame material / blank = wall", ""),
        flag(
            "/solid",
            "Solid pane / blocks movement",
            if glazed { "false" } else { "true" },
        ),
        number("/glass_shine", "Pane shine 0..1 / inherit", ""),
        number("/surround/width", "Frame width m", "0.045"),
        number("/surround/projection", "Frame projection m", "0.018"),
    ]
}

pub(super) fn owner(app: &App, tool: Tool) -> Result<Option<usize>, String> {
    match tool {
        Tool::Detail(detail) if detail != Detail::Opening => Ok(None),
        Tool::Detail(_) | Tool::Recess | Tool::Surround | Tool::Glazing | Tool::EmptyWindow => {
            match app.selected {
                Some(ObjectId::Wall(i)) => Ok(Some(i)),
                _ => Err("Select the carrier wall first".into()),
            }
        }
        Tool::Tunnel => match app.selected {
            Some(ObjectId::Room(i)) => Ok(Some(i)),
            _ => Err("Select the room floor for both tunnel endpoints first".into()),
        },
        Tool::Wall
        | Tool::WallSegment
        | Tool::Arrival
        | Tool::Logic
        | Tool::Connection
        | Tool::Light
        | Tool::Shaft
        | Tool::Deck
        | Tool::Feltling
        | Tool::TallGuest
        | Tool::Elevator
        | Tool::RailPath
        | Tool::Column
        | Tool::Pillar
        | Tool::ArcWall
        | Tool::WallTrim
        | Tool::Room
        | Tool::Ramp
        | Tool::Stairs
        | Tool::Rail
        | Tool::Water
        | Tool::Sky
        | Tool::Weather
        | Tool::Sun
        | Tool::Ceiling
        | Tool::AcousticMaterial
        | Tool::LocalFloor
        | Tool::GlobalPatch
        | Tool::GlobalRegion
        | Tool::Route => Ok(None),
    }
}

pub(super) fn collection(raw: &Value, tool: Tool, owner: Option<usize>) -> Option<&Value> {
    let parent = if let Some(i) = owner {
        raw.get(if tool == Tool::Tunnel {
            "rooms"
        } else {
            "walls"
        })?
        .get(i)?
    } else {
        raw
    };
    parent.get(tool.collection())
}

pub(super) fn collection_mut(
    raw: &mut Value,
    tool: Tool,
    owner: Option<usize>,
) -> Result<&mut Vec<Value>, String> {
    let parent = if let Some(i) = owner {
        raw.get_mut(if tool == Tool::Tunnel {
            "rooms"
        } else {
            "walls"
        })
        .and_then(|v| v.get_mut(i))
        .ok_or("Construction carrier no longer exists")?
    } else {
        raw
    };
    crate::editor::document::record_array_mut(parent, tool.collection())
}

pub(super) fn admits(tool: Tool, record: &Value) -> bool {
    if tool == Tool::Detail(Detail::Baseboard) {
        return record.get("generated").and_then(Value::as_bool) != Some(true);
    }
    if tool == Tool::Detail(Detail::VoidBox) {
        return record.get("deck_material").is_none_or(Value::is_null);
    }
    if matches!(tool, Tool::Rail | Tool::RailPath) {
        let path = record
            .get("path")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty());
        return path == (tool == Tool::RailPath);
    }
    if tool == Tool::Glazing {
        return glazable(record);
    }
    if matches!(tool, Tool::Detail(Detail::Opening) | Tool::Recess) {
        let niche = record.get("recess").is_some_and(|value| !value.is_null());
        return niche == (tool == Tool::Recess);
    }
    true
}

pub(super) fn glazable(record: &Value) -> bool {
    record.get("kind").and_then(Value::as_str) == Some("window")
        && record.get("recess").is_none_or(Value::is_null)
}

pub(super) fn check_empty_window(
    level: &LevelDef,
    owner: Option<usize>,
    index: usize,
) -> Result<(), String> {
    let wall = owner
        .and_then(|wall| level.walls.get(wall))
        .ok_or("Select the carrier wall first")?;
    let opening = wall
        .openings
        .get(index)
        .ok_or("Missing new window opening")?;
    if !LevelSurfaces::new(level).wall_contains_rectangular_opening(wall, opening) {
        return Err(
            "The empty window must fit entirely inside the wall. Adjust its dimensions or sill."
                .into(),
        );
    }
    let overlaps = wall
        .openings
        .iter()
        .enumerate()
        .any(|(other_index, other)| other_index != index && overlaps_window(opening, other));
    if overlaps {
        return Err(
            "This window overlaps an existing opening. Adjust its position or size.".into(),
        );
    }
    Ok(())
}

fn overlaps_window(window: &WallOpeningDef, other: &WallOpeningDef) -> bool {
    let start = window.offset.max(other.offset);
    let end = window.end().min(other.end());
    if start + WALL_SLICE_EPS >= end || other.sill + WALL_SLICE_EPS >= window.sill + window.height {
        return false;
    }
    // The faceted arch rises to its crown and then falls. The flat top of
    // a rectangular opening has the same clearance anywhere within its span.
    let highest = f32::midpoint(other.offset, other.end()).clamp(start, end);
    other.sill + other.clearance_at(highest) > window.sill + WALL_SLICE_EPS
}

pub(super) fn frame_room(
    viewport: &mut crate::editor::viewport::Viewport,
    room: &crate::engine::level::RoomDef,
) {
    let (left, right, near, far) = room.bounds();
    let bounds = crate::engine::spatial::Aabb {
        min: [left, room.floor_y, near],
        max: [right, room.ridge_y().unwrap_or_else(|| room.eave_y()), far],
    };
    // Include a strip of the surrounding scene for the join. The guide itself
    // stays on the exact footprint, independent of the authored illumination.
    let context = crate::engine::spatial::Aabb {
        min: [left - 1.0, room.floor_y, near - 1.0],
        max: [right + 1.0, bounds.max[1], far + 1.0],
    };
    viewport.begin_room_preview(context);
    viewport.highlight_placement(None, Some(bounds), &[]);
}

fn new_record(app: &App, tool: Tool) -> Result<Option<Value>, String> {
    use serde_json::json;
    let doc = app.document.as_ref().ok_or("Open a project first")?;
    let anchor = super::room_anchor(app, doc);
    let [x, y, z] = anchor.map_or_else(
        || app.viewport.target(),
        |room| {
            [
                room.width.mul_add(0.5, room.x),
                room.floor_y,
                room.depth.mul_add(0.5, room.z),
            ]
        },
    );
    let unique = |prefix| crate::editor::document::gameplay::unique_id(doc.raw(), prefix);
    if tool == Tool::Logic {
        return Ok(Some(json!({"id":unique("editor_logic")?})));
    }
    if tool == Tool::Arrival {
        return Ok(Some(json!({"id":unique("arrival")?, "x":x, "z":z})));
    }
    if tool == Tool::Detail(Detail::Timer) {
        return Ok(Some(json!({"id":unique("editor_timer")?})));
    }
    if tool == Tool::Sun {
        return Ok(Some(json!({"id":unique("editor_moon")?})));
    }
    if tool == Tool::Detail(Detail::WeatherAlternate) {
        let current = doc.raw().get("weather").filter(|value| !value.is_null())
            .ok_or("Set the main snowfall first so both endpoints use the same seed count and material")?;
        return Ok(Some(current.clone()));
    }
    if tool == Tool::Detail(Detail::GeometryIntent) {
        return Ok(Some(
            json!({"check":"room-leak","x":x-0.5_f32,"z":z-0.5_f32}),
        ));
    }
    if tool == Tool::Detail(Detail::FogRegion) {
        return Ok(Some(
            json!({"id":unique("fog")?, "min":[x-2.0_f32,y,z-2.0_f32], "max":[x+2.0_f32,y+2.0_f32,z+2.0_f32]}),
        ));
    }
    if tool == Tool::Detail(Detail::GroundFog) {
        return Ok(Some(json!({"id":unique("ground_fog")?, "ground_y":y,
                "min":[x-2.0_f32,z-2.0_f32], "max":[x+2.0_f32,z+2.0_f32]})));
    }
    let Some(room) = anchor else { return Ok(None) };
    if tool == Tool::Light {
        return Ok(Some(json!({"x":x,"z":z,"y":room.floor_y + room.height})));
    }
    if matches!(tool, Tool::Detail(Detail::Effect | Detail::Decal)) {
        return Ok(Some(json!({"x":x,"y":y,"z":z})));
    }
    if tool == Tool::Detail(Detail::Ladder) {
        // Top is the climber's feet, never the head or the ceiling plane.
        let clear = room.eave_y() - crate::engine::collision::PLAYER_HEIGHT - 0.02;
        let top = clear.clamp(y + 0.25, y + 2.5);
        return Ok(Some(
            json!({"x":x-0.5_f32,"z":z-0.3_f32,"bottom_y":y,"top_y":top}),
        ));
    }
    if matches!(tool, Tool::Ramp | Tool::Stairs) {
        return Ok(Some(super::circulation::new_run(tool, room)));
    }
    if tool == Tool::Water {
        return Ok(Some(
            json!({"x":x-1.0_f32,"z":z-1.0_f32,"surface_y":y-0.2_f32}),
        ));
    }
    if matches!(
        tool,
        Tool::Wall
            | Tool::Detail(
                Detail::HalfWall | Detail::Archway | Detail::Baseboard | Detail::Threshold
            )
    ) {
        return Ok(Some(json!({"x":room.x, "z":room.z,"y":y})));
    }
    if matches!(tool, Tool::Rail | Tool::GlobalPatch | Tool::GlobalRegion) {
        return Ok(Some(json!({"x":room.x, "z":room.z})));
    }
    Ok(None)
}

pub(super) fn initialize(
    app: &App,
    tool: Tool,
    owner: Option<usize>,
    original: &mut Option<Value>,
) -> Result<(), String> {
    if original.is_none() {
        *original = new_record(app, tool)?;
    }
    if tool == Tool::Deck
        && original
            .as_ref()
            .is_some_and(|record| record.get("deck_material").is_none())
    {
        return Err("This box is not a suspended deck".into());
    }
    if tool == Tool::Surround && original.is_none() {
        return Err("Make a doorway/window first, then select its opening using < or >".into());
    }
    if tool == Tool::Recess && original.as_ref().is_some_and(|v| v.get("recess").is_none()) {
        return Err("This is a through-opening. Use New to add a separate recess; existing apertures are preserved".into());
    }
    if tool == Tool::RailPath && original.is_none() {
        *original =
            Some(serde_json::json!({"length":1_u32, "path":[[4.0_f32,1.0_f32],[4.0_f32,4.0_f32]]}));
    }
    if tool == Tool::Tunnel && original.is_none() {
        let room = app
            .document
            .as_ref()
            .and_then(|d| d.level().rooms.get(owner?))
            .ok_or("Select a room")?;
        *original = Some(
            serde_json::json!({"start":[1.1_f32,room.depth * 0.5],"end":[room.width - 1.1,room.depth * 0.5]}),
        );
    }
    if tool == Tool::Recess && original.is_none() {
        *original = Some(serde_json::json!({"kind":"recess"}));
    }
    if tool == Tool::Glazing {
        if original.as_ref().is_some_and(|value| !glazable(value)) {
            return Err(
                "Keep doorway apertures clear. Add a separate window in the adjacent wall.".into(),
            );
        }
        let _new =
            original.get_or_insert_with(|| serde_json::json!({"kind":"window", "solid":true}));
    }
    if tool == Tool::Room && original.is_none() {
        *original = Some(super::default_room(
            app,
            app.document.as_ref().ok_or("Open a project")?,
        ));
    }
    Ok(())
}

pub(super) fn open_index(app: &App, tool: Tool) -> usize {
    let Some(doc) = &app.document else {
        return 0;
    };
    if tool == Tool::Deck {
        return super::decks::first(doc.level());
    }
    if tool == Tool::Route {
        return super::routes::open_index(app, doc.level());
    }
    if matches!(
        tool,
        Tool::Detail(Detail::Baseboard | Detail::VoidBox | Detail::Opening)
            | Tool::Rail
            | Tool::RailPath
            | Tool::Recess
            | Tool::Glazing
    ) {
        let parent = owner(app, tool).ok().flatten();
        return collection(doc.raw(), tool, parent)
            .and_then(Value::as_array)
            .map_or(0, |values| {
                values
                    .iter()
                    .position(|record| admits(tool, record))
                    .unwrap_or(values.len())
            });
    }
    match (tool, app.selected) {
        (Tool::Room, Some(ObjectId::Room(i)))
        | (Tool::Detail(Detail::Decal), Some(ObjectId::Decal(i)))
        | (Tool::Detail(Detail::FogRegion), Some(ObjectId::FogRegion(i)))
        | (Tool::Detail(Detail::GroundFog), Some(ObjectId::GroundFog(i)))
        | (Tool::GlobalRegion, Some(ObjectId::FloorRegion(i)))
        | (Tool::Ramp, Some(ObjectId::Ramp(i)))
        | (Tool::Light, Some(ObjectId::Light(i)))
        | (Tool::Column, Some(ObjectId::Column(i)))
        | (Tool::Pillar, Some(ObjectId::Pillar(i)))
        | (Tool::ArcWall, Some(ObjectId::ArcWall(i)))
        | (Tool::WallTrim | Tool::Wall | Tool::WallSegment, Some(ObjectId::Wall(i))) => i,
        (Tool::WallTrim | Tool::WallSegment, Some(ObjectId::WallSegment(i))) => {
            doc.level().walls.len().saturating_add(i)
        }
        (Tool::WallSegment, _) => doc.level().walls.len(),
        _ => 0,
    }
}
