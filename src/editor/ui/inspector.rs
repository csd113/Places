//! Contextual right dock: common edits first, precise and specialized work disclosed.

use super::{ACCENT, Action, Hit, INK, MUTED, Paint, button, rect, text, text_px};
use crate::editor::App;
use crate::editor::actions::gameplay::{GameplayChoice, number_label};
use crate::editor::document::{GameplaySetting as Setting, ObjectId, Transform};
use crate::engine::level::DoorKind;

const LEFT: f32 = 379.0;
const WIDTH: f32 = 96.0;
/// Inspector rows keep a visible gap above the footer even when the 16-row
/// Advanced wall form is fully expanded.
const ROW: f32 = 10.4;

pub(in crate::editor) fn inspector(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    text(
        vertices,
        if app.selected.is_some() {
            "PROPERTIES"
        } else if app.view.simple && app.viewport.selected_rooms.is_none() {
            "NEXT STEP"
        } else {
            "SELECTION"
        },
        LEFT,
        41.0,
        ACCENT,
        15,
    );
    button(
        vertices,
        hits,
        [443.0, 38.0, 32.0, 10.0],
        "Frame",
        Action::Focus,
        true,
    );
    let Some((document, id)) = app.document.as_ref().zip(app.selected) else {
        floor_tools(app, vertices, hits);
        return;
    };
    {
        let object_name = app.selected_label().unwrap_or("Placed object");
        text(vertices, object_name, LEFT, 54.0, INK, 24);
        text(
            vertices,
            if app.editable(id) {
                heading(id)
            } else {
                "Locked / hidden"
            },
            LEFT,
            64.0,
            MUTED,
            24,
        );
    }
    let Ok(pose) = document.transform(id) else {
        text(vertices, "Selection unavailable", LEFT, 82.0, MUTED, 24);
        return;
    };
    let mut top = 77.0;
    if matches!(id, ObjectId::Light(_)) {
        light_essentials(app, vertices, hits, &mut top);
    } else {
        for (index, label, value) in transform_fields(Some(id), pose) {
            if supported(id, index) && essential(id, index) {
                scalar(app, vertices, hits, index, top, label, value);
                top += ROW;
            }
        }
        object_essentials(app, vertices, hits, id, &mut top);
        if let ObjectId::Prop(index) = id
            && let Some(duct) = document
                .level()
                .props
                .get(index)
                .and_then(crate::engine::props::extractor_hood::duct)
        {
            scalar(
                app,
                vertices,
                hits,
                super::super::actions::CHIMNEY_HEIGHT_FIELD,
                top,
                "Chimney",
                duct.height(),
            );
            top += ROW;
        }
    }
    let (exact_label, exact) = if matches!(id, ObjectId::Wall(_) | ObjectId::WallSegment(_)) {
        (
            "Endpoints / angle >",
            Action::Author(crate::editor::authoring::Command::Open(
                crate::editor::authoring::Tool::WallSegment,
            )),
        )
    } else {
        ("Exact transform >", Action::Transform)
    };
    row_button(
        vertices,
        hits,
        &mut top,
        exact_label,
        exact,
        app.editable(id),
    );
    advanced_controls(app, vertices, hits, id, pose, &mut top);
    behavior_controls(vertices, hits, id, &mut top, app.editable(id));
    if app.popup.is_none() {
        draw_focused_value(app, vertices);
    }
}

