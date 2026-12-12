//! Docked authoring chrome; presentation state never enters document history.
use super::{ACCENT, Action, Hit, INK, MUTED, button, rect, text};
use crate::editor::{App, browser::DockLayout, construction::Tool, document::ObjectKind};
use crate::engine::render::Vertex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum Tab {
    #[default]
    Build,
    Assets,
    Lighting,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) enum Catalog {
    #[default]
    Materials,
    Models,
    Fixtures,
    Doors,
}

impl Catalog {
    pub(in crate::editor) const fn index(self) -> usize {
        match self {
            Self::Materials => 0,
            Self::Models => 1,
            Self::Fixtures => 2,
            Self::Doors => 3,
        }
    }
}

#[derive(Default)]
pub(in crate::editor) struct State {
    pub tab: Tab,
    pub catalog: Catalog,
    pub page: usize,
    pub search: bool,
    pub advanced: bool,
    pub numeric: bool,
    pub room_surface: crate::editor::browser::RoomSurface,
}

pub(super) fn shell(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    toolbar(app, v, hits);
    if app.navigation.visible {
        super::navigation::draw(app, v, hits);
    } else {
        left(app, v, hits);
    }
    let first_vertex = v.len();
    let first_hit = hits.len();
    super::inspector::inspector(app, v, hits);
    anchor_right(
        app,
        v.get_mut(first_vertex..).unwrap_or_default(),
        hits.get_mut(first_hit..).unwrap_or_default(),
    );
    if app.compile.is_some() || app.viewport.local_progress().is_some() {
        return;
    }
    let footer_vertex = v.len();
    let footer_hit = hits.len();
    footer(app, v, hits);
    anchor_bottom(
        app,
        v.get_mut(footer_vertex..).unwrap_or_default(),
        hits.get_mut(footer_hit..).unwrap_or_default(),
    );
}

fn toolbar(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    text(v, "PLACES / EDITOR", 5.0, 4.0, ACCENT, 28);
    let title = app.document.as_ref().map_or_else(
        || "Create or open a project".into(),
        crate::editor::Document::editor_title,
    );
    text(v, &title, 122.0, 4.0, INK, 29);
    let saved_start = v.len();
    text(v, &app.bake_preferences.selection(), 244.0, 4.0, ACCENT, 36);
    text(
        v,
        if app.has_unsaved_changes() {
            "Unsaved changes"
        } else {
            "Saved"
        },
        393.0,
        4.0,
        MUTED,
        21,
    );
    anchor_right(app, v.get_mut(saved_start..).unwrap_or_default(), &mut []);
    let open = app.document.is_some();
    let busy = app.compile.is_some() || app.play.is_some();
    for (x, width, label, action, enabled) in toolbar_actions(app) {
        if busy
            && matches!(
                action,
                Action::Workspace | Action::Play | Action::PlayOptions
            )
        {
            continue;
        }
        let first_vertex = v.len();
        let first_hit = hits.len();
        button(v, hits, [x, 16.0, width, 12.0], label, action, enabled);
        if x >= 237.0 {
            anchor_right(
                app,
                v.get_mut(first_vertex..).unwrap_or_default(),
                hits.get_mut(first_hit..).unwrap_or_default(),
            );
        }
    }
    if busy {
        draw_stop_button(app, v, hits);
    }
    button(
        v,
        hits,
        [70.0, 2.0, 48.0, 11.0],
        if app.view.simple { "Basic" } else { "Advanced" },
        Action::Mode,
        open,
    );
}

