//! Two-floor straight stairs with explicit shaft preview and existing editable
//! room/stair records. No hidden geometry, guessed collision or stairwell fill.
use crate::editor::{
    App,
    actions::Popup,
    document::{Document, EditRevision, ObjectId, PreparedEdit},
    ui::{self, Action, Hit, Paint},
};
use crate::engine::level::{LevelDef, MIN_STRUCTURE_M};
use serde_json::{Value, json};

pub(in crate::editor) struct Wizard {
    lower: usize,
    upper: usize,
    width: String,
    expected: EditRevision,
    candidate: Option<Box<PreparedEdit>>,
    previewing: bool,
    message: String,
    needs_upper: bool,
}
const DEFAULT_WIDTH: f32 = 1.2;
const CHOOSE_FLOORS: &str = "Choose floors and width, then preview the shaft and landings.";

impl Wizard {
    pub fn new(app: &App) -> Result<Self, String> {
        let doc = app.document.as_ref().ok_or("Open a project first")?;
        let anchor = if let Some(ObjectId::Room(i)) = app.selected {
            i
        } else {
            0
        };
        if app.view.simple {
            return basic_pair(doc, anchor, &app.catalog)
                .ok_or_else(|| "Add a room before connecting floors.".into());
        }
        let next_higher = doc
            .level()
            .rooms
            .iter()
            .enumerate()
            .find(|(_, r)| {
                doc.level()
                    .rooms
                    .get(anchor)
                    .is_some_and(|l| r.floor_y > l.floor_y)
            })
            .map_or(anchor, |(i, _)| i);
        Ok(Self::pair(doc, anchor, next_higher, false))
    }

    fn pair(doc: &Document, lower: usize, upper: usize, needs_upper: bool) -> Self {
        Self {
            lower,
            upper,
            width: DEFAULT_WIDTH.to_string(),
            expected: doc.revision(),
            candidate: None,
            previewing: false,
            message: if needs_upper {
                "Only one floor is available. Add an upper floor above the lower room."
            } else {
                CHOOSE_FLOORS
            }
            .into(),
            needs_upper,
        }
    }

    fn check_revision(&self, doc: &Document) -> Result<(), String> {
        if doc.revision() != self.expected {
            return Err("Scene changed. Reopen the stair generator.".into());
        }
        Ok(())
    }

    fn invalidate(&mut self) -> bool {
        self.candidate = None;
        if !self.needs_upper {
            self.message = CHOOSE_FLOORS.into();
        }
        std::mem::take(&mut self.previewing)
    }