fn behavior_controls(
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    id: ObjectId,
    top: &mut f32,
    editable: bool,
) {
    use super::components::Section;
    if matches!(id, ObjectId::Light(_)) {
        row_button(
            v,
            hits,
            top,
            "Fixture settings >",
            Action::Gameplay,
            editable,
        );
    }
    if matches!(id, ObjectId::Prop(_)) {
        row_button(
            v,
            hits,
            top,
            "Physics & placement >",
            Action::Physical(crate::editor::tools::physical::Command::Open),
            editable,
        );
    }
    if Section::Events.supports(Some(id)) {
        for (x, label, action) in [
            (
                LEFT,
                "Events >",
                Action::Components(Section::Events.first()),
            ),
            (
                428.0,
                "Logic >",
                Action::Logic(crate::editor::tools::logic::Command::Open),
            ),
        ] {
            button(v, hits, [x, *top, 47.0, 10.0], label, action, editable);
        }
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "Only numeric inspector controls resolve to a number field."
)]
fn draw_focused_value(app: &App, vertices: &mut Paint<'_>) {
    let Some(action) = app.focused_action() else {
        return;
    };
    let number_field = match action {
        Action::Field(index) | Action::Nudge(index, _) => Some(index),
        Action::GameSetting(setting) => crate::editor::actions::gameplay::number_field(setting),
        _ => None,
    };
    let (label, value) = if let Some(field) = number_field {
        let Ok(value) = app.field(field) else {
            return;
        };
        (app.field_label(field), value.to_string())
    } else {
        let Some((label, asset)) = asset_value(app, action) else {
            return;
        };
        (label, asset.to_owned())
    };
    rect(vertices, [131.0, 67.0, 239.0, 23.0], super::PANEL);
    text_px(vertices, label, 137.0, 70.0, MUTED, 233.0);
    text_px(vertices, &value, 137.0, 80.0, INK, 233.0);
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "Only the inspector's asset fields carry an asset name to display."
)]
pub(in crate::editor) fn asset_value(app: &App, action: Action) -> Option<(&'static str, &str)> {
    let (label, id) = match action {
        Action::Assets => ("Prop model", object_value(app, "model")?),
        Action::Materials => {
            if app.popup.is_some()
                && matches!(
                    app.material_target(),
                    crate::editor::actions::assets::MaterialTarget::Ceiling
                )
            {
                (
                    "Ceiling material",
                    object_value(app, "ceiling_material").unwrap_or("Default"),
                )
            } else {
                (
                    "Surface material",
                    object_value(app, "material").unwrap_or("Default"),
                )
            }
        }
        Action::GamePick(GameplayChoice::Fixture) => {
            ("Light fixture", object_value(app, "fixture")?)
        }
        Action::WallSideMaterials(side) => {
            let (document, id) = app.document.as_ref().zip(app.selected)?;
            let (_, faces) = crate::editor::actions::assets::wall_faces(document.level(), id)?;
            (
                "Wall face material",
                faces
                    .get(side.key())
                    .map_or("Inherited wall material", String::as_str),
            )
        }
        Action::DoorAssets => {
            let (document, ObjectId::Door(index)) = app.document.as_ref().zip(app.selected)? else {
                return None;
            };
            let style = document.level().doors.get(index)?.kind;
            let id = match style {
                DoorKind::Interior => "editor:door_interior",
                DoorKind::Sauna => "editor:door_sauna",
                DoorKind::Restroom => "editor:door_restroom",
            };
            ("Door style", id)
        }
        _ => return None,
    };
    let name = app.catalog.get(id).map_or_else(
        || crate::editor::browser::door_name(id),
        |entry| entry.display_name.as_str(),
    );
    Some((label, name))
}