fn toolbar_actions(app: &App) -> [(f32, f32, &'static str, Action, bool); 11] {
    let open = app.document.is_some();
    let idle = app.compile.is_none() && app.play.is_none() && !app.dialog_open;
    [
        (5.0, 34.0, "New Map", Action::New, idle),
        (41.0, 38.0, "Open Map", Action::Open, idle),
        (
            81.0,
            38.0,
            "Save Map",
            Action::Save,
            open && app.compile.is_none(),
        ),
        (121.0, 66.0, "Open Map Folder", Action::OpenMapFolder, open),
        (
            189.0,
            22.0,
            "Undo",
            Action::Undo,
            app.document
                .as_ref()
                .is_some_and(crate::editor::Document::can_undo),
        ),
        (
            213.0,
            22.0,
            "Redo",
            Action::Redo,
            app.document
                .as_ref()
                .is_some_and(crate::editor::Document::can_redo),
        ),
        (
            237.0,
            34.0,
            "Tools >",
            Action::Workspace,
            open && app.compile.is_none() && app.play.is_none(),
        ),
        (273.0, 38.0, "Test Map", Action::Play, idle && open),
        (
            313.0,
            50.0,
            "Play Here >",
            Action::PlayOptions,
            idle && open,
        ),
        (
            365.0,
            42.0,
            if app.package_session.is_some() {
                "Update"
            } else {
                "Build Map"
            },
            Action::Build,
            idle && open,
        ),
        (409.0, 66.0, "Project/Export>", Action::Project, idle),
    ]
}

fn draw_stop_button(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let first_vertex = v.len();
    let first_hit = hits.len();
    button(
        v,
        hits,
        [237.0, 16.0, 126.0, 12.0],
        if app.play.is_some() {
            "Stop test"
        } else {
            "Cancel build"
        },
        if app.play.is_some() {
            Action::Stop
        } else {
            Action::Cancel
        },
        true,
    );
    anchor_right(
        app,
        v.get_mut(first_vertex..).unwrap_or_default(),
        hits.get_mut(first_hit..).unwrap_or_default(),
    );
}

fn left(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    for (x, width, label, tab) in [
        (5.0, 24.0, "Build", Tab::Build),
        (32.0, 28.0, "Assets", Tab::Assets),
        (63.0, 36.0, "Lighting", Tab::Lighting),
    ] {
        let tab_label = if app.dock.tab == tab {
            label.to_ascii_uppercase()
        } else {
            label.to_owned()
        };
        button(
            v,
            hits,
            [x, 36.0, width, 13.0],
            &tab_label,
            Action::DockTab(tab),
            true,
        );
        if app.dock.tab == tab {
            rect(v, [x, 48.0, width, 0.8], ACCENT);
        }
    }
    let open = app.document.is_some();
    primary_tools(app, v, hits);
    super::library::draw_dock(app, v, hits);
    if app.compile.is_some() || app.viewport.local_progress().is_some() {
        return;
    }
    button(
        v,
        hits,
        DockLayout::pair(239.0, false),
        "Scene >",
        Action::SceneSearch,
        open,
    );
    button(
        v,
        hits,
        DockLayout::pair(239.0, true),
        "Layers >",
        Action::Layers,
        open,
    );
}

fn primary_tools(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let open = app.document.is_some();
    match app.dock.tab {
        Tab::Build => {
            text(v, "GEOMETRY", 5.0, 51.0, MUTED, 23);
            for (bounds, label, action) in [
                (
                    DockLayout::pair(59.0, false),
                    "Room",
                    Action::Add(ObjectKind::Room),
                ),
                (
                    DockLayout::pair(59.0, true),
                    "Elevator",
                    Action::Elevator(crate::editor::elevators::Command::Place),
                ),
                (
                    DockLayout::pair(73.0, false),
                    "Wall",
                    Action::Place(Tool::Wall),
                ),
                (
                    DockLayout::pair(73.0, true),
                    "Railing",
                    Action::Place(Tool::RailPath),
                ),
                (
                    DockLayout::pair(87.0, false),
                    "Door",
                    Action::Place(Tool::Door),
                ),
                (DockLayout::pair(87.0, true), "Arches >", Action::Arches),
                (
                    DockLayout::pair(101.0, false),
                    "Stairs >",
                    Action::StairWizard,
                ),
                (
                    DockLayout::pair(101.0, true),
                    "Deck >",
                    Action::Author(crate::editor::authoring::Command::Open(
                        crate::editor::authoring::Tool::Deck,
                    )),
                ),
                (
                    DockLayout::row(115.0),
                    "Doorway opening",
                    Action::Place(Tool::Doorway),
                ),
                (
                    DockLayout::row(129.0),
                    "Add escalator",
                    Action::Escalator(crate::editor::escalators::Command::Connect),
                ),
            ] {
                button(v, hits, bounds, label, action, open);
            }
            crate::editor::escalators::draw_options(app, v, hits);
        }
        Tab::Assets => {
            for (x, width, label, catalog) in [
                (5.0, 29.0, "Props", Catalog::Models),
                (36.0, 34.0, "Surface", Catalog::Materials),
                (72.0, 27.0, "Doors", Catalog::Doors),
            ] {
                button(
                    v,
                    hits,
                    [x, 55.0, width, 12.0],
                    label,
                    Action::DockCatalog(catalog),
                    open,
                );
                if app.dock.catalog == catalog {
                    rect(v, [x, 66.0, width, 0.6], ACCENT);
                }
            }
        }
        Tab::Lighting => button(
            v,
            hits,
            [5.0, 55.0, 94.0, 13.0],
            "Circuits / preview >",
            Action::Lighting(crate::editor::lighting::Command::Open),
            open,
        ),
    }
}

fn footer(app: &App, v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    let selected = app.selected.and_then(|id| {
        app.document
            .as_ref()?
            .objects()
            .iter()
            .find(|object| object.id == id)
    });
    text(
        v,
        selected.map_or_else(
            || {
                if app.document.is_some() {
                    "Click an object to inspect"
                } else {
                    "Open a map for map actions"
                }
            },
            |object| object.label.as_str(),
        ),
        5.0,
        255.0,
        MUTED,
        27,
    );
    for (x, width, label, action) in [
        (
            119.0,
            46.0,
            if app.view.grid {
                "Grid: on".into()
            } else {
                "Grid: off".into()
            },
            Action::Grid,
        ),
        (
            169.0,
            46.0,
            if app.view.snap {
                "Snap: on".into()
            } else {
                "Snap: off".into()
            },
            Action::Snap,
        ),
        (219.0, 53.0, format!("Step {:.2}m", app.step), Action::Step),
        (
            276.0,
            98.0,
            if app.viewport.environment_preview() {
                "View: authored".into()
            } else {
                "View: inspect".into()
            },
            Action::EnvironmentPreview,
        ),
        (421.0, 54.0, "Help >".into(), Action::Help),
    ] {
        let first_vertex = v.len();
        let first_hit = hits.len();
        button(v, hits, [x, 253.0, width, 10.0], &label, action, true);
        if x >= 421.0 {
            anchor_right(
                app,
                v.get_mut(first_vertex..).unwrap_or_default(),
                hits.get_mut(first_hit..).unwrap_or_default(),
            );
        }
    }
    let failure = app.operation_failure.is_some();
    text(
        v,
        &app.visible_status(),
        5.0,
        265.0,
        INK,
        if failure { 109 } else { 132 },
    );
    if failure {
        let first_vertex = v.len();
        let first_hit = hits.len();
        button(
            v,
            hits,
            [399.0, 263.0, 76.0, 9.0],
            "Error details >",
            Action::OperationDetails,
            true,
        );
        anchor_right(
            app,
            v.get_mut(first_vertex..).unwrap_or_default(),
            hits.get_mut(first_hit..).unwrap_or_default(),
        );
    }
}

pub(in crate::editor) fn help(v: &mut Vec<Vertex>, hits: &mut Vec<Hit>) {
    rect(v, [118.0, 49.0, 268.0, 182.0], super::PANEL);
    text(v, "EDITOR HELP", 128.0, 59.0, ACCENT, 60);
    for (row, line) in [
        "Build: Room, Elevator, Wall, Door, Stairs and openings.",
        "Assets: choose a prop, then Place or Replace.",
        "Choose a surface or fixture, then use Apply.",
        "Select an object for dimensions, surfaces and settings.",
        "Advanced / All tools keeps deeper authoring available.",
        "Right drag orbit / middle drag pan / wheel zoom / F frame",
        "Ctrl/Cmd S save / Z undo / Shift Z redo / D duplicate",
        "Arrows move / Page Up-Down height / R rotate / +/- scale",
        "Tab / Shift Tab focus / Enter activate / Esc cancel",
        "Test Map runs the unsaved level with approximate lighting.",
        "Build Map saves edits and bakes the selected map.",
        "Open Map Folder opens the map or package folder.",
        "Project/Export > packages every level and editable sources.",
    ]
    .into_iter()
    .enumerate()
    {
        text(
            v,
            line,
            128.0,
            f32::from(u16::try_from(row).unwrap_or(0)).mul_add(11.5, 78.0),
            INK,
            63,
        );
    }
    button(
        v,
        hits,
        [320.0, 216.0, 55.0, 11.0],
        "Close",
        Action::ClosePopup,
        true,
    );
}

fn anchor_right(app: &App, vertices: &mut [Vertex], hits: &mut [Hit]) {
    let offset = app.viewport.layout().right_offset();
    for vertex in vertices {
        vertex.pos[0] += offset;
    }
    for hit in hits {
        hit.rect[0] += offset;
    }
}

pub(in crate::editor) fn anchor_bottom(app: &App, vertices: &mut [Vertex], hits: &mut [Hit]) {
    let offset = app.viewport.layout().bottom_offset();
    for vertex in vertices {
        vertex.pos[1] += offset;
    }
    for hit in hits {
        hit.rect[1] += offset;
    }
}