    fn preview(
        &mut self,
        doc: &Document,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<&PreparedEdit, String> {
        self.check_revision(doc)?;
        if self.candidate.is_none() {
            let width = self
                .width
                .parse()
                .map_err(|_error| "Enter a width in metres.")?;
            let proposed = candidate(doc, self.lower, self.upper, width, catalog)?;
            self.candidate = Some(Box::new(proposed));
        }
        let edit = self
            .candidate
            .as_deref()
            .ok_or("Preview the stairs again.")?;
        self.previewing = true;
        self.message = "Preview cuts a shaft through both rooms. The lower ceiling opens here and landings remain level. Apply or Cancel.".into();
        Ok(edit)
    }

    fn apply(&mut self, doc: &mut Document) -> Result<(), String> {
        self.check_revision(doc)?;
        let edit = self
            .candidate
            .take()
            .filter(|_| self.previewing)
            .ok_or("Preview the proposed flight and shaft before applying.")?;
        doc.commit_candidate(*edit)
    }
}

fn basic_pair(
    doc: &Document,
    anchor: usize,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Option<Wizard> {
    let rooms = &doc.level().rooms;
    let room = rooms.get(anchor)?;
    let mut anchored = rooms.iter().enumerate().filter_map(|(index, other)| {
        if other.floor_y < room.floor_y {
            Some((index, anchor))
        } else if other.floor_y > room.floor_y {
            Some((anchor, index))
        } else {
            None
        }
    });
    let heuristic = anchored.clone().max_by_key(|&(lower, upper)| {
        let Some((low, high)) = rooms.get(lower).zip(rooms.get(upper)) else {
            return (false, false);
        };
        let (x0, x1, z0, z1) = low.bounds();
        let (a, b, c, d) = high.bounds();
        let overlaps = x0 < b && x1 > a && z0 < d && z1 > c;
        let clearance = high.floor_y - low.eave_y() >= MIN_STRUCTURE_M - 0.0001;
        (
            overlaps,
            clearance && low.ceiling.is_flat() && high.ceiling.is_flat(),
        )
    });
    let Some(fallback) = heuristic else {
        return Some(Wizard::pair(doc, anchor, anchor, true));
    };

    // The search already validates a complete candidate. Keep that exact edit
    // for Preview, but require the author to view it before enabling Apply.
    let proposal = |(lower, upper)| {
        let edit = candidate(doc, lower, upper, DEFAULT_WIDTH, catalog).ok()?;
        Some(Wizard {
            candidate: Some(Box::new(edit)),
            ..Wizard::pair(doc, lower, upper, false)
        })
    };
    anchored
        .find_map(proposal)
        .or_else(|| {
            rooms
                .iter()
                .enumerate()
                .filter(|(index, _)| *index != anchor)
                .find_map(|(lower, low)| {
                    rooms
                        .iter()
                        .enumerate()
                        .filter(|(upper, high)| *upper != anchor && high.floor_y > low.floor_y)
                        .map(|(upper, _)| (lower, upper))
                        .find_map(proposal)
                })
        })
        .or_else(|| Some(Wizard::pair(doc, fallback.0, fallback.1, false)))
}

fn split_room(room: &Value, cut: [f32; 4]) -> Result<Vec<Value>, String> {
    let typed: crate::engine::level::RoomDef =
        serde_json::from_value(room.clone()).map_err(|e| e.to_string())?;
    let (x0, x1, z0, z1) = typed.bounds();
    let [x, z, w, d] = cut;
    let mut result = Vec::new();
    for (left, near, width, depth) in [
        (x0, z0, x - x0, z1 - z0),
        (x + w, z0, x1 - x - w, z1 - z0),
        (x, z0, w, z - z0),
        (x, z + d, w, z1 - z - d),
    ] {
        if width <= 0.0001 || depth <= 0.0001 {
            continue;
        }
        let mut strip = room.clone();
        let object = strip.as_object_mut().ok_or("Invalid room")?;
        drop(object.remove("editor_instance_id"));
        for (key, value) in [("x", left), ("z", near), ("width", width), ("depth", depth)] {
            drop(object.insert(key.into(), json!(value)));
        }
        result.push(strip);
    }
    Ok(result)
}
/// A bounded source-only proposal. Returns an actionable refusal for ambiguous
/// floors, obstacles or insufficient run/standing clearance.
fn candidate(
    doc: &Document,
    lower: usize,
    upper: usize,
    width: f32,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<PreparedEdit, String> {
    let level = doc.level();
    let low = level
        .rooms
        .get(lower)
        .ok_or("Choose a room on the lower floor")?;
    let high = level
        .rooms
        .get(upper)
        .ok_or("Choose a room on the upper floor")?;
    let rise = high.floor_y - low.floor_y;
    if lower == upper || rise <= 0.0 {
        return Err("Upper floor must be above the lower floor.".into());
    }
    if !low.ceiling.is_flat() || !high.ceiling.is_flat() {
        return Err(
            "This straight shaft needs two flat rooms; review open/gabled rooms manually.".into(),
        );
    }
    if !width.is_finite() || !(0.9..=4.0).contains(&width) {
        return Err("Width must be 0.9..4 metres; 1.2 m is the default.".into());
    }
    if high.floor_y - low.eave_y() < MIN_STRUCTURE_M - 0.0001 {
        return Err("Review the stacked-floor clearance in Safety first; stairs will not silently lower the ceiling.".into());
    }
    let (low_left, low_right, low_near, low_far) = low.bounds();
    let (high_left, high_right, high_near, high_far) = high.bounds();
    let (left, right, near, far) = (
        low_left.max(high_left),
        low_right.min(high_right),
        low_near.max(high_near),
        low_far.min(high_far),
    );
    let mut steps = 2_u16;
    while f32::from(steps) * 0.2 < rise && steps < 256 {
        steps = steps.saturating_add(1);
    }
    let run = f32::from(steps) * 0.28;
    let landing = width.max(1.2);
    let total = 2.0_f32.mul_add(landing, run);
    let along_x = right - left >= far - near;
    let (available, across) = if along_x {
        (right - left, far - near)
    } else {
        (far - near, right - left)
    };
    if available < total + 0.2 || across < width + 0.2 {
        return Err(format!(
            "Need {:.2} x {:.2} m shared floor space including landing margins. Overlap is {:.2} x {:.2} m. Resize or align the rooms, or choose another pair.",
            total + 0.2,
            width + 0.2,
            available.max(0.0),
            across.max(0.0)
        ));
    }
    let x = if along_x {
        left + 0.1
    } else {
        (right - left - width).mul_add(0.5, left)
    };
    let z = if along_x {
        (far - near - width).mul_add(0.5, near)
    } else {
        near + 0.1
    };
    let (shaft_width, shaft_depth, flight_x, flight_z, flight_width, flight_depth) = if along_x {
        (landing + run, width, x + landing, z, run, width)
    } else {
        (width, landing + run, x, z + landing, width, run)
    };
    let cut = [x, z, shaft_width, shaft_depth];
    // This is a full standing-volume check of the generated shaft envelope,
    // not a single tread/top-height sample.
    if high.eave_y() - high.floor_y < crate::engine::collision::PLAYER_HEIGHT + 0.1 {
        return Err("Upper landing needs 1.9 m of headroom. Raise the upper room ceiling or choose another pair.".into());
    }
    clear_envelope(level, lower, upper, cut, landing, catalog)?;
    assemble(
        doc,
        lower,
        upper,
        cut,
        [flight_x, flight_z, flight_width, flight_depth],
        steps,
    )
}
fn clear_envelope(
    level: &LevelDef,
    lower: usize,
    upper: usize,
    cut: [f32; 4],
    landing: f32,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<(), String> {
    let low = level.rooms.get(lower).ok_or("Missing lower room")?;
    let high = level.rooms.get(upper).ok_or("Missing upper room")?;
    let [x, z, width, depth] = cut;
    let (shaft_width, shaft_depth) = if width >= depth {
        (width + landing, depth)
    } else {
        (width, depth + landing)
    };
    let overlaps = |bounds: (f32, f32, f32, f32)| {
        bounds.0 < x + shaft_width && bounds.1 > x && bounds.2 < z + shaft_depth && bounds.3 > z
    };
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    let envelope = crate::engine::collision::WallAabb::with_y(
        x,
        low.floor_y,
        z,
        shaft_width,
        high.floor_y + 1.9 - low.floor_y,
        shaft_depth,
    );
    if level
        .walls
        .iter()
        .any(|w| overlaps((w.x, w.x + w.width, w.z, w.z + w.depth)) && w.y < high.floor_y + 1.9)
        || level.wall_segments.iter().any(|segment| {
            segment.frame().is_some_and(|frame| {
                frame
                    .footprint()
                    .solid(envelope.min_y, envelope.max_y)
                    .overlaps_box(&envelope)
                    && surfaces.segment_slices(segment).iter().any(|span| {
                        crate::engine::collision::WallAabb::segment(frame, span)
                            .overlaps_box(&envelope)
                    })
            })
        })
    {
        return Err("A wall intersects the proposed flight/landing envelope. Move it explicitly or choose another room pair.".into());
    }
    // A ceiling fixture without authored Y still owns real geometry. Cutting
    // its supporting room would otherwise silently lift it into the shaft.
    if level.ceiling_lights.iter().any(|light| {
        let profile = crate::engine::lighting::fixture_profile(&light.fixture);
        let radius = profile.half_width.hypot(profile.half_depth);
        overlaps((
            light.x - radius,
            light.x + radius,
            light.z - radius,
            light.z + radius,
        ))
    }) {
        return Err("A fixture overlaps the proposed shaft/landing envelope. Move it explicitly before generating stairs.".into());
    }
    if level.props.iter().any(|prop| {
        let size = prop
            .size
            .or_else(|| catalog.placeable(&prop.model).and_then(|entry| entry.size))
            .unwrap_or(crate::engine::level::PROP_FALLBACK_SIZE);
        let bounds =
            prop.placement_bounds(surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0), size);
        overlaps((bounds.min[0], bounds.max[0], bounds.min[2], bounds.max[2]))
            && bounds.min[1] < high.floor_y + 1.9
            && bounds.max[1] > low.floor_y
    }) {
        return Err("A prop's transformed bounds overlap the shaft or landing; review and move it before generating stairs.".into());
    }
    if level.doors.iter().any(|door| {
        overlaps((
            door.x - door.width,
            door.x + door.width,
            door.z - door.width,
            door.z + door.width,
        ))
    }) {
        return Err("A door's swing envelope overlaps the proposed shaft or landing. Move it explicitly before generating stairs.".into());
    }
    if level.rooms.iter().enumerate().any(|(i, r)| {
        i != lower
            && i != upper
            && overlaps(r.bounds())
            && r.floor_y > low.floor_y
            && r.floor_y < high.eave_y()
    }) {
        return Err("Another storey crosses this shaft. Review the room layout rather than cutting it implicitly.".into());
    }
    if level.ramps.iter().any(|r| overlaps(r.bounds()))
        || level.stairs.iter().any(|r| overlaps(r.bounds()))
        || level.floor_regions.iter().any(|r| overlaps(r.bounds()))
    {
        return Err("Existing ramps/stairs/global regions need a manual connection review. No geometry was changed.".into());
    }
    Ok(())
}
fn assemble(
    doc: &Document,
    lower: usize,
    upper: usize,
    cut: [f32; 4],
    flight: [f32; 4],
    steps: u16,
) -> Result<PreparedEdit, String> {
    let level = doc.level();
    let low = level.rooms.get(lower).ok_or("Missing lower room")?;
    let high = level.rooms.get(upper).ok_or("Missing upper room")?;
    let rise = high.floor_y - low.floor_y;
    let [flight_x, flight_z, flight_width, flight_depth] = flight;
    let mut raw = shaft_rooms(doc, lower, upper, cut)?;
    crate::editor::document::record_array_mut(&mut raw,"stairs")?.push(json!({"x":flight_x,"z":flight_z,"width":flight_width,"depth":flight_depth,"offset_y":0.0_f32,"rise":rise,"steps":steps,"material":low.material.clone().unwrap_or_else(||level.defaults.floor.clone()),"side_material":level.defaults.wall}));
    crate::editor::document::intent::ensure_automatic_edit_allowed(doc.raw(), &raw)?;
    doc.prepare_candidate(raw)
}

impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only stair generator commands are handled here."
    )]
    pub(in crate::editor) fn stair_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::StairWizard => self.popup = Some(Popup::Stairs(Box::new(Wizard::new(self)?))),
            Action::StairAddUpper => self.stair_add_upper()?,
            Action::StairFloor(upper) => {
                let count = self.document.as_ref().map_or(0, |d| d.level().rooms.len());
                if let Some(Popup::Stairs(w)) = &mut self.popup {
                    let selected = if upper { &mut w.upper } else { &mut w.lower };
                    *selected = selected
                        .saturating_add(1)
                        .checked_rem(count.max(1))
                        .unwrap_or(0);
                    if w.invalidate()
                        && let Some(doc) = &self.document
                    {
                        self.viewport.rebuild(doc.level());
                    }
                }
            }
            Action::StairPreview | Action::StairApply => {
                let Some(Popup::Stairs(w)) = &mut self.popup else {
                    return Ok(false);
                };
                let doc = self.document.as_mut().ok_or("Open a project first")?;
                let result = if action == Action::StairApply {
                    w.apply(doc)
                } else {
                    w.preview(doc, &self.catalog)
                        .map(|edit| self.viewport.rebuild_draft(edit.level()))
                };
                if let Err(message) = result {
                    if w.invalidate() {
                        self.viewport.rebuild(doc.level());
                    }
                    w.message.clone_from(&message);
                    return Err(message);
                }
                if action == Action::StairApply {
                    let changed = doc.revision() != w.expected;
                    self.popup = None;
                    if changed {
                        self.changed();
                        self.status = "Stair flight, shaft and landings applied as one undo step. Generated rooms and stairs remain editable.".into();
                    } else {
                        self.viewport.rebuild(doc.level());
                        self.status = "The stairs are unchanged.".into();
                    }
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
    fn stair_add_upper(&mut self) -> Result<(), String> {
        let Some(Popup::Stairs(w)) = &self.popup else {
            return Ok(());
        };
        if !w.needs_upper {
            return Ok(());
        }
        let lower = ObjectId::Room(w.lower);
        if !self.editable(lower) {
            return Err(
                "Show and unlock the lower room in Layers before adding an upper floor.".into(),
            );
        }
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        w.check_revision(doc)?;
        let width = w.width.clone();
        self.selected = Some(doc.add_upper_floor(lower)?);
        self.changed();
        self.viewport.frame_next_preview();
        let mut next = Wizard::new(self)?;
        if next.width != width {
            next.width = width;
            next.candidate = None;
        }
        self.popup = Some(Popup::Stairs(Box::new(next)));
        self.status = "Upper floor added. Preview stairs to check the run and landings.".into();
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Width entry consumes only text and Backspace, independent of SDL metadata."
    )]
    pub(in crate::editor) fn stair_event(&mut self, event: &sdl3::event::Event) -> bool {
        use sdl3::{event::Event, keyboard::Keycode};
        let Some(Popup::Stairs(w)) = &mut self.popup else {
            return false;
        };
        match event {
            Event::TextInput { text, .. } => {
                if text.is_empty() || w.width.len().saturating_add(text.len()) > 16 {
                    return true;
                }
                w.width.push_str(text);
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } => {
                if w.width.pop().is_none() {
                    return true;
                }
            }
            _ => return false,
        }
        if w.invalidate()
            && let Some(doc) = &self.document
        {
            self.viewport.rebuild(doc.level());
        }
        true
    }
}
pub(in crate::editor) fn draw(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    w: &Wizard,
) {
    hits.clear();
    ui::rect(
        vertices,
        [122.0, 156.0, 344.0, 84.0],
        [0.075, 0.11, 0.14, 1.0],
    );
    for (x, upper, i) in [(128.0, false, w.lower), (294.0, true, w.upper)] {
        let label = app
            .document
            .as_ref()
            .and_then(|d| d.level().rooms.get(i))
            .map_or_else(
                || "Choose room".into(),
                |r| {
                    format!(
                        "{} Room{} Y{:.2} >",
                        if upper { "Upper" } else { "Lower" },
                        i.saturating_add(1),
                        r.floor_y
                    )
                },
            );
        ui::button(
            vertices,
            hits,
            [x, 161.0, 160.0, 12.0],
            if upper && w.needs_upper {
                "No upper floor"
            } else {
                &label
            },
            Action::StairFloor(upper),
            !w.needs_upper,
        );
    }
    ui::text(
        vertices,
        &format!("Width m: {}_  (type / Backspace)", w.width),
        128.0,
        178.0,
        ui::INK,
        78,
    );
    ui::safety::wrapped(vertices, &w.message, [128.0, 190.0], ui::INK, 90, 4);
    let preview = if w.needs_upper {
        ("Add Upper Floor", Action::StairAddUpper)
    } else {
        ("Preview", Action::StairPreview)
    };
    for (x, label, action, enabled) in [
        (128.0, preview.0, preview.1, true),
        (240.0, "Apply preview", Action::StairApply, w.previewing),
        (352.0, "Cancel", Action::ClosePopup, true),
    ] {
        ui::button(
            vertices,
            hits,
            [x, 225.0, 104.0, 12.0],
            label,
            action,
            enabled,
        );
    }
}

fn shaft_rooms(doc: &Document, lower: usize, upper: usize, cut: [f32; 4]) -> Result<Value, String> {
    let level = doc.level();
    let low = level.rooms.get(lower).ok_or("Missing lower room")?;
    let high = level.rooms.get(upper).ok_or("Missing upper room")?;
    let [x, z, shaft_width, shaft_depth] = cut;
    let mut raw = doc.raw().clone();
    let rooms = raw
        .get_mut("rooms")
        .and_then(Value::as_array_mut)
        .ok_or("Missing rooms")?;
    let lower_raw = rooms.get(lower).ok_or("Missing lower room")?.clone();
    let upper_raw = rooms.get(upper).ok_or("Missing upper room")?.clone();
    let mut replacements = Vec::new();
    for (i, room) in rooms.iter().enumerate() {
        if i == lower {
            replacements.extend(split_room(&lower_raw, cut)?);
        } else if i == upper {
            replacements.extend(split_room(&upper_raw, cut)?);
        } else {
            replacements.push(room.clone());
        }
    }
    let mut shaft = lower_raw;
    let object = shaft.as_object_mut().ok_or("Invalid room")?;
    drop(object.remove("editor_instance_id"));
    for (key, value) in [
        ("x", x),
        ("z", z),
        ("width", shaft_width),
        ("depth", shaft_depth),
        ("height", high.eave_y() - low.floor_y),
    ] {
        drop(object.insert(key.into(), json!(value)));
    }
    for key in [
        "ceiling_material",
        "ceiling_shine",
        "ceiling_tile_origin",
        "ceiling_tile_rotation_degrees",
    ] {
        if let Some(value) = upper_raw.get(key) {
            drop(object.insert(key.into(), value.clone()));
        } else {
            drop(object.remove(key));
        }
    }
    replacements.push(shaft);
    *rooms = replacements;
    Ok(raw)
}

fn numeric_parameters(doc: &Document, record: &Value) -> Result<(usize, usize, [f32; 4]), String> {
    let room = |key| {
        record
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .and_then(|n| n.checked_sub(1))
            .ok_or_else(|| format!("{key}: enter a one-based Room number"))
    };
    let lower = room("lower")?;
    let upper = room("upper")?;
    let value = |key| {
        serde_json::from_value::<f32>(record.get(key).cloned().ok_or("Missing shaft dimension")?)
            .map_err(|e| e.to_string())
    };
    let cut = [value("x")?, value("z")?, value("width")?, value("depth")?];
    if cut.iter().any(|n| !n.is_finite()) || cut[2] < 0.9 || cut[3] < 0.9 {
        return Err("Use a finite shaft at least0.9 m wide/deep".into());
    }
    let low = doc.level().rooms.get(lower).ok_or("Missing lower room")?;
    let high = doc.level().rooms.get(upper).ok_or("Missing upper room")?;
    if lower == upper
        || high.floor_y <= low.floor_y
        || !low.ceiling.is_flat()
        || !high.ceiling.is_flat()
    {
        return Err("Choose flat lower/upper rooms on distinct ascending floors".into());
    }
    if high.floor_y - low.eave_y() < MIN_STRUCTURE_M - 0.0001 || high.eave_y() - high.floor_y < 1.9
    {
        return Err("Review storey structure and upper headroom before cutting".into());
    }
    for carrier in [low, high] {
        let (x0, x1, z0, z1) = carrier.bounds();
        if cut[0] < x0 || cut[1] < z0 || cut[0] + cut[2] > x1 || cut[1] + cut[3] > z1 {
            return Err("The entire shaft must fit inside both selected rooms".into());
        }
    }
    Ok((lower, upper, cut))
}
pub(in crate::editor) fn check_numeric_shaft(
    doc: &Document,
    record: &Value,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<(), String> {
    let (lower, upper, cut) = numeric_parameters(doc, record)?;
    clear_envelope(doc.level(), lower, upper, cut, 0.0, catalog)
}
pub(in crate::editor) fn numeric_shaft_candidate(
    doc: &Document,
    record: &Value,
) -> Result<Value, String> {
    let (lower, upper, cut) = numeric_parameters(doc, record)?;
    shaft_rooms(doc, lower, upper, cut)
}