fn advanced_controls(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    id: ObjectId,
    pose: Transform,
    top: &mut f32,
) {
    if !app.view.simple {
        for (index, label, value) in transform_fields(Some(id), pose) {
            if supported(id, index) && !essential(id, index) {
                scalar(app, vertices, hits, index, *top, label, value);
                *top += ROW;
            }
        }
        if let (ObjectId::Wall(index), Some(document)) = (id, &app.document)
            && let Some(wall) = document.level().walls.get(index)
        {
            let label = match wall.axis() {
                crate::engine::level::WallAxis::X => "Split at world X >",
                crate::engine::level::WallAxis::Z => "Split at world Z >",
            };
            row_button(
                vertices,
                hits,
                top,
                label,
                Action::Field(crate::editor::document::wall_edit::SPLIT_FIELD),
                app.editable(id),
            );
        }
        let (label, action) = if matches!(id, ObjectId::Light(_)) {
            (
                "Flicker / glow >",
                Action::Flicker(crate::editor::tools::flicker::Command::Open),
            )
        } else {
            match id {
                ObjectId::Column(_) => (
                    "Pillar details >",
                    Action::Author(crate::editor::authoring::Command::Open(
                        crate::editor::authoring::Tool::Column,
                    )),
                ),
                ObjectId::Pillar(_) => (
                    "Pillar details >",
                    Action::Author(crate::editor::authoring::Command::Open(
                        crate::editor::authoring::Tool::Pillar,
                    )),
                ),
                ObjectId::ArcWall(_) => (
                    "Curve details >",
                    Action::Author(crate::editor::authoring::Command::Open(
                        crate::editor::authoring::Tool::ArcWall,
                    )),
                ),
                ObjectId::Decal(_)
                | ObjectId::Room(_)
                | ObjectId::Wall(_)
                | ObjectId::WallSegment(_)
                | ObjectId::Prop(_)
                | ObjectId::Ramp(_)
                | ObjectId::FloorRegion(_)
                | ObjectId::Light(_)
                | ObjectId::Audio(_)
                | ObjectId::Door(_)
                | ObjectId::Trigger(_)
                | ObjectId::FogRegion(_)
                | ObjectId::GroundFog(_)
                | ObjectId::SpawnPoint(_) => ("Object settings >", Action::Gameplay),
            }
        };
        row_button(vertices, hits, top, label, action, app.editable(id));
    } else if matches!(
        id,
        ObjectId::Prop(_)
            | ObjectId::Door(_)
            | ObjectId::Audio(_)
            | ObjectId::Trigger(_)
            | ObjectId::SpawnPoint(_)
    ) {
        row_button(
            vertices,
            hits,
            top,
            "Object settings >",
            Action::Gameplay,
            app.editable(id),
        );
    }
}

// Keep the action and disclosure mark intact even for long catalog names.
// The full identity stays available via focus and in the asset picker.
fn asset_action(kind: &str, name: &str) -> String {
    let label = format!("{kind}: {name} >");
    if super::button_inset(&label, WIDTH).is_some() {
        label
    } else {
        format!("{kind} >")
    }
}

fn floor_tools(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if let Some(rooms) = &app.viewport.selected_rooms {
        room_picker(app, vertices, hits, rooms);
        return;
    }
    let perimeter = if app.view.simple {
        basic_next_step(app, vertices, hits);
        174.0
    } else {
        text(vertices, "Select an object", LEFT, 69.0, INK, 24);
        text(vertices, "Click in the scene or", LEFT, 84.0, MUTED, 24);
        text(vertices, "choose one in Scene.", LEFT, 94.0, MUTED, 24);
        120.0
    };
    text(vertices, "PERIMETER WALLS", LEFT, perimeter, ACCENT, 24);
    button(
        vertices,
        hits,
        [LEFT, perimeter + 12.0, WIDTH, 12.0],
        "Select rooms >",
        Action::SelectRooms,
        true,
    );
}

fn basic_next_step(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if app.play_floor_pick.is_some() {
        text(v, "Click a clear floor.", LEFT, 58.0, INK, 24);
        text(v, "Esc cancels the pick.", LEFT, 70.0, MUTED, 24);
        return;
    }
    if app
        .placement
        .as_ref()
        .is_some_and(|draft| draft.tool == crate::editor::tools::construction::Tool::Prop)
    {
        text(v, "Click a visible floor.", LEFT, 58.0, INK, 24);
        text(v, "Esc cancels placement.", LEFT, 70.0, MUTED, 24);
        return;
    }
    if app.placement.is_some() || app.elevators.mode.is_some() || app.escalator.is_some() {
        text(v, "Follow the preview.", LEFT, 58.0, INK, 24);
        text(v, "Esc cancels placement.", LEFT, 70.0, MUTED, 24);
        return;
    }
    if app.compile.is_some() {
        text(v, "See progress below.", LEFT, 58.0, INK, 24);
    } else if !app.viewport.environment_preview() {
        text(v, "Click Neutral inspection", LEFT, 58.0, INK, 24);
        text(v, "for Authored lighting.", LEFT, 68.0, INK, 24);
        text(v, "Then use Test Map.", LEFT, 78.0, MUTED, 24);
    } else {
        text(v, "Walk through your map.", LEFT, 58.0, INK, 24);
        text(
            v,
            if cfg!(target_os = "macos") {
                "Use Test Map or Cmd P."
            } else {
                "Use Test Map or Ctrl P."
            },
            LEFT,
            70.0,
            MUTED,
            24,
        );
    }
    text(v, "REFINE THE ROOM", LEFT, 93.0, ACCENT, 24);
    button(
        v,
        hits,
        [LEFT, 105.0, WIDTH, 13.0],
        "Change finishes >",
        Action::Components(super::components::Section::Finishes.first()),
        true,
    );
    button(
        v,
        hits,
        [LEFT, 121.0, WIDTH, 13.0],
        "Move Player Start",
        Action::PlayerPick,
        true,
    );
    text(v, "Select an object to", LEFT, 141.0, MUTED, 24);
    text(v, "edit its properties.", LEFT, 151.0, MUTED, 24);
}

fn room_controls(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, top: &mut f32, editable: bool) {
    row_button(vertices, hits, top, "Room shape >", Action::Shape, editable);
    row_button(
        vertices,
        hits,
        top,
        "Select rooms >",
        Action::SelectRooms,
        true,
    );
    row_button(
        vertices,
        hits,
        top,
        "Add perimeter walls",
        Action::PerimeterWalls,
        editable,
    );
}

fn room_picker(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    selected: &std::collections::BTreeSet<usize>,
) {
    use crate::editor::selection::ROOM_PAGE_SIZE;
    let Some(doc) = &app.document else { return };
    let rooms = &doc.level().rooms;
    let start = app.dock.room_page.saturating_mul(ROOM_PAGE_SIZE);
    text(
        vertices,
        &format!("{} of {} selected", selected.len(), rooms.len()),
        LEFT,
        55.0,
        ACCENT,
        24,
    );
    text(vertices, "Click floors or rows", LEFT, 66.0, INK, 24);
    text(vertices, "to add or remove.", LEFT, 75.0, MUTED, 24);
    let mut top = 87.0;
    for (index, room) in rooms.iter().enumerate().skip(start).take(ROOM_PAGE_SIZE) {
        let id = ObjectId::Room(index);
        let checked = selected.contains(&index);
        let label = format!(
            "[{}] Room {}   Y {} m",
            if checked { "x" } else { " " },
            index.saturating_add(1),
            room.floor_y
        );
        button(
            vertices,
            hits,
            [LEFT, top, WIDTH, 11.0],
            &label,
            Action::Select(id),
            app.editable(id) && app.focus.included(doc.level(), id),
        );
        if checked {
            rect(vertices, [LEFT, top, 1.5, 11.0], ACCENT);
        }
        top += 12.0;
    }
    if rooms.len() > ROOM_PAGE_SIZE {
        button(
            vertices,
            hits,
            [LEFT, 185.0, 46.0, 11.0],
            "< Previous",
            Action::RoomPage(false),
            start > 0,
        );
        button(
            vertices,
            hits,
            [429.0, 185.0, 46.0, 11.0],
            "Next >",
            Action::RoomPage(true),
            start.saturating_add(ROOM_PAGE_SIZE) < rooms.len(),
        );
    }
    button(
        vertices,
        hits,
        [LEFT, 202.0, WIDTH, 13.0],
        "Add perimeter walls",
        Action::PerimeterWalls,
        !selected.is_empty(),
    );
    button(
        vertices,
        hits,
        [LEFT, 218.0, WIDTH, 11.0],
        "Done selecting",
        Action::SelectRooms,
        true,
    );
}

fn object_essentials(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    id: ObjectId,
    top: &mut f32,
) {
    let editable = app.editable(id);
    if crate::editor::Document::supports_surface_material(id) {
        let material = object_value(app, "material").unwrap_or("Default");
        let name = app
            .catalog
            .get(material)
            .map_or(material, |entry| entry.display_name.as_str());
        row_button(
            vertices,
            hits,
            top,
            &asset_action("Material", name),
            Action::Materials,
            editable,
        );
    }
    match id {
        ObjectId::Room(_) => {
            room_controls(vertices, hits, top, editable);
        }
        ObjectId::Wall(_) | ObjectId::WallSegment(_) => {
            wall_side_controls(app, vertices, hits, id, top, editable);
        }
        ObjectId::Door(_) => {
            row_button(
                vertices,
                hits,
                top,
                "Door style >",
                Action::DoorAssets,
                editable,
            );
            property(
                app,
                vertices,
                hits,
                *top,
                number_label(Setting::Swing),
                Setting::Swing,
            );
            *top += ROW;
        }
        ObjectId::Prop(index) => {
            let selected_prop = app
                .document
                .as_ref()
                .and_then(|document| document.level().props.get(index));
            let mechanism = selected_prop.and_then(|prop| {
                if prop.animated_door.is_some() {
                    Some("Door mechanism >")
                } else if prop.electrical_panel.is_some() {
                    Some("Panel power >")
                } else {
                    None
                }
            });
            let action = if mechanism.is_some() {
                use crate::editor::tools::physical::{Command, Mechanism};
                Action::Physical(Command::Mechanism(Mechanism::Inspect))
            } else {
                Action::Assets
            };
            row_button(
                vertices,
                hits,
                top,
                mechanism.unwrap_or("Replace model >"),
                action,
                editable,
            );
            if let Some(definition) = selected_prop.and_then(|prop| prop.escalator.as_ref()) {
                escalator_essentials(vertices, hits, top, definition, editable);
            }
            prop_mount_control(
                vertices,
                hits,
                top,
                selected_prop.is_some_and(|prop| prop.electrical_panel.is_some()),
                editable,
            );
        }
        ObjectId::SpawnPoint(_) => {
            spawn_tools(vertices, hits, top, editable);
        }
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Light(_)
        | ObjectId::Audio(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_) => {}
    }
}

fn spawn_tools(vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, top: &mut f32, editable: bool) {
    row_button(
        vertices,
        hits,
        top,
        "Spawns & groups >",
        Action::Spawns,
        editable,
    );
    row_button(
        vertices,
        hits,
        top,
        "Template components >",
        Action::Components(super::components::Section::Manage.first()),
        editable,
    );
}

fn wall_side_controls(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    id: ObjectId,
    top: &mut f32,
    editable: bool,
) {
    if let Some((sides, faces)) = app
        .document
        .as_ref()
        .and_then(|doc| crate::editor::actions::assets::wall_faces(doc.level(), id))
    {
        for &side in sides {
            let name = faces.get(side.key()).map_or("Inherit", |material_id| {
                app.catalog
                    .get(material_id)
                    .map_or(material_id.as_str(), |entry| entry.display_name.as_str())
            });
            row_button(
                vertices,
                hits,
                top,
                &asset_action(&format!("{} face", side.label()), name),
                Action::WallSideMaterials(side),
                editable,
            );
        }
    }
    row_button(
        vertices,
        hits,
        top,
        "Wall trim >",
        Action::Author(crate::editor::authoring::Command::Open(
            crate::editor::authoring::Tool::WallTrim,
        )),
        editable,
    );
    if matches!(id, ObjectId::Wall(_)) {
        row_button(
            vertices,
            hits,
            top,
            "Make doorway",
            Action::Place(crate::editor::tools::construction::Tool::Doorway),
            editable,
        );
    }
}

fn escalator_essentials(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    top: &mut f32,
    definition: &crate::engine::escalator::Definition,
    editable: bool,
) {
    use crate::engine::escalator::Direction;
    row_button(
        vertices,
        hits,
        top,
        match definition.direction {
            Direction::Up => "Direction: Up",
            Direction::Down => "Direction: Down",
        },
        Action::GameSetting(Setting::EscalatorDirection),
        editable,
    );
    row_button(
        vertices,
        hits,
        top,
        if definition.initial_running {
            "Starts running: On"
        } else {
            "Starts running: Off"
        },
        Action::GameSetting(Setting::EscalatorInitialRunning),
        editable,
    );
}

fn prop_mount_control(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    top: &mut f32,
    panel: bool,
    editable: bool,
) {
    let (label, action) = if panel {
        (
            "Wire lighting >",
            Action::Lighting(crate::editor::tools::lighting::Command::Open),
        )
    } else {
        ("Mount to surface", Action::MountSurface)
    };
    row_button(vertices, hits, top, label, action, editable);
    if panel {
        row_button(
            vertices,
            hits,
            top,
            "Lever actions >",
            Action::Components(super::components::Section::Actions.first()),
            editable,
        );
    }
}

fn light_essentials(app: &App, vertices: &mut Paint<'_>, hits: &mut Vec<Hit>, top: &mut f32) {
    let editable = app.selected.is_some_and(|id| app.editable(id));
    let fixture = object_value(app, "fixture").unwrap_or("Fixture");
    let name = app
        .catalog
        .get(fixture)
        .map_or(fixture, |entry| entry.display_name.as_str());
    row_button(
        vertices,
        hits,
        top,
        &asset_action("Fixture", name),
        Action::GamePick(GameplayChoice::Fixture),
        editable,
    );
    for setting in [Setting::Brightness, Setting::Range] {
        property(app, vertices, hits, *top, number_label(setting), setting);
        *top += ROW;
    }
    for (x, label, setting) in [
        (LEFT, "R", Setting::Red),
        (411.0, "G", Setting::Green),
        (443.0, "B", Setting::Blue),
    ] {
        button(
            vertices,
            hits,
            [x, *top, 31.0, 10.0],
            &format!("{label} {}", setting_display(app, setting)),
            Action::GameSetting(setting),
            editable,
        );
    }
    *top += ROW;
    row_button(
        vertices,
        hits,
        top,
        if object_value(app, "mount") == Some("wall") {
            "Wall > ceiling..."
        } else {
            "Ceiling > wall..."
        },
        Action::ToggleLightMount,
        editable,
    );
    row_button(
        vertices,
        hits,
        top,
        "Align to surface",
        Action::MountSurface,
        editable,
    );
}

fn object_value<'a>(app: &'a App, key: &str) -> Option<&'a str> {
    let (document, id) = app.document.as_ref().zip(app.selected)?;
    let (collection, index) = id.collection();
    document
        .raw()
        .get(collection)?
        .get(index)?
        .get(key)?
        .as_str()
}

fn setting_display(app: &App, setting: Setting) -> String {
    let Some((document, id)) = app.document.as_ref().zip(app.selected) else {
        return "-".into();
    };
    let value = document.gameplay_value(id, setting, &app.sound_catalog);
    value.as_f64().map_or_else(
        || {
            value.as_bool().map_or_else(
                || value.as_str().unwrap_or("-").into(),
                |flag| if flag { "On" } else { "Off" }.into(),
            )
        },
        |number| format!("{number:.2}"),
    )
}

fn property(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    top: f32,
    label: &str,
    setting: Setting,
) {
    text_px(vertices, label, LEFT, top + 2.0, MUTED, 422.0 - LEFT - 2.0);
    button(
        vertices,
        hits,
        [422.0, top, 53.0, 10.0],
        &setting_display(app, setting),
        Action::GameSetting(setting),
        app.selected.is_some_and(|id| app.editable(id)),
    );
}

fn row_button(
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    top: &mut f32,
    label: &str,
    action: Action,
    enabled: bool,
) {
    button(
        vertices,
        hits,
        [LEFT, *top, WIDTH, 10.0],
        label,
        action,
        enabled,
    );
    *top += ROW;
}

const fn essential(id: ObjectId, index: usize) -> bool {
    match id {
        ObjectId::Light(_) => false,
        ObjectId::Prop(_) => matches!(index, 0..=3 | 6),
        ObjectId::Audio(_) | ObjectId::SpawnPoint(_) => index <= 2,
        ObjectId::Decal(_) | ObjectId::Ramp(_) => matches!(index, 3..=6),
        ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_) => matches!(index, 3..=5),
    }
}

const fn supported(id: ObjectId, index: usize) -> bool {
    !((matches!(id, ObjectId::Pillar(_)) && matches!(index, 5 | 6))
        || (matches!(id, ObjectId::Prop(_)) && matches!(index, 4 | 5))
        || (matches!(id, ObjectId::FloorRegion(_)) && matches!(index, 4 | 6))
        || (matches!(id, ObjectId::Decal(_)) && index == 5)
        || (!matches!(id, ObjectId::Prop(_)) && matches!(index, 11 | 12))
        || (matches!(
            id,
            ObjectId::Light(_) | ObjectId::Audio(_) | ObjectId::SpawnPoint(_)
        ) && matches!(index, 3..=5))
        || (matches!(id, ObjectId::Audio(_)) && index == 6)
        || (matches!(
            id,
            ObjectId::Trigger(_) | ObjectId::FogRegion(_) | ObjectId::GroundFog(_)
        ) && index == 6))
}

const fn transform_fields(
    id: Option<ObjectId>,
    pose: Transform,
) -> [(usize, &'static str, f32); 9] {
    let ramp = matches!(id, Some(ObjectId::Ramp(_)));
    let region = matches!(id, Some(ObjectId::FloorRegion(_)));
    let prop = matches!(id, Some(ObjectId::Prop(_)));
    let circle = matches!(id, Some(ObjectId::Pillar(_)));
    let directed = matches!(id, Some(ObjectId::WallSegment(_)));
    let [pos_x, pos_y, pos_z] = pose.position;
    let [width, height, depth] = pose.size;
    [
        (0, "X", pos_x),
        (
            1,
            if ramp || region {
                "Offset"
            } else if prop {
                "Y local"
            } else {
                "Y"
            },
            pos_y,
        ),
        (2, "Z", pos_z),
        (
            3,
            if prop {
                "Scale"
            } else if directed {
                "Length"
            } else if circle {
                "Diameter"
            } else {
                "Width"
            },
            width,
        ),
        (4, if ramp { "Rise" } else { "Height" }, height),
        (
            5,
            if directed || matches!(id, Some(ObjectId::Door(_))) {
                "Thick"
            } else {
                "Depth"
            },
            depth,
        ),
        (
            6,
            if directed {
                "Angle"
            } else if ramp {
                "Turn"
            } else if matches!(id, Some(ObjectId::Decal(_))) {
                "Spin"
            } else {
                "Yaw"
            },
            pose.yaw_degrees,
        ),
        (11, "Pitch", pose.pitch_degrees),
        (12, "Roll", pose.roll_degrees),
    ]
}

const fn heading(id: ObjectId) -> &'static str {
    match id {
        ObjectId::Room(_) => "Room",
        ObjectId::Wall(_) => "Wall",
        ObjectId::WallSegment(_) => "Wall / centreline",
        ObjectId::Prop(_) => "Prop / entity",
        ObjectId::Door(_) => "Door / hinge",
        ObjectId::Light(_) => "Light / mount plane",
        ObjectId::Audio(_) => "Sound / position",
        ObjectId::SpawnPoint(_) => "Spawn / position",
        ObjectId::Column(_) => "Rectangular pillar",
        ObjectId::Pillar(_) => "Circular pillar / centre",
        ObjectId::ArcWall(_) => "Curved wall / centre",
        ObjectId::Ramp(_) => "Ramp / offset and rise",
        ObjectId::FloorRegion(_) => "Region / surface Y",
        ObjectId::Decal(_) => "Sign / centre / spin",
        ObjectId::Trigger(_) => "Trigger / bounds",
        ObjectId::FogRegion(_) => "Fog / bounds",
        ObjectId::GroundFog(_) => "Ground fog / base",
    }
}

fn scalar(
    app: &App,
    vertices: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    index: usize,
    top: f32,
    label: &str,
    value: f32,
) {
    let editable = app.selected.is_some_and(|id| app.editable(id));
    let value_label = if matches!(index, 6 | 11 | 12) {
        format!("{label} deg")
    } else if matches!(app.selected, Some(ObjectId::Prop(_))) && index == 3 {
        label.to_owned()
    } else if label == "Diameter" {
        "Diam m".into()
    } else {
        format!("{label} m")
    };
    text_px(
        vertices,
        &value_label,
        LEFT,
        top + 2.0,
        MUTED,
        416.0 - LEFT - 1.0,
    );
    button(
        vertices,
        hits,
        [416.0, top, 35.0, 10.0],
        &format!("{value:.3}"),
        Action::Field(index),
        editable,
    );
    for (x, mark, positive) in [(453.0, "-", false), (465.0, "+", true)] {
        button(
            vertices,
            hits,
            [x, top, 10.0, 10.0],
            mark,
            Action::Nudge(index, positive),
            editable,
        );
    }
}
